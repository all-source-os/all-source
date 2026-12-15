//! One AllSource Prime memory shared by Claude, ChatGPT, Gemini and Grok.
//!
//! `up` starts a throwaway Prime, a gate that exposes only its MCP endpoint
//! under a secret path, and a tunnel (ngrok by default, `--tunnel cloudflared`
//! optional), then prints the URL to
//! paste into each app's custom-connector screen. `verify` checks the use case
//! against the store and the saved answers. See
//! docs/use-cases/portable-memory/README.md.

mod gate;
mod mcp;
mod up;
mod verify;

use std::{path::PathBuf, process::ExitCode};

const USAGE: &str = "usage:
  portable-memory-demo up [--data-dir DIR] [--prime-bin PATH] [--prime-port 3915] [--gate-port 3916] [--tunnel ngrok|cloudflared|none]
  portable-memory-demo share [--data-dir DIR] [--gate-port 3917] [--tunnel ngrok|cloudflared]
  portable-memory-demo gate [--data-dir DIR] [--gate-port 3917]
  portable-memory-demo verify [--state DIR] [--transcripts DIR] [--out FILE]";

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

/// `--tunnel`, ngrok by default: claude.ai connectors fail on cloudflared
/// quick-tunnel hosts (see `up::Tunnel`).
fn tunnel_flag(args: &[String]) -> Result<Option<up::Tunnel>, String> {
    match flag(args, "--tunnel").as_deref() {
        None => Ok(Some(up::Tunnel::Ngrok)),
        Some("none") => Ok(None),
        Some(s) => up::Tunnel::parse(s)
            .map(Some)
            .ok_or_else(|| format!("--tunnel {s}: expected ngrok, cloudflared or none")),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let default_state = PathBuf::from("target/demo-state");
    let result = match args.first().map(String::as_str) {
        Some("up") => {
            let cfg = up::Config {
                state_dir: flag(&args, "--data-dir").map_or(default_state, PathBuf::from),
                prime_bin: flag(&args, "--prime-bin").unwrap_or_else(|| "allsource-prime".into()),
                prime_port: flag(&args, "--prime-port")
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(3915),
                gate_port: flag(&args, "--gate-port")
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(3916),
                tunnel: match tunnel_flag(&args) {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("{e}");
                        return ExitCode::FAILURE;
                    }
                },
            };
            up::run(cfg).await
        }
        Some("share") => {
            let state = flag(&args, "--data-dir").map_or(default_state, PathBuf::from);
            let port = flag(&args, "--gate-port")
                .and_then(|p| p.parse().ok())
                .unwrap_or(3917);
            match tunnel_flag(&args) {
                Ok(Some(kind)) => up::share(state, port, kind).await,
                Ok(None) => Err("share needs a tunnel".into()),
                Err(e) => Err(e),
            }
        }
        Some("gate") => {
            let state = flag(&args, "--data-dir").map_or(default_state, PathBuf::from);
            let port = flag(&args, "--gate-port")
                .and_then(|p| p.parse().ok())
                .unwrap_or(3917);
            up::gate_only(state, port).await
        }
        Some("verify") => {
            let state = flag(&args, "--state").map_or(default_state, PathBuf::from);
            let transcripts = flag(&args, "--transcripts").map_or_else(
                || PathBuf::from("../../docs/use-cases/portable-memory/transcripts"),
                PathBuf::from,
            );
            let out = flag(&args, "--out").map(PathBuf::from);
            verify::run(&state, &transcripts, out.as_deref()).await
        }
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
