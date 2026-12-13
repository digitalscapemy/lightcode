//! The real binary against a real server: the whole road an agent's `lc` takes.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_lc::lc::ok;
use core_lc::lc_server::{LcHandler, LcServer};
use serde_json::{Map, Value, json};

/// Answers `ls` with one pane: the caller's, as the server resolved it.
struct OnePane;
impl LcHandler for OnePane {
    fn handle(&self, req: Map<String, Value>, reply: Box<dyn FnOnce(Value) + Send>) {
        let verified = !req.contains_key("unverified");
        let from = req.get("from").or_else(|| req.get("claimedFrom")).cloned().unwrap_or(Value::Null);
        reply(ok(json!({ "panes": [{
            "pane": from, "tab": "t", "status": if verified { "idle" } else { "unverified" },
            "tool": null, "contextTokens": 12000, "contextWindow": 200000, "cwd": "/repo",
            "branch": "main", "worktree": false, "role": null, "self": true
        }]})));
    }
}

fn lc(server: &LcServer, token: &str, args: &[&str]) -> (std::process::Output, Duration) {
    let started = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_lc"))
        .args(args)
        .env("LIGHTCODE_LC_SOCKET", server.path())
        .env("LIGHTCODE_LC_TOKEN", token)
        .env("LIGHTCODE_PANE", "p_claimed")
        .output()
        .unwrap();
    (out, started.elapsed())
}

#[test]
fn lc_talks_to_the_app_and_is_fast() {
    let d = tempfile::tempdir().unwrap();
    let path = if cfg!(windows) {
        PathBuf::from(format!(r"\\.\pipe\lightcode-lc-e2e-{}", std::process::id()))
    } else {
        d.path().join("lc-e2e.sock")
    };
    let server = LcServer::at(path, d.path().into(), Arc::new(OnePane));
    server.set_enabled(true).unwrap();
    let token = server.issue_token("p_real");

    // The token names the caller, whatever LIGHTCODE_PANE claims.
    let (out, _) = lc(&server, &token, &["ls"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), "* p_real  idle      12k/200k     main                      /repo");

    // Warm, then time ten calls.
    let times: Vec<Duration> = (0..10).map(|_| lc(&server, &token, &["ls", "--json"]).1).collect();
    let mut sorted = times.clone();
    sorted.sort();
    let median = sorted[5];
    eprintln!("lc ls round trip: median {median:?}, all {times:?}");
    assert!(median < Duration::from_millis(250), "median {median:?}");

    // A stale token: the claim survives only as a claim.
    let (stale, _) = lc(&server, "not-a-token", &["ls"]);
    assert!(String::from_utf8_lossy(&stale.stdout).contains("p_claimed  unverified"));

    // Bad usage exits 2 without touching the socket; switched off exits 1.
    assert_eq!(lc(&server, &token, &["wait", "p", "--for", "lunch"]).0.status.code(), Some(2));
    server.set_enabled(false).unwrap();
    let (off, _) = lc(&server, &token, &["ls"]);
    assert_eq!(off.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&off.stderr).contains("not listening"));
}
