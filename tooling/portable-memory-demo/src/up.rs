//! `up`: Prime + gate + tunnel, owned by this process and reaped on Ctrl-C.

use crate::{gate, mcp};
use serde_json::json;
use std::{io::Read, path::PathBuf, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
};

pub struct Config {
    pub state_dir: PathBuf,
    pub prime_bin: String,
    pub prime_port: u16,
    pub gate_port: u16,
    pub tunnel: Option<Tunnel>,
}

fn random_hex(bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .map_err(|e| format!("/dev/urandom: {e}"))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Reuses the key and secret of an earlier run on the same state dir, so a
/// connector added in an app keeps working after a restart of `up`.
fn load_or_create_secrets(state_dir: &std::path::Path) -> Result<(String, String), String> {
    let path = state_dir.join("secrets.json");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        if let (Some(k), Some(s)) = (v["key"].as_str(), v["secret"].as_str()) {
            return Ok((k.to_string(), s.to_string()));
        }
    }
    let (key, secret) = (random_hex(24)?, random_hex(16)?);
    std::fs::write(&path, json!({"key": key, "secret": secret}).to_string())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok((key, secret))
}

async fn wait_healthy(port: u16) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{port}/health");
    for _ in 0..60 {
        if reqwest::get(&url)
            .await
            .is_ok_and(|r| r.status().is_success())
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Err(format!("prime did not answer {url} within 15s"))
}

/// Which tunnel gives the gate its public https URL.
#[derive(Clone, Copy)]
pub enum Tunnel {
    /// claude.ai custom connectors complete a session through it.
    Ngrok,
    /// No account needed. claude.ai's connector service answers "Server not
    /// responding" for `*.trycloudflare.com` hosts: its probe `initialize`
    /// arrives, the session that follows never does. ChatGPT, Gemini and
    /// Grok connect through it.
    Cloudflared,
}

impl Tunnel {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ngrok" => Some(Self::Ngrok),
            "cloudflared" => Some(Self::Cloudflared),
            _ => None,
        }
    }
}

/// Starts the tunnel and returns its public https URL.
async fn start_tunnel(
    kind: Tunnel,
    gate_port: u16,
    log: PathBuf,
) -> Result<(Child, String), String> {
    let target = format!("http://127.0.0.1:{gate_port}");
    let (program, args, host_suffix): (&str, Vec<&str>, &str) = match kind {
        Tunnel::Ngrok => (
            "ngrok",
            vec!["http", &target, "--log", "stdout", "--log-format", "logfmt"],
            "ngrok",
        ),
        Tunnel::Cloudflared => (
            "cloudflared",
            vec!["tunnel", "--no-autoupdate", "--url", &target],
            "trycloudflare.com",
        ),
    };
    let mut cmd = Command::new(program);
    cmd.args(&args).kill_on_drop(true);
    // ngrok logs to stdout when asked to; cloudflared always logs to stderr.
    let mut child = match kind {
        Tunnel::Ngrok => cmd.stdout(Stdio::piped()).stderr(Stdio::null()),
        Tunnel::Cloudflared => cmd.stdout(Stdio::null()).stderr(Stdio::piped()),
    }
    .spawn()
    .map_err(|e| format!("{program}: {e}"))?;
    let stream: Box<dyn tokio::io::AsyncRead + Unpin + Send> = match kind {
        Tunnel::Ngrok => Box::new(child.stdout.take().ok_or("ngrok: no stdout")?),
        Tunnel::Cloudflared => Box::new(child.stderr.take().ok_or("cloudflared: no stderr")?),
    };
    let mut lines = BufReader::new(stream).lines();
    let find = async {
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(start) = line.find("https://")
                && let Some(url) = line[start..].split_whitespace().next()
                && url.contains(host_suffix)
            {
                return Some(url.trim_end_matches('|').trim().to_string());
            }
        }
        None
    };
    let url = tokio::time::timeout(Duration::from_secs(30), find)
        .await
        .ok()
        .flatten()
        .ok_or_else(|| format!("{program} printed no public URL within 30s (see its log)"))?;
    // Keep draining the log so the tunnel never blocks on a full pipe.
    tokio::spawn(async move {
        let mut sink = tokio::fs::File::create(log).await.ok();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(f) = sink.as_mut() {
                use tokio::io::AsyncWriteExt;
                let _ = f.write_all(format!("{line}\n").as_bytes()).await;
            }
        }
    });
    Ok((child, url))
}

async fn reap(name: &str, child: &mut Child) {
    let _ = child.start_kill();
    match tokio::time::timeout(Duration::from_secs(10), child.wait()).await {
        Ok(Ok(status)) => eprintln!("{name} stopped ({status})"),
        _ => eprintln!("{name} did not exit within 10s"),
    }
}

/// `share`: one more gate and tunnel, with its own secret, in front of the
/// Prime that `up` already runs. Gives one app a fresh URL without changing
/// the URL the other apps hold.
pub async fn share(state_dir: PathBuf, gate_port: u16, kind: Tunnel) -> Result<(), String> {
    let session: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(state_dir.join("session.json"))
            .map_err(|e| format!("session.json: {e} (is `up` running?)"))?,
    )
    .map_err(|e| e.to_string())?;
    let prime = session["prime_url"]
        .as_str()
        .ok_or("session.json: no prime_url")?
        .to_string();
    let key = session["key"]
        .as_str()
        .ok_or("session.json: no key")?
        .to_string();
    let secret = random_hex(16)?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", gate_port))
        .await
        .map_err(|e| format!("gate port {gate_port}: {e}"))?;
    let app = gate::router(secret.clone(), prime, key);
    let gate_task = tokio::spawn(async move { axum::serve(listener, app).await });
    let (mut tunnel, url) = start_tunnel(
        kind,
        gate_port,
        state_dir.join(format!("tunnel-{gate_port}.log")),
    )
    .await?;
    let public = format!("{url}/m/{secret}/mcp");
    std::fs::write(
        state_dir.join(format!("share-{gate_port}.json")),
        json!({"public_connector": public}).to_string(),
    )
    .map_err(|e| e.to_string())?;
    println!(
        "Extra connector URL written to share-{gate_port}.json. Ctrl-C stops this gate and tunnel."
    );
    let _ = tokio::signal::ctrl_c().await;
    gate_task.abort();
    reap("tunnel", &mut tunnel).await;
    Ok(())
}

/// `gate`: restart only the gate of an earlier `share`, keeping its secret,
/// for a tunnel that is still running against `gate_port`.
pub async fn gate_only(state_dir: PathBuf, gate_port: u16) -> Result<(), String> {
    let read = |name: &str| -> Result<serde_json::Value, String> {
        serde_json::from_str(
            &std::fs::read_to_string(state_dir.join(name)).map_err(|e| format!("{name}: {e}"))?,
        )
        .map_err(|e| e.to_string())
    };
    let session = read("session.json")?;
    let share = read(&format!("share-{gate_port}.json"))?;
    let secret = share["public_connector"]
        .as_str()
        .and_then(|u| u.split("/m/").nth(1))
        .and_then(|rest| rest.split('/').next())
        .ok_or("share file: no secret in public_connector")?
        .to_string();
    let prime = session["prime_url"]
        .as_str()
        .ok_or("session.json: no prime_url")?
        .to_string();
    let key = session["key"]
        .as_str()
        .ok_or("session.json: no key")?
        .to_string();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", gate_port))
        .await
        .map_err(|e| format!("gate port {gate_port}: {e}"))?;
    println!("Gate on {gate_port} restarted with the secret from share-{gate_port}.json.");
    axum::serve(listener, gate::router(secret, prime, key))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .map_err(|e| e.to_string())
}

pub async fn run(cfg: Config) -> Result<(), String> {
    std::fs::create_dir_all(&cfg.state_dir).map_err(|e| e.to_string())?;
    let (key, secret) = load_or_create_secrets(&cfg.state_dir)?;
    let data_dir = cfg.state_dir.join("data");

    let mut prime = Command::new(&cfg.prime_bin)
        .args(["--mode", "http", "--port", &cfg.prime_port.to_string()])
        .arg("--data-dir")
        .arg(&data_dir)
        .env("PRIME_API_KEY", &key)
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(cfg.state_dir.join("prime.log")).map_err(|e| e.to_string())?,
        ))
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("{}: {e}", cfg.prime_bin))?;
    if let Err(e) = wait_healthy(cfg.prime_port).await {
        reap("prime", &mut prime).await;
        return Err(e);
    }

    let prime_base = format!("http://127.0.0.1:{}", cfg.prime_port);
    let stats = mcp::Client::new(&prime_base, &key)
        .call("prime_stats", json!({}))
        .await?;

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", cfg.gate_port))
        .await
        .map_err(|e| format!("gate port {}: {e}", cfg.gate_port))?;
    let app = gate::router(secret.clone(), prime_base.clone(), key.clone());
    let gate_task = tokio::spawn(async move { axum::serve(listener, app).await });

    let local = format!("http://127.0.0.1:{}/m/{secret}/mcp", cfg.gate_port);
    let (mut tunnel, public) = if let Some(kind) = cfg.tunnel {
        match start_tunnel(kind, cfg.gate_port, cfg.state_dir.join("tunnel.log")).await {
            Ok((child, url)) => (Some(child), Some(format!("{url}/m/{secret}/mcp"))),
            Err(e) => {
                gate_task.abort();
                reap("prime", &mut prime).await;
                return Err(e);
            }
        }
    } else {
        (None, None)
    };

    let session = json!({
        "prime_url": prime_base, "key": key, "local_connector": local,
        "public_connector": public, "data_dir": data_dir,
    });
    std::fs::write(cfg.state_dir.join("session.json"), session.to_string())
        .map_err(|e| e.to_string())?;

    println!("AllSource memory is up.");
    println!("  data dir:   {}", data_dir.display());
    println!("  stats:      {stats}");
    println!("  local URL:  {local}");
    if let Some(url) = &public {
        println!("  public URL: {url}");
        println!("Paste the public URL into each app's custom connector screen, auth: none.");
        println!("Anyone holding that URL can read and write this memory until you stop `up`.");
    }
    println!("Ctrl-C stops Prime, the gate and the tunnel.");

    let _ = tokio::signal::ctrl_c().await;
    gate_task.abort();
    if let Some(t) = tunnel.as_mut() {
        reap("tunnel", t).await;
    }
    reap("prime", &mut prime).await;
    Ok(())
}
