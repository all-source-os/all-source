use clap::{Args, Parser, Subcommand};
use signing_admin::{
    ADMIN_HEADER, AdminCall, AdminIdentity, CliError, Result, decode_seed, error_code, keygen,
    public_key_b64, read_key_file,
};
use std::{io::Read, path::PathBuf, process::ExitCode, time::Duration};

/// Offline signing-admin CLI for AllSource approval-gated signing (ADR-026).
#[derive(Parser)]
#[command(name = "signing-admin")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Generate an admin key; prints the `<kid>=<base64 public key>` line.
    Keygen {
        /// Key file to create (mode 0600; an existing file is never overwritten)
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        kid: String,
    },
    /// Print the base64 public key of a seed file (base64, 32 bytes), e.g. the
    /// gateway caller key's, for ALLSOURCE_SIGNING_CALLER_PUBKEY.
    Pubkey {
        #[arg(long)]
        key: PathBuf,
    },
    /// Signing keys of a tenant
    Keys {
        #[command(flatten)]
        target: Target,
        #[command(subcommand)]
        action: KeyAction,
    },
    /// Signing grants of a tenant
    Grants {
        #[command(flatten)]
        target: Target,
        #[command(subcommand)]
        action: GrantAction,
    },
}

#[derive(Args)]
struct Target {
    /// Gateway base URL, e.g. https://api.all-source.xyz
    #[arg(long, env = "SIGNING_ADMIN_URL")]
    url: String,
    #[arg(long, env = "SIGNING_ADMIN_TENANT")]
    tenant: String,
    /// Admin key file written by `keygen`
    #[arg(long, env = "SIGNING_ADMIN_KEY")]
    key: PathBuf,
    #[arg(long, env = "SIGNING_ADMIN_KID")]
    kid: String,
    /// The admin's name, recorded as `by` on every change
    #[arg(long, env = "SIGNING_ADMIN_SUB")]
    sub: String,
    /// Seconds before the HTTP call is abandoned
    #[arg(long, default_value_t = 30)]
    timeout_secs: u64,
}

#[derive(Subcommand)]
enum KeyAction {
    Create {
        #[arg(long)]
        alias: String,
        #[arg(long)]
        purpose: String,
    },
    /// Import an Ed25519 seed (base64, 32 bytes) read from a file, or stdin with `-`
    Import {
        #[arg(long)]
        alias: String,
        #[arg(long)]
        purpose: String,
        #[arg(long)]
        seed_file: PathBuf,
    },
    Disable {
        #[arg(long)]
        alias: String,
    },
    Enable {
        #[arg(long)]
        alias: String,
    },
    List,
}

#[derive(Subcommand)]
enum GrantAction {
    Add(GrantArgs),
    Revoke(GrantArgs),
    List,
}

#[derive(Args)]
struct GrantArgs {
    #[arg(long)]
    client_id: String,
    /// RFC 7638 thumbprint of the client key's JWK
    #[arg(long)]
    thumbprint: String,
    /// request, approve or read
    #[arg(long)]
    role: String,
}

fn read_seed(path: &PathBuf) -> Result<[u8; 32]> {
    let mut text = String::new();
    if path.as_os_str() == "-" {
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| CliError(format!("cannot read seed from stdin: {e}")))?;
    } else {
        text = std::fs::read_to_string(path)
            .map_err(|e| CliError(format!("cannot read seed file {}: {e}", path.display())))?;
    }
    decode_seed(&text)
}

fn send(target: &Target, call: &AdminCall) -> Result<String> {
    let identity = AdminIdentity {
        key: read_key_file(&target.key)?,
        kid: target.kid.clone(),
        sub: target.sub.clone(),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| CliError(e.to_string()))?
        .as_secs() as i64;
    let token = call.token(&identity, &target.tenant, now);

    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(target.timeout_secs))
        .build()
        .map_err(|e| CliError(format!("http client: {e}")))?;
    let url = format!("{}{}", target.url.trim_end_matches('/'), call.path);
    let request = match call.method {
        "GET" => client.get(&url),
        _ => client
            .post(&url)
            .header("content-type", "application/json")
            .body(call.body.clone()),
    };
    // Transport errors can carry the request; print only their kind.
    let response = request
        .header(ADMIN_HEADER, token)
        .send()
        .map_err(|e| CliError(format!("request to {url} failed: {}", transport_kind(&e))))?;
    let status = response.status().as_u16();
    let text = response.text().unwrap_or_default();
    if (200..300).contains(&status) {
        Ok(text)
    } else {
        Err(CliError(format!("{status} {}", error_code(status, &text))))
    }
}

fn transport_kind(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "connection failed"
    } else {
        "transport error"
    }
}

fn run(cli: Cli) -> Result<String> {
    match cli.command {
        Command::Keygen { out, kid } => keygen(&out, &kid),
        Command::Pubkey { key } => Ok(public_key_b64(&read_key_file(&key)?)),
        Command::Keys { target, action } => {
            let call = match action {
                KeyAction::Create { alias, purpose } => AdminCall::create_key(&alias, &purpose)?,
                KeyAction::Import {
                    alias,
                    purpose,
                    seed_file,
                } => AdminCall::import_key(&alias, &purpose, &read_seed(&seed_file)?)?,
                KeyAction::Disable { alias } => AdminCall::set_key_enabled(&alias, false)?,
                KeyAction::Enable { alias } => AdminCall::set_key_enabled(&alias, true)?,
                KeyAction::List => AdminCall::list_keys(),
            };
            send(&target, &call)
        }
        Command::Grants { target, action } => {
            let call = match action {
                GrantAction::Add(g) => {
                    AdminCall::grant(&g.client_id, &g.thumbprint, &g.role, false)
                }
                GrantAction::Revoke(g) => {
                    AdminCall::grant(&g.client_id, &g.thumbprint, &g.role, true)
                }
                GrantAction::List => AdminCall::list_grants(),
            };
            send(&target, &call)
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("signing-admin: {e}");
            ExitCode::FAILURE
        }
    }
}
