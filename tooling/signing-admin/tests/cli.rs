//! The binary against a one-shot local HTTP server.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::Path,
    process::{Command, Output, Stdio},
    thread::JoinHandle,
};

const SEED_B64: &str = "bG9uZ2hhbmQtc2tpbGwtc2lnbmluZy1maXh0dXJlISE=";

struct Captured {
    request_line: String,
    admin_header: Option<String>,
    body: String,
}

/// Answers one request with `status` and `body`, and hands back what it got.
fn serve_once(status: u16, reply: &'static str) -> (String, JoinHandle<Captured>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let (mut admin_header, mut length) = (None, 0usize);
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            match name.to_ascii_lowercase().as_str() {
                "x-allsource-signing-admin" => admin_header = Some(value.trim().to_string()),
                "content-length" => length = value.trim().parse().unwrap(),
                _ => {}
            }
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).unwrap();
        let mut stream = stream;
        write!(
            stream,
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
            reply.len(),
        )
        .ok();
        Captured {
            request_line: request_line.trim_end().to_string(),
            admin_header,
            body: String::from_utf8(body).unwrap(),
        }
    });
    (url, handle)
}

fn run(args: &[&str], dir: &Path, stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_signing-admin"))
        .args(args)
        .env_clear()
        .env("SIGNING_ADMIN_TENANT", "tenant-a")
        .env("SIGNING_ADMIN_KEY", dir.join("admin.key"))
        .env("SIGNING_ADMIN_KID", "owner-1")
        .env("SIGNING_ADMIN_SUB", "decebal")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn keygen(dir: &Path) -> String {
    let out = run(
        &[
            "keygen",
            "--out",
            dir.join("admin.key").to_str().unwrap(),
            "--kid",
            "owner-1",
        ],
        dir,
        "",
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn keygen_writes_a_0600_key_and_prints_the_public_line() {
    let dir = tempfile::tempdir().unwrap();
    let line = keygen(dir.path());
    let (kid, public_key) = line.trim().split_once('=').unwrap();
    assert_eq!(kid, "owner-1");
    assert_eq!(public_key.len(), 44);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("admin.key"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let again = run(
        &[
            "keygen",
            "--out",
            dir.path().join("admin.key").to_str().unwrap(),
            "--kid",
            "owner-1",
        ],
        dir.path(),
        "",
    );
    assert!(!again.status.success(), "never overwrites a key file");
}

#[test]
fn import_reads_the_seed_from_stdin_and_never_prints_it() {
    let dir = tempfile::tempdir().unwrap();
    keygen(dir.path());
    let (url, server) = serve_once(201, r#"{"alias":"longhand-skills"}"#);
    let out = run(
        &[
            "keys",
            "--url",
            &url,
            "import",
            "--alias",
            "longhand-skills",
            "--purpose",
            "longhand.skill.publish",
            "--seed-file",
            "-",
        ],
        dir.path(),
        SEED_B64,
    );
    let captured = server.join().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        captured.request_line,
        "POST /api/v1/signing/admin/keys/import HTTP/1.1"
    );
    assert!(captured.admin_header.is_some());
    assert!(
        captured.body.contains(SEED_B64),
        "the seed reaches the server"
    );

    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!printed.contains(SEED_B64));
    assert!(!printed.contains("bG9uZ2hhbmQ"));
}

#[test]
fn a_bad_seed_is_refused_without_echoing_it() {
    let dir = tempfile::tempdir().unwrap();
    keygen(dir.path());
    let secret = "c2hvcnQtc2VjcmV0LXNlZWQ=";
    let out = run(
        &[
            "keys",
            "--url",
            "http://127.0.0.1:9",
            "import",
            "--alias",
            "a",
            "--purpose",
            "p",
            "--seed-file",
            "-",
        ],
        dir.path(),
        secret,
    );
    assert!(!out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains(secret));
}

#[test]
fn a_non_2xx_answer_prints_its_error_code_and_exits_non_zero() {
    let dir = tempfile::tempdir().unwrap();
    keygen(dir.path());
    let (url, server) = serve_once(409, r#"{"error":"grant_conflict","message":"x"}"#);
    let out = run(
        &[
            "grants",
            "--url",
            &url,
            "add",
            "--client-id",
            "c",
            "--thumbprint",
            "t",
            "--role",
            "approve",
        ],
        dir.path(),
        "",
    );
    server.join().unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("409 grant_conflict"), "{stderr}");
}

#[test]
fn an_unreachable_gateway_fails_within_the_timeout() {
    let dir = tempfile::tempdir().unwrap();
    keygen(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let started = std::time::Instant::now();
    let out = run(
        &["keys", "--url", &url, "--timeout-secs", "1", "list"],
        dir.path(),
        "",
    );
    assert!(!out.status.success());
    assert!(started.elapsed().as_secs() < 10);
    assert!(String::from_utf8_lossy(&out.stderr).contains("timed out"));
    drop(listener);
}

#[test]
fn pubkey_prints_the_public_half_of_a_seed_file() {
    let dir = tempfile::tempdir().unwrap();
    let line = keygen(dir.path());
    let (_, public_key) = line.trim().split_once('=').unwrap();
    let out = run(
        &[
            "pubkey",
            "--key",
            dir.path().join("admin.key").to_str().unwrap(),
        ],
        dir.path(),
        "",
    );
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), public_key);
}
