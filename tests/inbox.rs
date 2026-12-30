//! docs/EDGE_CASES.md, group F: the message queue itself.
use agentdash::db::{self, Event};
use agentdash::inbox::{self, Reach, MAX_CHARS};
use agentdash::state::{build, Ext, Status};
use serde_json::{json, Value};

fn open() -> (tempfile::TempDir, std::path::PathBuf, rusqlite::Connection) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("e.db");
    let c = db::open_rw(&p).unwrap();
    (d, p, c)
}

#[test]
fn claim_is_exactly_once() {
    let (_d, p, c) = open();
    for i in 0..5 {
        inbox::send(&c, "s", None, &format!("msg-{i}"), i).unwrap();
    }
    let hits: Vec<String> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..8)
            .map(|_| s.spawn(|| inbox::claim(&db::open_rw(&p).unwrap(), "s", None, 9).unwrap()))
            .collect();
        hs.into_iter().filter_map(|h| h.join().unwrap()).collect()
    });
    let all = hits.concat();
    for i in 0..5 {
        assert_eq!(all.matches(&format!("msg-{i}")).count(), 1, "{all}");
    }
    assert!(all.find("msg-0") < all.find("msg-4"), "in order");
    let msgs = inbox::list(&c, "s").unwrap();
    assert!(msgs.iter().all(|m| m.delivered == Some(9)));
}

#[test]
fn long_messages() {
    let (_d, _p, c) = open();
    assert!(inbox::send(&c, "s", None, &"é".repeat(MAX_CHARS), 1).is_ok());
    assert!(inbox::send(&c, "s", None, &"é".repeat(MAX_CHARS + 1), 1).is_err());
    assert!(inbox::send(&c, "s", None, " \n\t ", 1).is_err());
    assert_eq!(inbox::list(&c, "s").unwrap().len(), 1);
}

#[test]
fn batch_fits_hook_limit() {
    let (_d, _p, c) = open();
    for i in 0..5 {
        let t = format!("{i}{}", "y".repeat(MAX_CHARS - 1));
        inbox::send(&c, "s", None, &t, i).unwrap();
    }
    let mut n = 0;
    while let Some(t) = inbox::claim(&c, "s", None, 9).unwrap() {
        assert!(t.chars().count() <= 10_000, "{}", t.chars().count());
        n += 1;
    }
    assert!(n > 1, "the rest waits for the next step");
    let msgs = inbox::list(&c, "s").unwrap();
    assert!(msgs.iter().all(|m| m.delivered.is_some()));
}

#[test]
fn stored_text_is_redacted() {
    let (_d, _p, c) = open();
    inbox::send(&c, "s", None, "use card 4111 1111 1111 1111\nline two", 1).unwrap();
    let raw: String = c
        .query_row("SELECT text FROM messages", [], |r| r.get(0))
        .unwrap();
    assert!(!raw.contains("4111") && raw.contains("\nline two"), "{raw}");
}

#[test]
fn withdraw_only_before_delivery() {
    let (_d, _p, c) = open();
    let a = inbox::send(&c, "s", None, "a", 1).unwrap();
    assert!(inbox::withdraw(&c, a).unwrap());
    assert!(inbox::claim(&c, "s", None, 2).unwrap().is_none());
    let b = inbox::send(&c, "s", None, "b", 1).unwrap();
    inbox::claim(&c, "s", None, 2).unwrap().unwrap();
    assert!(!inbox::withdraw(&c, b).unwrap(), "already delivered");
}

fn ev(ts: i64, event: &str, agent: Option<&str>) -> Event {
    Event {
        ts,
        session_id: "s".into(),
        event: event.into(),
        agent_id: agent.map(Into::into),
        agent_type: agent.map(|_| "Explore".into()),
        extra: json!({}),
        ..Default::default()
    }
}

fn launch(ts: i64, event: &str, extra: Value) -> Event {
    Event {
        tool: Some("Agent".into()),
        tool_use_id: Some("T".into()),
        extra,
        ..ev(ts, event, None)
    }
}

fn reach(evs: &[Event], id: Option<&str>, waiter: bool, now: i64) -> Reach {
    let s = build(evs, now, 1_000, &Ext::default()).remove(0);
    let a = match id {
        Some(id) => s.subagents().find(|a| a.id == id).unwrap().clone(),
        None => s.root.clone(),
    };
    inbox::reach(&s, &a, waiter)
}

#[test]
fn reach_is_honest() {
    let mut evs = vec![
        ev(1, "UserPromptSubmit", None),
        ev(2, "SubagentStart", Some("A")),
        launch(2, "PreToolUse", json!({"subagent_type": "Plan"})),
        launch(3, "PostToolUseFailure", json!({})),
    ];
    assert_eq!(reach(&evs, None, false, 5), Reach::NextStep);
    assert_eq!(reach(&evs, Some("A"), false, 5), Reach::NextStep);
    // launch failed: nobody to talk to
    assert!(matches!(reach(&evs, Some("T"), false, 5), Reach::No(_)));
    evs.push(ev(4, "SubagentStop", Some("A")));
    assert_eq!(reach(&evs, Some("A"), false, 5), Reach::ViaMain);
    evs.push(ev(5, "Stop", None));
    assert_eq!(reach(&evs, None, true, 6), Reach::Wakes);
    assert_eq!(reach(&evs, None, false, 6), Reach::NextPrompt);
    assert!(matches!(reach(&evs, None, true, 99_999), Reach::No(_)));
    evs.push(ev(7, "SessionEnd", None));
    let s = build(&evs, 8, 1_000, &Ext::default()).remove(0);
    assert_eq!(s.root.status, Status::Ended);
    let Reach::No(why) = reach(&evs, None, true, 8) else {
        panic!("an ended session cannot be messaged")
    };
    assert!(why.contains("claude --resume s"), "{why}");
    assert!(matches!(reach(&evs, Some("A"), true, 8), Reach::No(_)));
}

/// Without this, models take the text for something a tool printed, and may ignore it.
#[test]
fn delivered_text_says_whose_it_is() {
    let (_d, _p, c) = open();
    inbox::send(&c, "S", None, "ship it", 1).unwrap();
    let t = inbox::claim(&c, "S", None, 2).unwrap().unwrap();
    assert!(
        t.contains("from the user") && t.contains("not part of any tool output"),
        "{t}"
    );
    assert!(t.ends_with("ship it"), "{t}");
    let id = inbox::send(&c, "S", Some("ab12"), "one more thing", 3).unwrap();
    inbox::send_via_main(&c, id).unwrap();
    let t = inbox::claim(&c, "S", None, 4).unwrap().unwrap();
    assert!(
        t.contains("SendMessage (to: \"ab12\")") && t.contains("Only if"),
        "{t}"
    );
}
