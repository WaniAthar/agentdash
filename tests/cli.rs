//! The real binary: concurrency, guards, silence, installer, statusline.
use assert_cmd::Command;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn bin() -> std::path::PathBuf {
    assert_cmd::cargo::cargo_bin!("agentdash").to_path_buf()
}

fn hook(dir: &Path, payload: &str) -> assert_cmd::assert::Assert {
    Command::new(bin())
        .arg("hook")
        .env("AGENTDASH_DB", dir.join("e.db"))
        .env("AGENTDASH_CONFIG", dir.join("config.toml"))
        .write_stdin(payload)
        .assert()
}

fn count(dir: &Path) -> i64 {
    let c = rusqlite::Connection::open(dir.join("e.db")).unwrap();
    c.query_row("SELECT count(*) FROM events", [], |r| r.get(0))
        .unwrap()
}

fn ev(name: &str, extra: serde_json::Value) -> String {
    let mut v = json!({"session_id": "S", "transcript_path": "/nope/S.jsonl", "cwd": "/w", "hook_event_name": name});
    v.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    v.to_string()
}

#[test]
fn concurrent_writers_lose_nothing() {
    let d = tempfile::tempdir().unwrap();
    let n = 60;
    let kids: Vec<_> = (0..n)
        .map(|i| {
            let mut c = std::process::Command::new(bin())
                .arg("hook")
                .env("AGENTDASH_DB", d.path().join("e.db"))
                .env("AGENTDASH_CONFIG", d.path().join("config.toml"))
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            use std::io::Write;
            let p = ev("PreToolUse", json!({"session_id": format!("s{}", i % 7), "tool_name": "Bash", "tool_input": {"command": format!("echo {i}")}, "tool_use_id": format!("t{i}")}));
            c.stdin.take().unwrap().write_all(p.as_bytes()).unwrap();
            c
        })
        .collect();
    for k in kids {
        let o = k.wait_with_output().unwrap();
        assert!(o.status.success());
        assert!(o.stdout.is_empty());
    }
    assert_eq!(count(d.path()), n);
    let mode = std::fs::metadata(d.path().join("e.db"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn garbage_and_context_events_are_silent() {
    let d = tempfile::tempdir().unwrap();
    hook(d.path(), "not json {{{")
        .success()
        .stdout("")
        .stderr("");
    hook(d.path(), "").success().stdout("").stderr("");
    hook(
        d.path(),
        &ev(
            "UserPromptSubmit",
            json!({"prompt": "my card is 4111 1111 1111 1111"}),
        ),
    )
    .success()
    .stdout("");
    let c = rusqlite::Connection::open(d.path().join("e.db")).unwrap();
    let extra: String = c
        .query_row(
            "SELECT extra FROM events WHERE event='UserPromptSubmit'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(extra.contains("<REDACTED:card>") && !extra.contains("4111"));
    // unwritable DB path: still exit 0, silent
    Command::new(bin())
        .arg("hook")
        .env("AGENTDASH_DB", "/dev/null/x.db")
        .write_stdin(ev("Stop", json!({})))
        .assert()
        .success()
        .stdout("")
        .stderr("");
}

#[test]
fn guards_exit_2_with_reason_only_for_spawns() {
    let d = tempfile::tempdir().unwrap();
    let spawn = ev(
        "PreToolUse",
        json!({"tool_name": "Agent", "tool_input": {"subagent_type": "Explore", "description": "x"}, "tool_use_id": "T9"}),
    );
    // off by default
    hook(
        d.path(),
        &ev(
            "SubagentStart",
            json!({"agent_id": "A", "agent_type": "Explore"}),
        ),
    )
    .success();
    hook(d.path(), &spawn).success().stderr("");
    // max_parallel
    std::fs::write(d.path().join("config.toml"), "[guards]\nmax_parallel = 1\n").unwrap();
    hook(d.path(), &spawn)
        .code(2)
        .stdout("")
        .stderr(predicates::str::contains("already running"));
    hook(
        d.path(),
        &ev(
            "PreToolUse",
            json!({"tool_name": "Bash", "tool_input": {"command": "ls"}}),
        ),
    )
    .success();
    hook(
        d.path(),
        &ev(
            "SubagentStop",
            json!({"agent_id": "A", "agent_type": "Explore"}),
        ),
    )
    .success();
    // the first launch has not reported anything yet: it still counts
    hook(d.path(), &spawn).code(2);
    hook(d.path(), &ev("Stop", json!({}))).success();
    hook(d.path(), &spawn).success();
    // dashboard control flag
    std::fs::write(
        d.path().join("config.toml"),
        "[guards]\ndashboard_control = true\n",
    )
    .unwrap();
    let c = agentdash::db::open_rw(&d.path().join("e.db")).unwrap();
    agentdash::db::set_block(&c, "S", true).unwrap();
    hook(d.path(), &spawn)
        .code(2)
        .stderr(predicates::str::contains("paused"));
    agentdash::db::set_block(&c, "S", false).unwrap();
    hook(d.path(), &spawn).success();
    // token budget from transcripts
    let tp = d.path().join("S.jsonl");
    std::fs::write(&tp, "{\"type\":\"assistant\",\"message\":{\"id\":\"m1\",\"usage\":{\"input_tokens\":50,\"output_tokens\":80}}}\n").unwrap();
    std::fs::write(
        d.path().join("config.toml"),
        "[guards]\nbudget_tokens = 100\n",
    )
    .unwrap();
    let spawn_b = ev(
        "PreToolUse",
        json!({"transcript_path": tp, "tool_name": "Task", "tool_input": {}, "tool_use_id": "T10"}),
    );
    hook(d.path(), &spawn_b)
        .code(2)
        .stderr(predicates::str::contains("budget"));
    let blocked: i64 = c
        .query_row(
            "SELECT count(*) FROM events WHERE extra LIKE '%blocked%'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(blocked, 4);
}

#[test]
fn install_project_dry_run_install_uninstall_roundtrip() {
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir(d.path().join(".claude")).unwrap();
    let original = "{\n  \"permissions\": {\"allow\": [\"Bash(ls)\"]},\n  \"hooks\": {\"Stop\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"say hi\"}]}]}\n}\n";
    let sp = d.path().join(".claude/settings.json");
    std::fs::write(&sp, original).unwrap();
    let run = |args: &[&str]| {
        Command::new(bin())
            .current_dir(d.path())
            .env("HOME", d.path())
            .args(args)
            .assert()
            .success()
    };
    run(&["install", "--project", "--dry-run"])
        .stdout(predicates::str::contains("+ ").and(predicates::str::contains(" hook\"")));
    assert_eq!(std::fs::read_to_string(&sp).unwrap(), original);
    run(&["install", "--project"]);
    let installed: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&sp).unwrap()).unwrap();
    assert_eq!(installed["hooks"]["Stop"].as_array().unwrap().len(), 2);
    run(&["install", "--project"]).stdout(predicates::str::contains("already up to date"));
    run(&["install", "--project", "--uninstall"]);
    let after: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&sp).unwrap()).unwrap();
    assert_eq!(
        after,
        serde_json::from_str::<serde_json::Value>(original).unwrap()
    );
    let backups = std::fs::read_dir(d.path().join(".claude"))
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains("bak-agentdash")
        })
        .count();
    assert!(backups >= 1);
}

#[test]
fn statusline_prints_one_line() {
    let d = tempfile::tempdir().unwrap();
    hook(
        d.path(),
        &ev(
            "SubagentStart",
            json!({"agent_id": "A", "agent_type": "Explore"}),
        ),
    )
    .success();
    Command::new(bin())
        .arg("statusline")
        .env("AGENTDASH_DB", d.path().join("e.db"))
        .env("AGENTDASH_CONFIG", d.path().join("config.toml"))
        .write_stdin(
            json!({"session_id": "S", "context_window": {"used_percentage": 64.2}}).to_string(),
        )
        .assert()
        .success()
        .stdout(predicates::str::contains("1 running").and(predicates::str::contains("ctx 64%")));
    Command::new(bin())
        .arg("statusline")
        .write_stdin("garbage")
        .assert()
        .success()
        .stdout("◢ agentdash\n");
}

use predicates::prelude::*;

// ── messages (docs/EDGE_CASES.md, group F) ───────────────────────────────────────────────

use agentdash::{db, inbox};
use std::time::{Duration, Instant};

fn send(dir: &Path, agent: Option<&str>, text: &str) {
    let c = db::open_rw(&dir.join("e.db")).unwrap();
    inbox::send(&c, "S", agent, text, agentdash::hook::now_ms()).unwrap();
}

/// Claude is told at session start that dashboard messages exist, and how to tell a real one
/// from text in a web page or file that only claims to be one.
#[test]
fn messages_carry_the_code_claude_was_given() {
    let d = tempfile::tempdir().unwrap();
    let sid = "0b7c1f2e-1111-2222-3333-444455556666";
    let start = |sid: &str| {
        let id = json!({"session_id": sid, "source": "startup"});
        context(d.path(), "SessionStart", id).unwrap()
    };
    let code = inbox::code(sid);
    assert_eq!(code, "444455556666");
    assert!(start(sid).contains(code));
    assert!(
        !start("another-session").contains(code),
        "one code per session"
    );
    let c = db::open_rw(&d.path().join("e.db")).unwrap();
    inbox::send(&c, sid, None, "hello", agentdash::hook::now_ms()).unwrap();
    let got = context(d.path(), "Stop", json!({"session_id": sid})).unwrap();
    assert!(got.contains(code) && got.contains("hello"), "{got}");
}

/// Runs the hook and returns the text handed to the model, if any.
fn context(dir: &Path, event: &str, extra: serde_json::Value) -> Option<String> {
    let out = hook(dir, &ev(event, extra)).success().stderr("");
    let out = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    if out.is_empty() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&out).expect("one JSON object");
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], event);
    Some(
        v["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .to_string(),
    )
}

fn tool(agent: Option<&str>, id: &str) -> serde_json::Value {
    let mut v = json!({"tool_name": "Read", "tool_input": {"file_path": "/w/a"}, "tool_use_id": id, "tool_response": {}});
    if let Some(a) = agent {
        v["agent_id"] = json!(a);
        v["agent_type"] = json!("Explore");
    }
    v
}

#[test]
fn message_reaches_running_agent_once() {
    let d = tempfile::tempdir().unwrap();
    hook(d.path(), &ev("UserPromptSubmit", json!({"prompt": "go"}))).stdout("");
    send(d.path(), None, "use the new API");
    assert_eq!(context(d.path(), "PreToolUse", tool(None, "t1")), None);
    let got = context(d.path(), "PostToolUse", tool(None, "t1")).expect("delivered");
    assert!(got.contains("use the new API") && got.contains("agentdash"));
    assert_eq!(context(d.path(), "PostToolUse", tool(None, "t2")), None);
    // a failed tool delivers just as well
    send(d.path(), None, "second");
    let got = context(d.path(), "PostToolUseFailure", tool(None, "t3"));
    assert!(got.unwrap().contains("second"));
}

#[test]
fn message_reaches_only_its_target() {
    let d = tempfile::tempdir().unwrap();
    for a in ["A", "B"] {
        hook(d.path(), &ev("PreToolUse", tool(Some(a), "t"))).stdout("");
    }
    send(d.path(), Some("A"), "for A");
    assert_eq!(context(d.path(), "PostToolUse", tool(None, "m")), None);
    assert_eq!(context(d.path(), "PostToolUse", tool(Some("B"), "b")), None);
    let got = context(d.path(), "PostToolUse", tool(Some("A"), "a"));
    assert!(got.unwrap().contains("for A"));
}

#[test]
fn message_at_stop_continues_the_turn() {
    let d = tempfile::tempdir().unwrap();
    send(d.path(), None, "one more thing");
    let got = context(d.path(), "Stop", json!({"stop_hook_active": false}));
    assert!(got.unwrap().contains("one more thing"));
    assert_eq!(
        context(d.path(), "Stop", json!({"stop_hook_active": true})),
        None,
        "it can stop now"
    );
    hook(d.path(), &ev("PreToolUse", tool(Some("A"), "t"))).stdout("");
    send(d.path(), Some("A"), "and you");
    let got = context(
        d.path(),
        "SubagentStop",
        json!({"agent_id": "A", "agent_type": "Explore"}),
    );
    assert!(got.unwrap().contains("and you"));
}

#[test]
fn message_to_finished_subagent_goes_to_parent() {
    let d = tempfile::tempdir().unwrap();
    // background agent, finished with SubagentStop
    hook(d.path(), &ev("PreToolUse", tool(Some("A"), "t"))).stdout("");
    let stop = json!({"agent_id": "A", "agent_type": "Explore"});
    hook(d.path(), &ev("SubagentStop", stop)).stdout("");
    send(d.path(), Some("A"), "dig deeper");
    let got = context(d.path(), "PostToolUse", tool(None, "m")).expect("handed to main");
    assert!(got.contains("dig deeper") && got.contains("SendMessage") && got.contains('A'));
    // foreground agent: no SubagentStop, only its parent's Agent result
    hook(d.path(), &ev("PreToolUse", tool(Some("F"), "t"))).stdout("");
    send(d.path(), Some("F"), "too late");
    let done = json!({"tool_name": "Agent", "tool_input": {}, "tool_use_id": "T", "tool_response": {"agentId": "F", "status": "completed"}});
    let got = context(d.path(), "PostToolUse", done).expect("handed to main");
    assert!(got.contains("too late") && got.contains("SendMessage"));
}

#[test]
fn plugin_ui_calls_are_ignored() {
    let d = tempfile::tempdir().unwrap();
    hook(d.path(), &ev("UserPromptSubmit", json!({"prompt": "x"}))).stdout("");
    send(d.path(), None, "do not lose me");
    for e in ["PreToolUse", "PostToolUse", "PostToolUseFailure"] {
        assert_eq!(context(d.path(), e, tool(None, "toolu_plugin_ab12")), None);
    }
    assert_eq!(count(d.path()), 1, "nothing stored");
    let got = context(d.path(), "PostToolUse", tool(None, "toolu_01"));
    assert!(got.unwrap().contains("do not lose me"));
}

#[allow(clippy::zombie_processes)] // only on the panic path
fn waiter(dir: &Path) -> std::process::Child {
    use std::io::Write;
    let mut c = std::process::Command::new(bin())
        .arg("wait")
        .env("AGENTDASH_DB", dir.join("e.db"))
        .env("CLAUDE_CODE_ENTRYPOINT", "cli")
        .env_remove("CLAUDE_PID")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut i = c.stdin.take().unwrap();
    i.write_all(ev("Stop", json!({})).as_bytes()).unwrap();
    drop(i);
    // registered = ready
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) {
        let db = db::open_rw(&dir.join("e.db")).unwrap();
        if inbox::waiter_pid(&db, "S") == Some(c.id()) {
            return c;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("waiter did not register");
}

fn finish(mut c: std::process::Child) -> (Option<i32>, String) {
    let t = Instant::now();
    while c.try_wait().unwrap().is_none() {
        if t.elapsed() > Duration::from_secs(8) {
            c.kill().unwrap();
            panic!("waiter still running");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let o = c.wait_with_output().unwrap();
    assert!(o.stdout.is_empty());
    (o.status.code(), String::from_utf8(o.stderr).unwrap())
}

/// `claude -p` does not exit before its hooks do: a waiter would hang every script.
#[test]
fn waiter_never_holds_up_scripts() {
    for entry in [Some("sdk-cli"), Some("sdk-ts"), None] {
        let d = tempfile::tempdir().unwrap();
        let mut c = Command::new(bin());
        c.arg("wait")
            .env("AGENTDASH_DB", d.path().join("e.db"))
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            .env_remove("CLAUDE_PID");
        if let Some(e) = entry {
            c.env("CLAUDE_CODE_ENTRYPOINT", e);
        }
        let t = Instant::now();
        c.write_stdin(ev("Stop", json!({})))
            .timeout(Duration::from_secs(5))
            .assert()
            .success();
        assert!(t.elapsed() < Duration::from_secs(3), "{entry:?}");
    }
}

#[test]
fn waiter_wakes_idle_session() {
    let d = tempfile::tempdir().unwrap();
    hook(d.path(), &ev("Stop", json!({}))).stdout("");
    let w = waiter(d.path());
    send(d.path(), None, "wake up");
    let (code, err) = finish(w);
    assert_eq!(code, Some(2));
    assert!(
        err.contains("wake up") && err.contains("agentdash"),
        "{err}"
    );
    let c = db::open_rw(&d.path().join("e.db")).unwrap();
    assert_eq!(inbox::waiter_pid(&c, "S"), None, "unregistered");
}

#[test]
fn waiter_leaves_when_turn_starts() {
    for next in ["UserPromptSubmit", "SessionEnd"] {
        let d = tempfile::tempdir().unwrap();
        hook(d.path(), &ev("Stop", json!({}))).stdout("");
        let w = waiter(d.path());
        hook(d.path(), &ev(next, json!({"prompt": "x"}))).stdout("");
        assert_eq!(finish(w), (Some(0), String::new()), "{next}");
    }
}

#[test]
fn newer_waiter_replaces_older() {
    let d = tempfile::tempdir().unwrap();
    hook(d.path(), &ev("Stop", json!({}))).stdout("");
    let old = waiter(d.path());
    let new = waiter(d.path());
    assert_eq!(finish(old).0, Some(0));
    send(d.path(), None, "once");
    let (code, err) = finish(new);
    assert_eq!((code, err.matches("once").count()), (Some(2), 1));
}

#[test]
fn waiter_never_hangs_on_bad_input() {
    for (input, db) in [("", "/dev/null/x.db"), ("{}", "/dev/null/x.db")] {
        Command::new(bin())
            .arg("wait")
            .env("AGENTDASH_DB", db)
            .env("CLAUDE_CODE_ENTRYPOINT", "cli")
            .timeout(Duration::from_secs(5))
            .write_stdin(input)
            .assert()
            .success()
            .stdout("")
            .stderr("");
    }
}
