//! `cn renew`, `cn release --force`, `cn claim --steal` and the stale views
//! (ADR-024 §5, §7, §12), driven through the built binary in temp workspaces.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use allsource_core::embedded::{Config, EmbeddedCore, IngestEvent, Query};
use chrono::DateTime;
use serde_json::{Value, json};
use tempfile::{NamedTempFile, TempDir};

const LIST_HEADER: &str = "[id|type|title|pri|status|claimed|blocked_by|parent|archived|stale]";
const GHOST_CLAIM: &str = "0000000000000000000000000000c1a1";

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Ws {
    dir: TempDir,
}

impl Ws {
    fn new() -> Self {
        let ws = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        ws.ok(&["init"], "setup");
        ws
    }

    fn run(&self, args: &[&str], agent: &str) -> (ExitStatus, String, String) {
        let stdout = NamedTempFile::new_in(self.dir.path()).unwrap();
        let stderr = NamedTempFile::new_in(self.dir.path()).unwrap();
        let mut child = OwnedChild(
            Command::new(env!("CARGO_BIN_EXE_cn"))
                .args(["--toon", "--timeout", "15"])
                .args(args)
                .current_dir(self.dir.path())
                .env_clear()
                .env("CN_AGENT_ID", agent)
                .env("RUST_LOG", "off")
                .stdin(Stdio::null())
                .stdout(stdout.reopen().unwrap())
                .stderr(stderr.reopen().unwrap())
                .spawn()
                .expect("spawn source-built cn"),
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        let status = loop {
            if let Some(status) = child.0.try_wait().expect("poll cn") {
                break status;
            }
            assert!(Instant::now() < deadline, "cn {args:?} exceeded deadline");
            thread::sleep(Duration::from_millis(10));
        };
        (
            status,
            fs::read_to_string(stdout.path()).unwrap(),
            fs::read_to_string(stderr.path()).unwrap(),
        )
    }

    fn ok(&self, args: &[&str], agent: &str) -> String {
        let (status, stdout, stderr) = self.run(args, agent);
        assert!(
            status.success(),
            "cn {args:?}: {status}; stdout: {stdout}; stderr: {stderr}"
        );
        assert!(stderr.is_empty(), "cn {args:?}: stderr: {stderr}");
        stdout
    }

    /// Runs and expects failure; returns stderr.
    fn fails(&self, args: &[&str], agent: &str) -> String {
        let (status, stdout, stderr) = self.run(args, agent);
        assert!(!status.success(), "cn {args:?} succeeded: {stdout}");
        assert!(
            stdout.is_empty(),
            "failure printed success output: {stdout}"
        );
        stderr
    }

    fn create(&self, title: &str) -> String {
        let out = self.ok(&["task", "create", title], "setup");
        out.trim_end().split(':').nth(2).unwrap().to_string()
    }

    fn show(&self, id: &str, agent: &str) -> (BTreeMap<String, String>, Vec<String>) {
        let out = self.ok(&["show", id], agent);
        parse_show(&out)
    }

    fn data_dir(&self) -> std::path::PathBuf {
        self.dir.path().join(".chronis")
    }

    /// Writes events straight into the workspace store while no `cn` runs.
    fn seed(&self, id: &str, events: &[(&str, Value)]) {
        with_store(&self.data_dir(), |core| async move {
            for (event_type, payload) in events {
                core.ingest(IngestEvent {
                    entity_id: id,
                    event_type,
                    payload: payload.clone(),
                    metadata: None,
                    tenant_id: None,
                })
                .await
                .expect("seed ingest");
            }
            core
        });
    }

    fn raw_events(&self, id: &str) -> Vec<(String, Value)> {
        let mut out = Vec::new();
        let out_ref = &mut out;
        with_store(&self.data_dir(), |core| async move {
            core.inner().hydrate_all_from_storage().expect("hydrate");
            *out_ref = core
                .query(Query::new().entity_id(id))
                .await
                .expect("query")
                .into_iter()
                .map(|e| (e.event_type, e.payload))
                .collect();
            core
        });
        out
    }

    /// A leased claim by `ghost` written in 2020: stale at any current clock.
    fn seed_expired_claim(&self, id: &str) {
        self.seed(
            id,
            &[(
                "workflow.claimed",
                json!({
                    "agent_id": "ghost",
                    "lease_secs": 60,
                    "at": "2020-01-01T00:00:00.000Z",
                    "nonce": GHOST_CLAIM,
                }),
            )],
        );
    }
}

fn with_store<F, Fut>(data_dir: &Path, f: F)
where
    F: FnOnce(EmbeddedCore) -> Fut,
    Fut: std::future::Future<Output = EmbeddedCore>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let config = Config::builder()
            .data_dir(data_dir)
            .single_tenant(true)
            .wal_fsync_interval_ms(100)
            .build()
            .unwrap();
        let core = EmbeddedCore::open(config).await.expect("open store");
        let core = f(core).await;
        core.shutdown().await.expect("shutdown store");
    });
}

fn decode(field: &str) -> String {
    let mut out = String::new();
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push(match chars.next().unwrap() {
                'n' => '\n',
                'r' => '\r',
                other => other,
            });
        } else {
            out.push(c);
        }
    }
    out
}

fn split_unescaped(line: &str, delim: char, max: usize) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            cur.push(c);
            cur.push(chars.next().unwrap());
        } else if c == delim && fields.len() < max {
            fields.push(decode(&std::mem::take(&mut cur)));
        } else {
            cur.push(c);
        }
    }
    fields.push(decode(&cur));
    fields
}

fn parse_show(out: &str) -> (BTreeMap<String, String>, Vec<String>) {
    let mut fields = BTreeMap::new();
    let mut lines = out.split_terminator('\n');
    for line in lines.by_ref() {
        if line == "---" {
            break;
        }
        let pair = split_unescaped(line, ':', 1);
        fields.insert(pair[0].clone(), pair[1].clone());
    }
    let mut timeline = Vec::new();
    let mut in_timeline = false;
    for line in lines {
        if line == "[timestamp|event_type]" {
            in_timeline = true;
            continue;
        }
        if in_timeline {
            timeline.push(split_unescaped(line, '|', usize::MAX)[1].clone());
        }
    }
    (fields, timeline)
}

fn rows(out: &str) -> Vec<Vec<String>> {
    let mut lines = out.split_terminator('\n');
    assert_eq!(lines.next(), Some(LIST_HEADER), "{out}");
    lines
        .map(|l| {
            let f = split_unescaped(l, '|', usize::MAX);
            assert_eq!(f.len(), 10, "{l}");
            f
        })
        .collect()
}

fn epoch(rfc: &str) -> i64 {
    DateTime::parse_from_rfc3339(rfc).unwrap().timestamp()
}

#[test]
fn renew_by_non_holder_is_refused_naming_holder_and_expiry() {
    let ws = Ws::new();
    let id = ws.create("work");
    ws.ok(&["claim", &id, "--lease", "600"], "alice");
    let (before, _) = ws.show(&id, "alice");

    let err = ws.fails(&["renew", &id], "bob");
    assert!(err.contains("alice"), "{err}");
    assert!(err.contains("bob"), "{err}");
    assert!(err.contains(&before["lease_expires_at"]), "{err}");

    let (after, timeline) = ws.show(&id, "alice");
    assert_eq!(after["lease_renewed_at"], before["lease_renewed_at"]);
    assert!(!timeline.iter().any(|t| t == "workflow.lease.renewed"));
}

#[test]
fn renew_of_unclaimed_or_unleased_record_names_the_reason() {
    let ws = Ws::new();
    let open = ws.create("open");
    let err = ws.fails(&["renew", &open], "alice");
    assert!(
        err.contains(&format!(
            "task {open} is open, not claimed: nothing to renew"
        )),
        "{err}"
    );
    assert!(err.contains(&format!("cn claim {open}")), "{err}");
    assert!(!err.contains("nobody"), "{err}");
    assert!(!err.contains("never"), "{err}");

    let unleased = ws.create("unleased");
    ws.ok(&["claim", &unleased, "--lease", "0"], "alice");
    let err = ws.fails(&["renew", &unleased], "alice");
    assert!(
        err.contains(&format!("task {unleased} has no leased claim to renew")),
        "{err}"
    );
}

#[test]
fn list_filters_by_level_and_confidence() {
    let ws = Ws::new();
    let make = |args: &[&str]| {
        let out = ws.ok(&[&["task", "create"], args].concat(), "setup");
        out.trim_end().split(':').nth(2).unwrap().to_string()
    };
    let goal = make(&["goal", "--level", "goal", "--confidence", "rock"]);
    let rock = make(&[
        "rock bet",
        "--level",
        "bet",
        "--confidence",
        "rock",
        "--parent",
        &goal,
    ]);
    let sand = make(&[
        "sand bet",
        "--level",
        "bet",
        "--confidence",
        "sand",
        "--parent",
        &goal,
    ]);
    let water = make(&[
        "water epic",
        "-t",
        "epic",
        "--confidence",
        "water",
        "--parent",
        &sand,
    ]);
    let plain = ws.create("plain");
    let sorted = |mut v: Vec<String>| {
        v.sort();
        v
    };
    let ids = |args: &[&str]| -> Vec<String> {
        sorted(
            rows(&ws.ok(&[&["list"], args].concat(), "alice"))
                .into_iter()
                .map(|r| r[0].clone())
                .collect(),
        )
    };

    assert_eq!(ids(&["--level", "goal"]), vec![goal.clone()]);
    assert_eq!(
        ids(&["--level", "bet"]),
        sorted(vec![rock.clone(), sand.clone()])
    );
    assert_eq!(
        ids(&["--level", "goal,bet"]),
        sorted(vec![goal.clone(), rock.clone(), sand.clone()])
    );
    assert_eq!(
        ids(&["--level", "goal", "--level", "bet"]),
        ids(&["--level", "goal,bet"])
    );
    assert_eq!(
        ids(&["--confidence", "rock"]),
        sorted(vec![goal.clone(), rock.clone()])
    );
    assert_eq!(
        ids(&["--confidence", "sand,water"]),
        sorted(vec![sand.clone(), water.clone()])
    );
    assert_eq!(
        ids(&["--level", "bet", "--confidence", "rock"]),
        vec![rock.clone()]
    );
    assert_eq!(
        ids(&["--level", "bet", "--confidence", "water"]),
        [] as [String; 0]
    );
    assert_eq!(
        ids(&["--level", "bet", "--parent", &goal, "--confidence", "sand"]),
        vec![sand.clone()]
    );
    assert!(!ids(&["--level", "goal,bet"]).contains(&plain));

    let json = ws.ok(
        &[
            "list",
            "--level",
            "bet",
            "--confidence",
            "sand",
            "--format",
            "json",
        ],
        "alice",
    );
    let parsed: Value = serde_json::from_str(&json).unwrap();
    let arr = parsed.as_array().unwrap();
    assert_eq!(arr.len(), 1, "{json}");
    assert_eq!(arr[0]["id"], sand.as_str());
    assert_eq!(arr[0]["level"], "bet");
    assert_eq!(arr[0]["confidence"], "sand");

    let table = ws.ok(
        &["list", "--confidence", "water", "--format", "table"],
        "alice",
    );
    assert!(table.contains(&water), "{table}");
    assert!(!table.contains(&sand), "{table}");

    let err = ws.fails(&["list", "--level", "epic"], "alice");
    assert!(err.contains("epic"), "{err}");
    let err = ws.fails(&["list", "--confidence", "mud"], "alice");
    assert!(err.contains("mud"), "{err}");
}

#[test]
fn holder_renew_moves_lease_renewed_at_and_prints_expiry_epoch() {
    let ws = Ws::new();
    let id = ws.create("work");
    ws.ok(&["claim", &id, "--lease", "600"], "alice");
    let (before, _) = ws.show(&id, "alice");
    assert_eq!(before["lease_secs"], "600");
    assert_eq!(before["claim_id"].len(), 32);
    assert_eq!(
        epoch(&before["lease_expires_at"]),
        epoch(&before["lease_renewed_at"]) + 600
    );

    let out = ws.ok(&["renew", &id], "alice");
    let (after, timeline) = ws.show(&id, "alice");
    assert!(after["lease_renewed_at"] > before["lease_renewed_at"]);
    assert_eq!(after["claim_id"], before["claim_id"]);
    assert_eq!(
        out,
        format!("ok:renewed:{id}:{}\n", epoch(&after["lease_expires_at"]))
    );
    assert_eq!(timeline.last().unwrap(), "workflow.lease.renewed");
}

#[test]
fn renew_cascade_renews_only_descendants_the_caller_holds() {
    let ws = Ws::new();
    let epic = ws.ok(&["task", "create", "epic", "-t", "epic"], "setup");
    let epic = epic.trim_end().split(':').nth(2).unwrap().to_string();
    let mine = ws.ok(&["task", "create", "mine", "--parent", &epic], "setup");
    let mine = mine.trim_end().split(':').nth(2).unwrap().to_string();
    let theirs = ws.ok(&["task", "create", "theirs", "--parent", &epic], "setup");
    let theirs = theirs.trim_end().split(':').nth(2).unwrap().to_string();
    ws.ok(&["claim", &epic, "--lease", "600"], "alice");
    ws.ok(&["claim", &mine, "--lease", "600"], "alice");
    ws.ok(&["claim", &theirs, "--lease", "600"], "bob");

    let out = ws.ok(&["renew", &epic, "--cascade"], "alice");
    assert!(out.contains(&format!("ok:renewed:{epic}:")), "{out}");
    assert!(out.contains(&format!("ok:renewed:{mine}:")), "{out}");
    assert!(!out.contains(&theirs), "{out}");
    let (_, timeline) = ws.show(&theirs, "bob");
    assert!(!timeline.iter().any(|t| t == "workflow.lease.renewed"));
}

#[test]
fn release_of_another_actors_live_claim_needs_force_and_reason() {
    let ws = Ws::new();
    let id = ws.create("work");
    ws.ok(&["claim", &id, "--lease", "600"], "alice");
    let (shown, _) = ws.show(&id, "bob");

    let err = ws.fails(&["release", &id], "bob");
    assert!(err.contains("alice"), "{err}");
    assert!(err.contains(&shown["lease_expires_at"]), "{err}");
    assert!(err.contains("--force"), "{err}");

    let err = ws.fails(&["release", &id, "--force"], "bob");
    assert!(err.contains("--reason"), "{err}");
    let err = ws.fails(&["release", &id, "--force", "--reason", " "], "bob");
    assert!(err.contains("--reason"), "{err}");
    assert_eq!(ws.show(&id, "bob").0["status"], "in-progress");

    assert_eq!(
        ws.ok(
            &["release", &id, "--force", "--reason", "agent died"],
            "bob"
        ),
        format!("ok:released:{id}\n")
    );
    assert_eq!(ws.show(&id, "bob").0["status"], "open");
}

#[test]
fn release_of_own_unleased_or_stale_claim_works_as_today() {
    let ws = Ws::new();
    let own = ws.create("own");
    ws.ok(&["claim", &own, "--lease", "600"], "alice");
    ws.ok(&["release", &own], "alice");

    let unleased = ws.create("unleased");
    ws.ok(&["claim", &unleased, "--lease", "0"], "alice");
    ws.ok(&["release", &unleased], "bob");

    let stale = ws.create("stale");
    ws.seed_expired_claim(&stale);
    assert_eq!(ws.show(&stale, "bob").0["claimed_by"], "ghost");
    ws.ok(&["release", &stale], "bob");
    assert_eq!(ws.show(&stale, "bob").0["status"], "open");
}

#[test]
fn steal_is_refused_on_open_and_on_live_claims() {
    let ws = Ws::new();
    let id = ws.create("work");
    let err = ws.fails(&["claim", &id, "--steal"], "bob");
    assert!(err.contains("open"), "{err}");
    assert!(err.contains("cn claim"), "{err}");

    ws.ok(&["claim", &id, "--lease", "600"], "alice");
    let (shown, _) = ws.show(&id, "bob");
    let err = ws.fails(&["claim", &id, "--steal"], "bob");
    assert!(err.contains("alice"), "{err}");
    assert!(err.contains(&shown["lease_expires_at"]), "{err}");
    let (after, timeline) = ws.show(&id, "bob");
    assert_eq!(after["claimed_by"], "alice");
    assert!(!timeline.iter().any(|t| t == "workflow.released"));
}

#[test]
fn steal_after_expiry_writes_the_pair_and_takes_the_claim() {
    let ws = Ws::new();
    let id = ws.create("work");
    ws.seed_expired_claim(&id);

    let out = ws.ok(&["claim", &id, "--steal", "--lease", "600"], "thief");
    assert_eq!(out, format!("ok:stolen:{id}:ghost\n"));

    let (shown, timeline) = ws.show(&id, "thief");
    assert_eq!(shown["claimed_by"], "thief");
    assert_eq!(shown["lease_secs"], "600");
    let n = timeline.len();
    assert_eq!(
        &timeline[n - 2..],
        ["workflow.released", "workflow.claimed"],
        "{timeline:?}"
    );

    let events = ws.raw_events(&id);
    let (_, release) = events
        .iter()
        .find(|(t, p)| t == "workflow.released" && p["steal"] == json!(true))
        .expect("steal release");
    let (_, claim) = events
        .iter()
        .rfind(|(t, _)| t == "workflow.claimed")
        .unwrap();
    assert_eq!(release["claim_id"], GHOST_CLAIM);
    assert_eq!(release["released_from"], "ghost");
    assert_eq!(release["agent_id"], "thief");
    assert_eq!(
        release["reason"],
        "lease expired at 2020-01-01T00:01:00.000Z"
    );
    assert_eq!(claim["pair"], release["nonce"]);
    assert_eq!(claim["agent_id"], "thief");
    assert_eq!(shown["claim_id"], claim["nonce"].as_str().unwrap());
    let release_at = DateTime::parse_from_rfc3339(release["at"].as_str().unwrap()).unwrap();
    let claim_at = DateTime::parse_from_rfc3339(claim["at"].as_str().unwrap()).unwrap();
    assert_eq!((claim_at - release_at).num_milliseconds(), 1);
}

#[test]
fn list_stale_column_and_filter() {
    let ws = Ws::new();
    let open = ws.create("open");
    let live = ws.create("live");
    let unleased = ws.create("unleased");
    let stale = ws.create("stale");
    ws.ok(&["claim", &live, "--lease", "600"], "alice");
    ws.ok(&["claim", &unleased, "--lease", "0"], "alice");
    ws.seed_expired_claim(&stale);

    let all = rows(&ws.ok(&["list"], "alice"));
    let col = |id: &str| all.iter().find(|r| r[0] == id).unwrap()[9].clone();
    assert_eq!(col(&open), "-");
    assert_eq!(col(&live), "no");
    assert_eq!(col(&unleased), "-");
    assert_eq!(col(&stale), "yes");

    let only = rows(&ws.ok(&["list", "--stale"], "alice"));
    assert_eq!(only.len(), 1);
    assert_eq!(only[0][0], stale);

    let table = ws.ok(&["list", "--format", "table"], "alice");
    assert!(table.contains("Stale"), "{table}");
}

#[test]
fn ready_unchanged_without_stale_and_appends_stale_claims_with_it() {
    let ws = Ws::new();
    let open = ws.create("open");
    let live = ws.create("live");
    let stale = ws.create("stale");
    ws.ok(&["claim", &live, "--lease", "600"], "alice");
    ws.seed_expired_claim(&stale);

    let plain = rows(&ws.ok(&["ready"], "alice"));
    assert_eq!(plain.len(), 1);
    assert_eq!(plain[0][0], open);

    let with_stale = rows(&ws.ok(&["ready", "--stale"], "alice"));
    let ids: Vec<&str> = with_stale.iter().map(|r| r[0].as_str()).collect();
    assert_eq!(ids, [open.as_str(), stale.as_str()]);
    assert_eq!(with_stale[1][9], "yes");
}

#[test]
fn show_and_list_warn_an_actor_whose_steal_did_not_apply() {
    let ws = Ws::new();
    let id = ws.create("work");
    ws.seed_expired_claim(&id);
    ws.ok(&["claim", &id, "--steal"], "thief-a");

    // An earlier steal by another replica arrives through sync.
    ws.seed(
        &id,
        &[
            (
                "workflow.released",
                json!({
                    "agent_id": "thief-b", "released_from": "ghost",
                    "claim_id": GHOST_CLAIM, "steal": true,
                    "reason": "lease expired at 2020-01-01T00:01:00.000Z",
                    "at": "2021-01-01T00:00:00.000Z",
                    "nonce": "000000000000000000000000000000b1",
                }),
            ),
            (
                "workflow.claimed",
                json!({
                    "agent_id": "thief-b", "lease_secs": 600,
                    "pair": "000000000000000000000000000000b1",
                    "at": "2021-01-01T00:00:00.001Z",
                    "nonce": "000000000000000000000000000000b2",
                }),
            ),
        ],
    );

    let (status, out, err) = ws.run(&["show", &id], "thief-a");
    assert!(status.success(), "{err}");
    assert_eq!(parse_show(&out).0["claimed_by"], "thief-b");
    assert!(err.contains("did not apply"), "{err}");
    assert!(err.contains("thief-b"), "{err}");

    let (status, _, err) = ws.run(&["list"], "thief-a");
    assert!(status.success());
    assert!(err.contains("did not apply"), "{err}");

    ws.show(&id, "thief-b");
    ws.ok(&["list"], "thief-b");
}
