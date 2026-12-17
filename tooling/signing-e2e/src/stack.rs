//! Starts Core and the control plane as child processes. Each child is owned
//! by a `Service` that kills and waits for it on drop, so a failed check
//! never leaves a server running.

use std::{
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

pub struct Service {
    name: &'static str,
    child: Option<Child>,
    pub url: String,
}

impl Service {
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("free port")
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub fn core_bin() -> PathBuf {
    std::env::var_os("E2E_CORE_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target/debug/allsource-core"))
}

pub fn cp_bin() -> PathBuf {
    std::env::var_os("E2E_CP_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target/e2e-control-plane"))
}

/// Polls `url` until it answers anything at all, or fails after 60 s.
async fn wait_ready(name: &str, url: &str, child: &mut Child) -> Result<(), String> {
    let http = reqwest::Client::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("{name} exited during start: {status}"));
        }
        if http
            .get(url)
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .is_ok_and(|r| r.status().as_u16() < 500)
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    Err(format!("{name} not ready at {url} within 60 s"))
}

pub struct CoreKeys<'a> {
    pub jwt_secret: &'a str,
    pub master_key: Option<&'a str>,
    pub caller_pubkey: Option<&'a str>,
    pub admin_pubkeys: Option<&'a str>,
}

pub async fn start_core(
    data_dir: &Path,
    keys: &CoreKeys<'_>,
    log: &Path,
) -> Result<Service, String> {
    let port = free_port();
    let mut cmd = Command::new(core_bin());
    cmd.current_dir(data_dir)
        .env("ALLSOURCE_HOST", "127.0.0.1")
        .env("ALLSOURCE_PORT", port.to_string())
        .env("ALLSOURCE_DATA_DIR", data_dir)
        .env("ALLSOURCE_SYSTEM_DATA_DIR", data_dir.join("system"))
        .env("ALLSOURCE_JWT_SECRET", keys.jwt_secret)
        .env("ALLSOURCE_DEV_MODE", "false")
        .env("ALLSOURCE_AUTH_DISABLED", "false")
        .env("ALLSOURCE_ROLE", "leader")
        .env("ALLSOURCE_REPLICATION_ENABLED", "false")
        .env("ALLSOURCE_READ_ONLY", "false")
        .env("ALLSOURCE_CLUSTER_ENABLED", "false")
        .env("ALLSOURCE_BOOTSTRAP_API_KEY", "")
        .env("ALLSOURCE_BOOTSTRAP_TENANT", "")
        .env("ALLSOURCE_RESP_PORT", "")
        .env("RUST_LOG", "warn")
        .env_remove("ALLSOURCE_KMS_MASTER_KEY")
        .env_remove("ALLSOURCE_SIGNING_CALLER_PUBKEY")
        .env_remove("ALLSOURCE_SIGNING_ADMIN_PUBKEYS");
    for (name, value) in [
        ("ALLSOURCE_KMS_MASTER_KEY", keys.master_key),
        ("ALLSOURCE_SIGNING_CALLER_PUBKEY", keys.caller_pubkey),
        ("ALLSOURCE_SIGNING_ADMIN_PUBKEYS", keys.admin_pubkeys),
    ] {
        if let Some(value) = value {
            cmd.env(name, value);
        }
    }
    spawn("core", cmd, port, "/health", log).await
}

pub struct GatewayKeys<'a> {
    pub jwt_secret: &'a str,
    pub core_url: &'a str,
    pub caller_key: Option<&'a str>,
    pub admin_pubkeys: Option<&'a str>,
}

pub async fn start_gateway(keys: &GatewayKeys<'_>, log: &Path) -> Result<Service, String> {
    let port = free_port();
    let mut cmd = Command::new(cp_bin());
    cmd.env("PORT", port.to_string())
        .env("CORE_SERVICE_URL", keys.core_url)
        .env("QUERY_SERVICE_URL", keys.core_url)
        .env("JWT_SECRET", keys.jwt_secret)
        .env("ALLSOURCE_KEY_AUTHORITY_MODE", "enforce")
        .env("GIN_MODE", "release")
        .env_remove("ALLSOURCE_SIGNING_CALLER_KEY")
        .env_remove("ALLSOURCE_SIGNING_ADMIN_PUBKEYS");
    if let Some(key) = keys.caller_key {
        cmd.env("ALLSOURCE_SIGNING_CALLER_KEY", key);
    }
    if let Some(admins) = keys.admin_pubkeys {
        cmd.env("ALLSOURCE_SIGNING_ADMIN_PUBKEYS", admins);
    }
    spawn("control-plane", cmd, port, "/livez", log).await
}

async fn spawn(
    name: &'static str,
    mut cmd: Command,
    port: u16,
    probe: &str,
    log: &Path,
) -> Result<Service, String> {
    let out = std::fs::File::create(log).map_err(|e| format!("{name} log: {e}"))?;
    let err = out.try_clone().map_err(|e| format!("{name} log: {e}"))?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .map_err(|e| {
            format!(
                "{name} did not start ({}): {e}",
                cmd.get_program().to_string_lossy()
            )
        })?;
    let url = format!("http://127.0.0.1:{port}");
    if let Err(e) = wait_ready(name, &format!("{url}{probe}"), &mut child).await {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("{e}; log at {}", log.display()));
    }
    Ok(Service {
        name,
        child: Some(child),
        url,
    })
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} at {}", self.name, self.url)
    }
}
