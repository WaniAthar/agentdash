//! docs/EDGE_CASES.md, group I: tool calls as things with a start, an end and an outcome.
use agentdash::calls::{
    calls, station, turns, usual, work, Call, FILES, GIT, SEARCH, SHELL, TESTS, WEB,
};
use agentdash::db::Event;
use serde_json::{json, Value};

fn ev(ts: i64, event: &str, agent: &str, tool: &str, id: &str, label: &str, extra: Value) -> Event {
    let s = |x: &str| (!x.is_empty()).then(|| x.to_string());
    Event {
        ts,
        session_id: "s".into(),
        event: event.into(),
        agent_id: s(agent),
        agent_type: s(agent),
        tool: s(tool),
        tool_use_id: s(id),
        label: s(label),
        cwd: Some("/w".into()),
        extra,
        ..Default::default()
    }
}
fn pre(ts: i64, id: &str, label: &str) -> Event {
    ev(ts, "PreToolUse", "", "Bash", id, label, json!({}))
}
fn post(ts: i64, id: &str, label: &str) -> Event {
    ev(ts, "PostToolUse", "", "Bash", id, label, json!({}))
}
fn plain(ts: i64, event: &str) -> Event {
    ev(ts, event, "", "", "", "", json!({}))
}
fn prompt(ts: i64, text: &str) -> Event {
    let x = json!({ "prompt": text });
    ev(ts, "UserPromptSubmit", "", "", "", "", x)
}
fn by<'a>(cs: &'a [Call], label: &str) -> &'a Call {
    cs.iter().find(|c| c.label == label).unwrap()
}

#[test]
fn stations() {
    let sh = |c: &str| station("Bash", Some(c));
    assert_eq!(sh("cargo test"), Some(TESTS));
    assert_eq!(sh("git push"), Some(GIT));
    assert_eq!(sh("gh pr list"), Some(GIT));
    assert_eq!(sh("rg foo src"), Some(SEARCH));
    assert_eq!(sh("curl x.dev"), Some(WEB));
    assert_eq!(sh("npm install"), Some(WEB));
    assert_eq!(sh("ls"), Some(SHELL));
    assert_eq!(station("Edit", Some("a.rs")), Some(FILES));
    assert_eq!(station("Agent", None), None, "between agents, not a place");
    assert_eq!(station("SubagentHandback", None), None);
    assert!(station("mcp__x__get_it", None).is_some());
    assert!(station("", None).is_some());
}

#[test]
fn pairs_start_and_end() {
    let cs = calls(&[
        pre(10, "a", "ls"),
        pre(20, "b", "cargo test"),
        ev(25, "PreToolUse", "X", "Read", "c", "/w/src/a.rs", json!({})),
        post(30, "b", "cargo test"),
        ev(
            40,
            "PostToolUseFailure",
            "",
            "Bash",
            "a",
            "ls",
            json!({"error": "no such dir"}),
        ),
        // an id we never saw starting
        post(50, "zzz", "make"),
    ]);
    assert_eq!(cs.len(), 3);
    assert_eq!(
        (by(&cs, "cargo test").start, by(&cs, "cargo test").end),
        (20, Some(30))
    );
    assert_eq!(by(&cs, "ls").end, Some(40));
    assert_eq!(by(&cs, "ls").failed.as_deref(), Some("no such dir"));
    assert_eq!(by(&cs, "cargo test").failed, None);
    let c = by(&cs, "src/a.rs"); // shown relative to the project
    assert_eq!((c.agent.as_deref(), c.end), (Some("X"), None));
}

#[test]
fn unfinished_calls_end_with_the_turn() {
    let over = |last: Event| {
        let c = calls(&[pre(10, "a", "ls"), last]).remove(0);
        assert!(c.failed.is_none() && c.cut, "{c:?}");
        c.end
    };
    assert_eq!(over(plain(50, "Stop")), Some(50));
    assert_eq!(over(plain(50, "SessionEnd")), Some(50));
    assert_eq!(over(prompt(50, "never mind")), Some(50));
    let x = json!({"interrupt": true, "error": "interrupted"});
    assert_eq!(
        over(ev(50, "PostToolUseFailure", "", "Bash", "a", "ls", x)),
        Some(50)
    );
    // the main agent stopping says nothing about its background agents
    let cs = calls(&[
        ev(10, "PreToolUse", "X", "Bash", "a", "ls", json!({})),
        plain(20, "Stop"),
    ]);
    assert_eq!(cs[0].end, None);
    let cs = calls(&[
        ev(10, "PreToolUse", "X", "Bash", "a", "ls", json!({})),
        plain(20, "SessionEnd"),
    ]);
    assert_eq!(cs[0].end, Some(20));
}

#[test]
fn reports_do_not_end_calls() {
    let x = json!({"notifications": [{"task_id": "t", "status": "completed"}]});
    let cs = calls(&[
        pre(10, "a", "ls"),
        ev(20, "UserPromptSubmit", "", "", "", "", x),
    ]);
    assert_eq!(cs[0].end, None);
    let evs = [
        prompt(5, "go"),
        pre(10, "a", "ls"),
        prompt(20, "<agent-message from=\"a1\"> done"),
    ];
    let cs = calls(&evs);
    assert_eq!(cs[0].end, None);
    assert_eq!(turns(&evs, &cs, 30).len(), 1, "you did not ask that");
}

#[test]
fn approval_time_is_yours() {
    let ask = |ts| ev(ts, "PermissionRequest", "", "Bash", "", "rm x", json!({}));
    let cs = calls(&[
        pre(1_000, "a", "rm x"),
        ask(2_000),
        ev(
            62_500,
            "PostToolUse",
            "",
            "Bash",
            "a",
            "rm x",
            json!({"duration_ms": 500}),
        ),
    ]);
    assert_eq!(cs[0].asked, Some((2_000, Some(62_000))));
    assert_eq!(cs[0].worked(99_000), 1_500);
    // still open
    let cs = calls(&[pre(1_000, "a", "rm x"), ask(2_000)]);
    assert_eq!(cs[0].asked, Some((2_000, None)));
    assert_eq!(cs[0].worked(99_000), 1_000);
    // questions are yours from the start
    let q = ev(
        5_000,
        "PreToolUse",
        "",
        "AskUserQuestion",
        "q",
        "",
        json!({}),
    );
    assert_eq!(calls(&[q])[0].asked, Some((5_000, None)));
    let denied = ev(
        3_000,
        "PermissionDenied",
        "",
        "Bash",
        "a",
        "rm x",
        json!({}),
    );
    let cs = calls(&[pre(1_000, "a", "rm x"), ask(2_000), denied]);
    assert_eq!(cs[0].failed.as_deref(), Some("denied"));
    let x = json!({"blocked": "too many agents"});
    let cs = calls(&[ev(5, "PreToolUse", "", "Agent", "g", "", x)]);
    assert_eq!(
        (cs[0].end, cs[0].failed.as_deref()),
        (Some(5), Some("too many agents"))
    );
}

#[test]
fn usual_needs_two_runs() {
    let run = |t: i64, took: i64, id: &str| [pre(t, id, "make x"), post(t + took, id, "make x")];
    let mut evs: Vec<Event> = run(0, 1_000, "a").into();
    evs.push(pre(100_000, "now", "make x"));
    let est = |evs: &[Event]| {
        let cs = calls(evs);
        usual(&cs, cs.last().unwrap())
    };
    assert_eq!(est(&evs), None);
    evs.splice(2..2, run(10_000, 9_000, "b"));
    evs.splice(4..4, run(30_000, 3_000, "c"));
    assert_eq!(est(&evs), Some(3_000));
    // one that was cut off says nothing about how long it takes
    evs.splice(6..6, [pre(50_000, "d", "make x"), plain(99_000, "Stop")]);
    assert_eq!(est(&evs), Some(3_000));
    // cut to the same beginning, but not the same command
    let mut other: Vec<Event> = run(0, 5_000, "a").into();
    other.extend(run(10_000, 5_000, "b"));
    other.push(pre(20_000, "c", "make x"));
    for (i, e) in other.iter_mut().enumerate() {
        e.label = Some("cd /somewhere/deep…".into());
        e.extra = json!({"about": format!("thing {}", i / 2)});
    }
    assert_eq!(est(&other), None);
    // the exact test command is new, but tests here have run before
    let cs = calls(&[
        pre(0, "a", "cargo test one"),
        post(4_000, "a", "cargo test one"),
        pre(5_000, "b", "cargo test two"),
        post(11_000, "b", "cargo test two"),
        pre(20_000, "c", "cargo test three"),
    ]);
    assert_eq!(usual(&cs, &cs[2]), Some(5_000));
}

#[test]
fn turns_are_what_you_asked() {
    let file =
        |ts, name: &str, tool: &str, id: &str, f: &str| ev(ts, name, "", tool, id, f, json!({}));
    let report = json!({"notifications": [{"task_id": "t", "status": "completed"}]});
    let evs = [
        file(1, "PreToolUse", "Read", "0", "/w/early.rs"), // before any prompt we saw
        prompt(1_000, "fix the login"),
        file(2_000, "PreToolUse", "Edit", "1", "/w/a.rs"),
        file(3_000, "PostToolUse", "Edit", "1", "/w/a.rs"),
        file(3_000, "PreToolUse", "Edit", "2", "/w/a.rs"),
        file(4_000, "PostToolUse", "Edit", "2", "/w/a.rs"),
        pre(4_000, "3", "cargo test"),
        ev(
            6_000,
            "PostToolUseFailure",
            "",
            "Bash",
            "3",
            "cargo test",
            json!({"error": "x"}),
        ),
        pre(7_000, "4", "cargo test"),
        post(9_000, "4", "cargo test"),
        plain(10_000, "Stop"),
        // hours later a background agent reports: same request
        ev(5_000_000, "UserPromptSubmit", "", "", "", "", report),
        plain(5_001_000, "Stop"),
        prompt(6_000_000, "and the logout"),
        prompt(6_002_000, "actually, stop"),
    ];
    let cs = calls(&evs);
    let ts = turns(&evs, &cs, 6_010_000);
    let names: Vec<&str> = ts.iter().map(|t| t.prompt.as_str()).collect();
    assert_eq!(names, ["fix the login", "and the logout", "actually, stop"]);
    let t = &ts[0];
    assert_eq!((t.took, t.files, t.calls, t.failed), (10_000, 1, 4, 1));
    assert_eq!(t.tests, Some(true), "the last run counts");
    assert_eq!((t.tools, t.waited), (6_000, 0)); // 2..6 and 7..9
    assert!(!t.open);
    assert_eq!((ts[1].took, ts[1].open), (2_000, false));
    assert_eq!((ts[2].took, ts[2].open, ts[2].tests), (8_000, true, None));
    assert!(turns(&[], &[], 5).is_empty());
}

/// Seen live: SessionEnd ("other") right after the prompt, then an hour of tool calls.
#[test]
fn work_goes_on_after_a_resume() {
    let mut evs = vec![
        prompt(1_000, "go"),
        plain(2_000, "SessionEnd"),
        pre(3_000, "a", "ls"),
        post(9_000, "a", "ls"),
    ];
    assert_eq!(work(&evs), [(1_000, Some(2_000)), (3_000, None)]);
    let t = turns(&evs, &calls(&evs), 11_000).remove(0);
    assert_eq!((t.open, t.took, t.calls), (true, 9_000, 1));
    evs.push(plain(10_000, "Stop"));
    let t = turns(&evs, &calls(&evs), 99_000).remove(0);
    assert_eq!((t.open, t.took), (false, 8_000));
}
