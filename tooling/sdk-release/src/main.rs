//! Releases the client SDKs from a pushed `main`.
//!
//!   sdk-release status [--version X]
//!   sdk-release release --version X <sdk>...   # tag, push tags, wait for registries
//!   sdk-release wait --version X <sdk>...      # wait for registries only
//!
//! `<sdk>` is typescript|ts, python|py, go. Pushing a tag starts
//! `.github/workflows/sdk-publish.yml`, which publishes through trusted
//! publishing, so this tool never holds a registry credential.

mod sdk;

use sdk::Sdk;
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant},
};

/// Every command and every wait ends inside the repo's 5-minute ceiling.
const DEADLINE: Duration = Duration::from_secs(280);
const POLL: Duration = Duration::from_secs(10);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("sdk-release: {e}");
            ExitCode::FAILURE
        }
    }
}

type Res<T> = Result<T, String>;

struct Opts {
    version: Option<String>,
    sdks: Vec<Sdk>,
}

fn parse_opts(args: &[String]) -> Res<Opts> {
    let mut version = None;
    let mut sdks = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--version" {
            let v = it.next().ok_or("--version needs a value")?;
            if !sdk::is_semver(v) {
                return Err(format!("{v} is not X.Y.Z"));
            }
            version = Some(v.clone());
        } else {
            sdks.push(Sdk::parse(a).ok_or_else(|| format!("unknown sdk {a}"))?);
        }
    }
    Ok(Opts { version, sdks })
}

fn run(args: &[String]) -> Res<ExitCode> {
    let (cmd, rest) = args.split_first().ok_or(USAGE)?;
    let opts = parse_opts(rest)?;
    let root = repo_root()?;
    match cmd.as_str() {
        "status" => status(&root, opts.version.as_deref()),
        "release" | "wait" => {
            let version = opts.version.ok_or("--version is required")?;
            if opts.sdks.is_empty() {
                return Err("name at least one sdk".into());
            }
            if let Some(s) = opts.sdks.iter().find(|s| !s.published_by_tag()) {
                return Err(format!(
                    "{} is published with cargo publish, not by tag",
                    s.name()
                ));
            }
            if cmd == "release" {
                release(&root, &version, &opts.sdks)?;
            }
            wait(&version, &opts.sdks)
        }
        _ => Err(USAGE.into()),
    }
}

const USAGE: &str = "usage: sdk-release status [--version X] | release --version X <sdk>... | wait --version X <sdk>...";

fn status(root: &Path, version: Option<&str>) -> Res<ExitCode> {
    println!("{:<11} {:<9} {:<9} registry", "sdk", "HEAD", "checked");
    for s in sdk::ALL {
        let head = head_version(root, s)?;
        let want = version.unwrap_or(&head);
        let tagged = || -> Res<bool> {
            let t = s.tags(want).pop().unwrap_or_default();
            Ok(!git(root, &["ls-remote", "origin", &format!("refs/tags/{t}")])?.is_empty())
        };
        let state = if !s.probe_before_tag() && !tagged()? {
            "untagged"
        } else if published(s, want)? {
            "published"
        } else {
            "missing"
        };
        println!("{:<11} {:<9} {:<9} {state}", s.name(), head, want);
    }
    Ok(ExitCode::SUCCESS)
}

fn release(root: &Path, version: &str, sdks: &[Sdk]) -> Res<()> {
    git(root, &["fetch", "--quiet", "origin", "main", "--tags"])?;
    let branch = git(root, &["symbolic-ref", "--short", "HEAD"])?;
    if branch != "main" {
        return Err(format!("on {branch}, release from main"));
    }
    let head = git(root, &["rev-parse", "HEAD"])?;
    if head != git(root, &["rev-parse", "origin/main"])? {
        return Err(
            "HEAD is not origin/main: push or pull first, so the tag points at a pushed commit"
                .into(),
        );
    }

    let mut tags = Vec::new();
    for &s in sdks {
        let at_head = head_version(root, s)?;
        if at_head != version {
            return Err(format!(
                "{} is {at_head} at HEAD ({}), not {version}",
                s.name(),
                s.version_file()
            ));
        }
        if s.probe_before_tag() && published(s, version)? {
            return Err(format!("{} {version} is already on the registry", s.name()));
        }
        for t in s.tags(version) {
            if !git(root, &["tag", "--list", &t])?.is_empty()
                || !git(
                    root,
                    &["ls-remote", "--tags", "origin", &format!("refs/tags/{t}")],
                )?
                .is_empty()
            {
                return Err(format!("tag {t} already exists"));
            }
            tags.push((s, t));
        }
    }

    for (s, t) in &tags {
        git(
            root,
            &[
                "tag",
                "-a",
                t,
                "-m",
                &format!("{} SDK v{version}", s.name()),
                &head,
            ],
        )?;
    }
    // Named tags only: `--tags` would also push every stray local tag.
    for (_, t) in &tags {
        git(root, &["push", "origin", &format!("refs/tags/{t}")])?;
        let local = git(root, &["rev-parse", &format!("refs/tags/{t}")])?;
        let remote = git(root, &["ls-remote", "origin", &format!("refs/tags/{t}")])?;
        if !remote.starts_with(&local) {
            return Err(format!(
                "tag {t} is not on origin after push (remote: {remote:?})"
            ));
        }
        println!("pushed {t} -> {}", &head[..12]);
    }
    Ok(())
}

fn wait(version: &str, sdks: &[Sdk]) -> Res<ExitCode> {
    let start = Instant::now();
    let mut pending: Vec<Sdk> = sdks.to_vec();
    while !pending.is_empty() {
        let mut still = Vec::new();
        for s in pending {
            if published(s, version)? {
                println!(
                    "{} {version} published ({:.0}s)",
                    s.name(),
                    start.elapsed().as_secs_f64()
                );
            } else {
                still.push(s);
            }
        }
        pending = still;
        if pending.is_empty() || start.elapsed() + POLL > DEADLINE {
            break;
        }
        std::thread::sleep(POLL);
    }
    if pending.is_empty() {
        return Ok(ExitCode::SUCCESS);
    }
    let names: Vec<&str> = pending.iter().map(|s| s.name()).collect();
    eprintln!(
        "not yet on the registry after {}s: {}. Check the SDK Publish run (gh run list -w sdk-publish.yml), then: sdk-release wait --version {version} {}",
        DEADLINE.as_secs(),
        names.join(", "),
        names.join(" ")
    );
    Ok(ExitCode::from(2))
}

fn head_version(root: &Path, s: Sdk) -> Res<String> {
    let contents = git(root, &["show", &format!("HEAD:{}", s.version_file())])?;
    s.parse_version(&contents)
        .ok_or_else(|| format!("no version in {}", s.version_file()))
}

fn published(s: Sdk, version: &str) -> Res<bool> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .build()
        .into();
    let url = s.registry_url(version);
    let res = agent
        .get(&url)
        .header(
            "User-Agent",
            "allsource-sdk-release (support@all-source.xyz)",
        )
        .call()
        .map_err(|e| format!("GET {url}: {e}"))?;
    match res.status().as_u16() {
        200 => Ok(true),
        404 | 410 => Ok(false),
        code => Err(format!("GET {url}: HTTP {code}")),
    }
}

fn repo_root() -> Res<PathBuf> {
    git(Path::new("."), &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
}

/// Runs git with a deadline it owns: the child is polled, and killed then
/// reaped if it outlives the deadline (a push can hang on the network).
fn git(root: &Path, args: &[&str]) -> Res<String> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git: {e}"))?;
    // Drain both pipes while polling, or git blocks on a full pipe buffer.
    let drain = |p: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(mut p) = p {
                let _ = p.read_to_string(&mut s);
            }
            s
        })
    };
    let out = drain(child.stdout.take().map(|p| Box::new(p) as _));
    let err = drain(child.stderr.take().map(|p| Box::new(p) as _));
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st;
        }
        if start.elapsed() > DEADLINE {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("git {} timed out", args.join(" ")));
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let out = out.join().unwrap_or_default();
    let err = err.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("git {}: {}", args.join(" "), err.trim()));
    }
    Ok(out.trim().to_owned())
}

#[cfg(test)]
#[path = "sdk_tests.rs"]
mod sdk_tests;
