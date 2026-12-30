//! docs/EDGE_CASES.md, groups B, C, D and H: events + hints -> what each agent is doing.
use agentdash::db::Event;
use agentdash::state::{build, Agent, Ext, Phase, PhaseKind, Proc, Session, Status};
use agentdash::transcript::Totals;
use serde_json::{json, Value};

const STALE: i64 = 900_000;
const MAIN: &str = "/p/s.jsonl";

fn ev_in(
    sid: &str,
    ts: i64,
    event: &str,
    agent: Option<&str>,
    tool: &str,
    id: &str,
    extra: Value,
) -> Event {
    let s = |x: &str| (!x.is_empty()).then(|| x.to_string());
    Event {
        ts,
        session_id: sid.into(),
        event: event.into(),
        agent_id: agent.map(Into::into),
        agent_type: agent.map(|_| "Explore".into()),
        tool: s(tool),
        tool_use_id: s(id),
        label: extra["label"].as_str().map(String::from),
        cwd: Some("/w/app".into()),
        transcript: Some(MAIN.into()),
        extra,
        ..Default::default()
    }
}
fn ev(ts: i64, event: &str, extra: Value) -> Event {
    ev_in("s", ts, event, None, "", "", extra)
}
fn pre(ts: i64, agent: Option<&str>, tool: &str, id: &str, label: &str) -> Event {
    ev_in(
        "s",
        ts,
        "PreToolUse",
        agent,
        tool,
        id,
        json!({ "label": label }),
    )
}
fn post(ts: i64, agent: Option<&str>, tool: &str, id: &str, label: &str) -> Event {
    Event {
        event: "PostToolUse".into(),
        ..pre(ts, agent, tool, id, label)
    }
}
fn prompt(ts: i64) -> Event {
    ev(ts, "UserPromptSubmit", json!({}))
}
fn spawn(ts: i64, id: &str, desc: &str) -> Event {
    let x = json!({"subagent_type": "Explore", "description": desc});
    ev_in("s", ts, "PreToolUse", None, "Agent", id, x)
}
fn one(evs: &[Event], now: i64, x: &Ext) -> Session {
    build(evs, now, STALE, x).remove(0)
}
fn bare(evs: &[Event], now: i64) -> Session {
    one(evs, now, &Ext::default())
}
fn sub<'a>(s: &'a Session, id: &str) -> &'a Agent {
    s.subagents()
        .find(|a| a.id == id)
        .unwrap_or_else(|| panic!("no agent {id}"))
}
fn phase(path: &str, ts: i64, kind: PhaseKind) -> Ext {
    Ext {
        phases: [(path.to_string(), Phase { ts, kind })].into(),
        ..Default::default()
    }
}
fn registry(alive: bool, busy: Option<bool>, since: i64) -> Ext {
    let p = Proc {
        alive,
        busy,
        since,
        name: None,
        cwd: String::new(),
    };
    Ext {
        live: [("s".to_string(), p)].into(),
        ..Default::default()
    }
}

// ── B: right now ─────────────────────────────────────────────────────────────────────────

#[test]
fn between_tools_is_thinking_or_writing() {
    let mut evs = vec![prompt(1_000), pre(2_000, None, "Read", "t1", "/w/app/a.rs")];
    let s = bare(&evs, 2_500);
    assert_eq!(s.root.doing, "Reading a.rs", "relative to the project");
    assert_eq!(s.root.since, 2_000);
    evs.push(post(3_000, None, "Read", "t1", "/w/app/a.rs"));
    let s = bare(&evs, 4_000);
    assert_eq!((s.root.doing.as_str(), s.root.since), ("Thinking", 3_000));
    let s = one(&evs, 4_000, &phase(MAIN, 3_500, PhaseKind::Text));
    assert_eq!(s.root.doing, "Writing a reply");
    // text from before the last tool call says nothing about now
    let s = one(&evs, 4_000, &phase(MAIN, 1_500, PhaseKind::Text));
    assert_eq!(s.root.doing, "Thinking");
}

#[test]
fn parallel_tools() {
    let mut evs = vec![
        prompt(1),
        pre(2, None, "WebSearch", "a", "rust"),
        pre(3, None, "Grep", "b", "foo"),
        pre(4, None, "Glob", "c", "*.rs"),
    ];
    let s = bare(&evs, 10);
    assert_eq!(
        (s.root.doing.as_str(), s.root.in_flight),
        ("Finding files: *.rs +2", 3)
    );
    evs.push(post(5, None, "Glob", "c", "*.rs"));
    evs.push(post(6, None, "Grep", "b", "foo"));
    let s = bare(&evs, 10);
    assert_eq!(
        (s.root.doing.as_str(), s.root.since),
        ("Searching the web: rust", 2)
    );
}

#[test]
fn approval_survives_other_tools_finishing() {
    let ask = Event {
        event: "PermissionRequest".into(),
        tool_use_id: None,
        ..pre(4, None, "Bash", "", "rm y")
    };
    let mut evs = vec![
        prompt(1),
        pre(2, None, "Read", "a", "x"),
        pre(3, None, "Bash", "b", "rm y"),
        ask,
        post(5, None, "Read", "a", "x"),
    ];
    let s = bare(&evs, 10);
    assert_eq!(s.root.status, Status::Waiting);
    assert_eq!(
        (s.root.doing.as_str(), s.root.since),
        ("Needs your approval: Running rm y", 4)
    );
    // the registry can say you approved before the tool finishes
    let s = one(&evs, 9_000, &registry(true, Some(true), 6_000));
    assert_eq!(
        (s.root.status, s.root.doing.as_str()),
        (Status::Running, "Running rm y")
    );
    evs.push(post(6, None, "Bash", "b", "rm y"));
    assert_eq!(bare(&evs, 10).root.status, Status::Running);
}

#[test]
fn commands_use_their_description() {
    let about = |event: &str, tool_id: &str| {
        let x = json!({"label": "python3 - <<E ...", "about": "Count the rows"});
        ev_in("s", 2, event, None, "Bash", tool_id, x)
    };
    let mut evs = vec![prompt(1), about("PreToolUse", "t")];
    assert_eq!(bare(&evs, 5).root.doing, "Running: Count the rows");
    // what you approve is the command, not the agent's words for it
    evs.push(about("PermissionRequest", ""));
    let s = bare(&evs, 5);
    assert_eq!(
        s.root.doing,
        "Needs your approval: Running python3 - <<E ..."
    );
}

#[test]
fn questions_wait_for_you() {
    for (tool, says) in [
        ("AskUserQuestion", "Asking you a question"),
        ("ExitPlanMode", "Showing you a plan"),
    ] {
        let mut evs = vec![prompt(1), pre(2, None, tool, "q", "")];
        let s = bare(&evs, 5);
        assert_eq!(
            (s.root.status, s.root.doing.as_str()),
            (Status::Waiting, says)
        );
        evs.push(post(3, None, tool, "q", ""));
        assert_eq!(bare(&evs, 5).root.status, Status::Running);
    }
}

// ── C: idle, stopped, gone ───────────────────────────────────────────────────────────────

#[test]
fn idle_is_not_waiting() {
    let mut evs = vec![prompt(1), ev(2, "Stop", json!({}))];
    let s = bare(&evs, 5);
    assert_eq!((s.root.status, s.root.since), (Status::Idle, 2));
    assert_eq!(s.root.doing, "Your turn");
    evs.push(ev(60_000, "Notification", json!({"label": "idle_prompt"})));
    let s = bare(&evs, 60_001);
    assert_eq!((s.root.status, s.root.since), (Status::Idle, 2));
}

#[test]
fn alive_process_is_never_stale() {
    let evs = [prompt(1), ev(2, "Stop", json!({}))];
    let day = 86_400_000;
    assert_eq!(bare(&evs, day).root.status, Status::Stale);
    let s = one(&evs, day, &registry(true, Some(false), 2));
    assert_eq!(s.root.status, Status::Idle);
    // hours of silent thinking is still work
    let s = one(&evs[..1], day, &registry(true, Some(true), 1));
    assert_eq!(s.root.status, Status::Running);
}

#[test]
fn dead_process_is_stale_at_once() {
    let evs = [prompt(1), pre(2, Some("A"), "Read", "t", "x")];
    let s = one(&evs, 100, &registry(false, Some(true), 1));
    assert_eq!(s.root.status, Status::Stale);
    assert_eq!(sub(&s, "A").status, Status::Stale);
    // a clean end is an end, whatever the registry says
    let evs = [prompt(1), ev(2, "SessionEnd", json!({}))];
    let s = one(&evs, 100, &registry(false, None, 1));
    assert_eq!(s.root.status, Status::Ended);
}

#[test]
fn interrupt_without_stop_hook() {
    let mut evs = vec![prompt(1_000), pre(2_000, None, "Bash", "t", "sleep 99")];
    let x = phase(MAIN, 5_000, PhaseKind::Interrupted);
    let s = one(&evs, 9_000, &x);
    assert_eq!((s.root.status, s.root.in_flight), (Status::Idle, 0));
    assert_eq!(s.root.doing, "Interrupted, your turn");
    // a prompt after the interruption means it is working again
    evs.push(prompt(6_000));
    assert_eq!(one(&evs, 9_000, &x).root.status, Status::Running);
    // the same for a subagent, through its own transcript
    let evs = [prompt(1), pre(2, Some("A"), "Read", "t", "x")];
    let x = phase("/p/s/subagents/agent-A.jsonl", 50, PhaseKind::Interrupted);
    let s = one(&evs, 100, &x);
    let a = sub(&s, "A");
    assert_eq!((a.status, a.ended), (Status::Stopped, Some(50)));
}

#[test]
fn registry_idle_heals_missed_stop() {
    let evs = [prompt(1_000), pre(2_000, None, "Bash", "t", "x")];
    let s = one(&evs, 9_000, &registry(true, Some(false), 5_000));
    assert_eq!((s.root.status, s.root.since), (Status::Idle, 5_000));
    // the registry is older than the last hook event: the hooks win
    let s = one(&evs, 9_000, &registry(true, Some(false), 500));
    assert_eq!(s.root.status, Status::Running);
}

fn note(ts: i64, status: &str) -> Event {
    let x = json!({"notifications": [{"task_id": "A", "status": status}]});
    ev(ts, "UserPromptSubmit", x)
}

#[test]
fn killed_is_stopped_not_failed() {
    for (st, want) in [
        ("killed", Status::Stopped),
        ("failed", Status::Failed),
        ("completed", Status::Done),
    ] {
        let evs = [prompt(1), pre(2, Some("A"), "Read", "t", "x"), note(5, st)];
        assert_eq!(sub(&bare(&evs, 9), "A").status, want, "{st}");
    }
}

#[test]
fn resume_after_end() {
    let mut evs = vec![
        prompt(1),
        ev(2, "SessionEnd", json!({})),
        ev(1_000, "SessionStart", json!({"label": "resume"})),
    ];
    let s = bare(&evs, 2_000);
    assert_eq!((s.root.status, s.root.ended), (Status::Idle, None));
    evs.push(prompt(1_500));
    assert_eq!(bare(&evs, 2_000).root.status, Status::Running);
}

#[test]
fn continued_agent_clears_old_failure() {
    let evs = [
        prompt(1),
        pre(2, Some("A"), "Read", "t", "x"),
        note(3, "failed"),
        pre(10, Some("A"), "Grep", "t2", "y"),
    ];
    let s = bare(&evs, 12);
    let a = sub(&s, "A");
    assert_eq!((a.status, a.ended), (Status::Running, None));
}

#[test]
fn compaction_restores_previous_status() {
    let mut evs = vec![prompt(1), ev(2, "PreCompact", json!({"label": "auto"}))];
    let s = bare(&evs, 5);
    assert_eq!(s.root.status, Status::Compacting);
    assert_eq!(s.root.doing, "Compacting its context");
    evs.push(ev(6, "PostCompact", json!({"label": "auto"})));
    evs.push(ev(7, "SessionStart", json!({"label": "compact"})));
    assert_eq!(bare(&evs, 8).root.status, Status::Running);
    // a manual /compact from idle goes back to idle
    let evs = [
        prompt(1),
        ev(2, "Stop", json!({})),
        ev(3, "PreCompact", json!({"label": "manual"})),
        ev(4, "PostCompact", json!({"label": "manual"})),
        ev(5, "SessionStart", json!({"label": "compact"})),
    ];
    assert_eq!(bare(&evs, 8).root.status, Status::Idle);
}

#[test]
fn idle_main_with_working_subagent() {
    let evs = [
        prompt(1),
        pre(2, Some("A"), "Read", "t", "x"),
        ev(3, "Stop", json!({})),
    ];
    let s = bare(&evs, 9);
    assert_eq!((s.root.status, s.running_subagents()), (Status::Idle, 1));
    assert_eq!(s.root.doing, "Waiting for 1 agent");
}

// ── D: subagents ─────────────────────────────────────────────────────────────────────────

#[test]
fn launch_shows_before_first_event() {
    let mut evs = vec![prompt(1), spawn(2, "T1", "Map the flow")];
    let s = bare(&evs, 5);
    let a = sub(&s, "T1");
    assert_eq!((a.status, a.doing.as_str()), (Status::Running, "Starting"));
    assert_eq!(a.description, "Map the flow");
    // its first event replaces the placeholder, it does not add a second row
    evs.push(pre(4, Some("A"), "Read", "t", "x"));
    let s = bare(&evs, 5);
    assert_eq!(s.subagents().count(), 1);
    assert_eq!(sub(&s, "A").tool_use_id.as_deref(), Some("T1"));
}

#[test]
fn meta_links_beat_order() {
    let evs = [
        prompt(1),
        spawn(2, "T1", "first"),
        spawn(3, "T2", "second"),
        pre(4, Some("B"), "Read", "x", "x"),
        pre(5, Some("A"), "Read", "y", "x"),
    ];
    let x = Ext {
        links: [("A".into(), "T1".into()), ("B".into(), "T2".into())].into(),
        ..Default::default()
    };
    let s = one(&evs, 9, &x);
    assert_eq!(sub(&s, "A").description, "first");
    assert_eq!(sub(&s, "B").description, "second");
    assert_eq!(sub(&s, "A").linked_by, "meta.json");
}

#[test]
fn foreground_agent_without_start_stop() {
    let mut evs = vec![
        prompt(1),
        spawn(2, "T1", "look"),
        pre(3, Some("A"), "WebFetch", "x", "docs.rs"),
    ];
    let s = bare(&evs, 5);
    let a = sub(&s, "A");
    assert_eq!(a.status, Status::Running);
    assert_eq!(a.doing, "Reading a web page: docs.rs");
    evs.push(post(4, Some("A"), "WebFetch", "x", "docs.rs"));
    let done = json!({"agent": "A", "status": "completed", "total_tokens": 7});
    evs.push(ev_in("s", 9, "PostToolUse", None, "Agent", "T1", done));
    let s = bare(&evs, 20);
    let a = sub(&s, "A");
    assert_eq!((a.status, a.ended), (Status::Done, Some(9)));
    assert_eq!(a.reported.tokens, Some(7));
}

#[test]
fn ghost_launch_is_dropped() {
    for end in [ev(3, "Stop", json!({})), prompt(4)] {
        let evs = [prompt(1), spawn(2, "T1", "never"), end];
        assert_eq!(bare(&evs, 5).subagents().count(), 0);
    }
}

#[test]
fn busy_sessions_do_not_swap() {
    let e = |sid: &str, ts: i64| ev_in(sid, ts, "PreToolUse", None, "Read", "t", json!({}));
    let order = |evs: &[Event]| -> Vec<String> {
        build(evs, 100, STALE, &Ext::default())
            .into_iter()
            .map(|s| s.id)
            .collect()
    };
    let mut evs = vec![e("one", 1), e("two", 2)];
    let first = order(&evs);
    for ts in 3..9 {
        evs.push(e(if ts % 2 == 0 { "one" } else { "two" }, ts));
        assert_eq!(order(&evs), first);
    }
}

// ── H: useful ────────────────────────────────────────────────────────────────────────────

#[test]
fn repeated_failure_alert() {
    let mut evs = vec![prompt(1)];
    for i in 0..3 {
        let id = format!("t{i}");
        evs.push(pre(10 + i, None, "Bash", &id, "make"));
        evs.push(Event {
            event: "PostToolUseFailure".into(),
            ..pre(10 + i, None, "Bash", &id, "make")
        });
        let n = bare(&evs, 50).root.alerts.len();
        assert_eq!(n, usize::from(i == 2), "after {} failures", i + 1);
    }
    assert_eq!(
        bare(&evs, 50).root.alerts,
        ["failed 3 times in a row: make"]
    );
    evs.push(pre(20, None, "Bash", "ok", "make"));
    evs.push(post(21, None, "Bash", "ok", "make"));
    assert!(bare(&evs, 50).root.alerts.is_empty(), "a success clears it");
}

#[test]
fn context_alert() {
    let with = |ctx: u64| {
        let t = Totals {
            context: ctx,
            ..Default::default()
        };
        let x = Ext {
            totals: [(MAIN.to_string(), t)].into(),
            window: 200_000,
            ..Default::default()
        };
        one(&[prompt(1)], 5, &x).root.alerts
    };
    assert!(with(150_000).is_empty());
    assert_eq!(with(180_000), ["context 90% full"]);
}

#[test]
fn long_call_alert() {
    let evs = [prompt(0), pre(0, None, "Bash", "t", "make")];
    let x = registry(true, Some(true), 0);
    assert!(one(&evs, 9 * 60_000, &x).root.alerts.is_empty());
    let s = one(&evs, 11 * 60_000, &x);
    assert_eq!(s.root.alerts, ["same step for 11m"]);
}

#[test]
fn message_from_an_agent_does_not_end_calls() {
    let x = json!({"prompt": "<agent-message from=\"a1\"> hello"});
    let evs = [
        prompt(1_000),
        pre(2_000, None, "Bash", "b", "cargo test"),
        ev(3_000, "UserPromptSubmit", x),
    ];
    assert!(bare(&evs, 4_000).root.doing.starts_with("Running tests"));
}

/// A subagent woken by a message ends with SubagentHandback; no SubagentStop follows.
#[test]
fn handback_ends_the_subagent() {
    let mut evs = vec![
        prompt(1_000),
        pre(2_000, Some("A"), "SubagentHandback", "h", ""),
        post(3_000, Some("A"), "SubagentHandback", "h", ""),
    ];
    let s = bare(&evs, 60_000);
    assert_eq!(sub(&s, "A").status, Status::Done);
    assert_eq!(sub(&s, "A").ended, Some(3_000));
    // woken again later: it works again
    evs.push(pre(70_000, Some("A"), "Read", "r", "a.rs"));
    assert_eq!(sub(&bare(&evs, 71_000), "A").status, Status::Running);
}
