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
    hook(d.path(), &ev("SessionStart", json!({"source": "startup"})))
        .success()
        .stdout("");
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
    assert_eq!(blocked, 3);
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
