//! Real Claude Code 2.1.335 payloads (tests/fixtures) through the real hook code path.
use agentdash::state::{self, Kind, Status};
use agentdash::{db, hook};
use serde_json::Value;
use std::collections::HashMap;

fn fixture() -> Vec<(i64, Value)> {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/hook_events_probe.jsonl"
    ))
    .unwrap();
    text.lines()
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap();
            (v["ts"].as_i64().unwrap() * 1000, v["p"].clone())
        })
        .collect()
}

#[test]
fn probe_session_normalizes_links_and_never_stores_bulk() {
    std::env::set_var("AGENTDASH_CONFIG", "/nonexistent/agentdash.toml");
    let dir = tempfile::tempdir().unwrap();
    let c = db::open_rw(&dir.path().join("e.db")).unwrap();
    let fx = fixture();
    for (ts, v) in &fx {
        assert_eq!(hook::handle(&c, v, *ts), 0);
    }
    let evs = db::load_session(&c, "dff9f4da-d927-47ae-aacd-6dfa0d206bf8").unwrap();
    assert_eq!(evs.len(), fx.len());

    for e in &evs {
        assert!(
            e.label.as_deref().map_or(0, |l| l.chars().count()) <= 120,
            "{e:?}"
        );
        let extra = e.extra.to_string();
        assert!(extra.len() < 1200, "extra too large: {extra}");
        assert!(!extra.contains("compact_summary") && !extra.contains("last_assistant_message"));
        if let Some(p) = e.extra["prompt"].as_str() {
            assert!(p.chars().count() <= 300);
        }
    }
    let launches: Vec<_> = evs
        .iter()
        .filter(|e| e.event == "PostToolUse" && e.tool.as_deref() == Some("Agent"))
        .collect();
    assert_eq!(launches.len(), 4);
    assert!(launches
        .iter()
        .all(|e| e.extra["status"] == "async_launched" && e.extra["agent"].is_string()));
    let notes: Vec<&Value> = evs
        .iter()
        .filter_map(|e| e.extra["notifications"].as_array())
        .flatten()
        .collect();
    assert_eq!(notes.len(), 4);
    let bash = evs
        .iter()
        .find(|e| {
            e.event == "PreToolUse" && e.tool.as_deref() == Some("Bash") && e.agent_id.is_some()
        })
        .unwrap();
    assert!(bash.label.as_deref().unwrap().starts_with("wc -l"));

    let end = fx.last().unwrap().0;
    let s = &state::build(&evs, end, 15 * 60_000, &HashMap::new())[0];
    assert_eq!(s.root.status, Status::Idle); // after /compact
    let subs: Vec<_> = s.subagents().filter(|a| a.kind == Kind::Sub).collect();
    assert_eq!(subs.len(), 4);
    assert!(subs
        .iter()
        .all(|a| a.linked_by == "tool_response.agentId" && a.status == Status::Done));
    let a591 = subs.iter().find(|a| a.id == "a591ad2705d5e938e").unwrap();
    assert_eq!(a591.description, "Count lines in a.txt");
    assert_eq!(a591.reported.tokens, Some(28415));
    assert!(a591
        .transcript
        .as_deref()
        .unwrap()
        .ends_with("subagents/agent-a591ad2705d5e938e.jsonl"));
    let gp = subs
        .iter()
        .find(|a| a.agent_type == "general-purpose")
        .unwrap();
    assert_eq!(gp.tools, 2); // Bash + Read, attributed by agent_id
    assert_eq!(
        s.subagents().filter(|a| a.kind == Kind::Internal).count(),
        2
    );
    assert_eq!(s.root.tools, 6); // master's own: Bash, 4x Agent, Bash
}
