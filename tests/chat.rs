//! docs/EDGE_CASES.md, group E: transcript lines -> a readable conversation.
use agentdash::chat::{render, wrap, Chat, Item, MAX_READ};
use serde_json::{json, Value};
use std::io::Write;

fn line(mut v: Value) -> String {
    v["timestamp"] = json!("2026-12-30T10:00:00.000Z");
    format!("{v}\n")
}
fn user(c: Value) -> String {
    line(json!({"type": "user", "message": {"role": "user", "content": c}}))
}
fn asst(block: Value) -> String {
    line(json!({"type": "assistant", "message": {"role": "assistant", "content": [block]}}))
}
fn says(t: &str) -> String {
    asst(json!({"type": "text", "text": t}))
}
fn call(id: &str, name: &str, input: Value) -> String {
    asst(json!({"type": "tool_use", "id": id, "name": name, "input": input}))
}
fn result(id: &str, content: Value, err: bool) -> String {
    user(json!([{"type": "tool_result", "tool_use_id": id, "content": content, "is_error": err}]))
}
fn chat(lines: &[String]) -> Chat {
    let s = lines.concat();
    let mut c = Chat::default();
    assert_eq!(c.feed(s.as_bytes()), s.len());
    c
}
fn text(c: &Chat, expanded: bool) -> String {
    render(&c.entries, 80, expanded)
        .iter()
        .map(|l| l.to_string() + "\n")
        .collect()
}

#[test]
fn a_turn_reads_like_a_conversation() {
    let c = chat(&[
        user(json!("Fix the **bug**")),
        asst(json!({"type": "thinking", "thinking": ""})),
        says("Looking at `a.rs` first."),
        call("t1", "Read", json!({"file_path": "/w/a.rs"})),
        result("t1", json!("one\ntwo\nthree\nfour\nfive"), false),
        says("## Done\n- fixed it"),
    ]);
    assert_eq!(c.entries.len(), 5, "the result is folded into its call");
    let t = text(&c, false);
    let order = [
        "Fix the **bug**",
        "Thought",
        "Looking at a.rs first.",
        "Read /w/a.rs",
        "one",
        "Done",
        "• fixed it",
    ];
    let at: Vec<usize> = order
        .iter()
        .map(|s| t.find(s).unwrap_or_else(|| panic!("missing {s:?} in\n{t}")))
        .collect();
    assert!(at.is_sorted(), "{t}");
    assert!(!t.contains("##"));
    assert!(!t.contains("four") && t.contains("+2 lines"), "{t}");
    assert!(text(&c, true).contains("five"));
}

#[test]
fn tool_outcomes() {
    let c = chat(&[
        call("a", "Bash", json!({"command": "make"})),
        result("a", json!([{"type": "text", "text": "Exit code 2"}]), true),
        call("b", "Bash", json!({"command": "sleep 9"})),
    ]);
    let t = text(&c, false);
    assert!(
        t.contains("✖ Bash make") && t.contains("Exit code 2"),
        "{t}"
    );
    assert!(t.contains("Bash sleep 9") && t.contains("running"), "{t}");
    let c = chat(&[
        call(
            "e",
            "Edit",
            json!({"file_path": "/w/a", "old_string": "x\ny", "new_string": "z"}),
        ),
        result("e", json!("ok"), false),
    ]);
    let t = text(&c, true);
    for want in ["- x", "- y", "+ z"] {
        assert!(t.contains(want), "{t}");
    }
    // an image result is not a crash
    let c = chat(&[
        call("i", "Read", json!({})),
        result("i", json!([{"type": "image"}]), false),
    ]);
    assert!(text(&c, false).contains("[image]"));
}

#[test]
fn command_descriptions() {
    let c = chat(&[call(
        "a",
        "Bash",
        json!({"command": "for x in 1 2; do\n  echo $x\ndone", "description": "Count to two"}),
    )]);
    let t = text(&c, false);
    assert!(
        t.contains("Bash Count to two") && !t.contains("echo"),
        "{t}"
    );
    let t = text(&c, true);
    assert!(
        t.contains("$ for x in 1 2; do") && t.contains("echo $x"),
        "{t}"
    );
}

#[test]
fn partial_line_waits() {
    let l = says("hello");
    let mut c = Chat::default();
    assert_eq!(c.feed(&l.as_bytes()[..l.len() / 2]), 0);
    assert!(c.entries.is_empty());
    assert_eq!(c.feed(l.as_bytes()), l.len());
    assert_eq!(c.entries.len(), 1);
}

#[test]
fn garbage_is_skipped() {
    let c = chat(&[
        "not json\n[]\n\"x\"\n{\"type\":\"user\"}\n\u{0}\n".into(),
        "{\"type\":\"assistant\",\"message\":{\"content\":7}}\n".into(),
        result("nobody", json!("orphan"), false),
        says("ok"),
    ]);
    assert_eq!(c.entries.len(), 1);
}

#[test]
fn truncation_starts_over() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("t.jsonl");
    let mut c = Chat::default();
    assert!(!c.poll(&p), "missing file");
    std::fs::write(&p, says("a long enough first line").repeat(2)).unwrap();
    assert!(c.poll(&p) && !c.poll(&p));
    assert_eq!(c.entries.len(), 2);
    let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
    f.write_all(says("c").as_bytes()).unwrap();
    assert!(c.poll(&p));
    assert_eq!(c.entries.len(), 3);
    std::fs::write(&p, says("b")).unwrap();
    assert!(c.poll(&p));
    assert_eq!(c.entries.len(), 1);
}

#[test]
fn huge_file_reads_the_tail() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("t.jsonl");
    let l = says(&"x".repeat(100_000));
    let n = MAX_READ as usize / l.len() + 20;
    std::fs::write(&p, l.repeat(n) + &says("the end")).unwrap();
    let mut c = Chat::default();
    assert!(c.poll(&p));
    assert!(c.skipped && c.entries.len() < n);
    assert!(matches!(&c.entries.last().unwrap().item, Item::Text(t) if t == "the end"));
}

#[test]
fn everything_is_redacted() {
    let card = "4111 1111 1111 1111";
    let long = format!("{}{card}", "x ".repeat(1_990)); // sits across the clip edge
    let edit = json!({"file_path": "/a", "old_string": format!("c={card}"), "new_string": "password=hunter2hunter2"});
    let c = chat(&[
        user(json!(format!("card {card}"))),
        asst(json!({"type": "thinking", "thinking": format!("card {card}")})),
        says(&format!("card {card}")),
        call("a", "Bash", json!({"command": format!("pay {card}")})),
        result("a", json!(format!("paid {card}\n{long}")), false),
        call("b", "Edit", edit),
        result("b", json!("ok"), false),
        user(json!(long)),
    ]);
    for t in [text(&c, false), text(&c, true), format!("{:?}", c.entries)] {
        assert!(!t.contains("4111") && !t.contains("hunter2"), "{t}");
    }
}

#[test]
fn noise_is_hidden() {
    let meta = |c: Value| line(json!({"type": "user", "isMeta": true, "message": {"content": c}}));
    let c = chat(&[
        meta(json!("<system-reminder>plumbing</system-reminder>")),
        meta(json!([{"type": "text", "text": "skill body"}])),
        user(json!("<local-command-caveat>x</local-command-caveat>")),
        line(json!({"type": "attachment", "attachment": {"type": "hook_success", "content": "n"}})),
        line(json!({"type": "system", "subtype": "turn_duration"})),
        line(
            json!({"type": "api-request-blob", "message": {"content": [{"type": "text", "text": "dup"}]}}),
        ),
    ]);
    assert!(c.entries.is_empty(), "{:?}", c.entries);
    let c = chat(&[
        user(json!("<command-message>deploy</command-message>\n<command-name>/deploy</command-name>\n<command-args>now</command-args>")),
        user(json!("real words<system-reminder>hidden</system-reminder>")),
        user(json!("<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n<summary>Agent \"x\" finished</summary>\n<result>long</result></task-notification>")),
        user(json!([{"type": "text", "text": "[Request interrupted by user]"}])),
        line(json!({"type": "system", "subtype": "compact_boundary"})),
    ]);
    let t = text(&c, false);
    for want in [
        "/deploy now",
        "real words",
        "Agent \"x\" finished",
        "Interrupted",
        "compacted",
    ] {
        assert!(t.contains(want), "missing {want}\n{t}");
    }
    assert!(!t.contains("hidden") && !t.contains("task-id"), "{t}");
}

/// Shapes captured from Claude Code 2.1.358.
#[test]
fn agent_plumbing_reads_like_words() {
    let peer = json!({"type": "user", "isMeta": true,
        "origin": {"kind": "peer", "handback": true, "handbackReportText": "The build is green"},
        "message": {"content": "Another Claude session sent a message:\n<agent-message from=\"ad71\">\n[Subagent hand-back] The text below is"}});
    let other = json!({"type": "user", "isMeta": true,
        "origin": {"kind": "peer", "body": "schema is ready"},
        "message": {"content": "Another Claude session sent a message:\n<agent-message from=\"x\">schema is ready</agent-message>"}});
    let launched = json!([{"type": "text", "text": "Async agent launched successfully. (This tool result is internal metadata"}]);
    let c = chat(&[
        call("a", "Agent", json!({"description": "Check the build", "prompt": "p"})),
        result("a", launched, false),
        line(peer),
        line(other),
        user(json!("<task-notification>\n<summary>Stop hook feedback</summary>\n</task-notification>\n<system-reminder>Stop hook blocking error: hi</system-reminder>")),
    ]);
    let t = text(&c, true);
    for want in [
        "Agent Check the build",
        "Working in the background",
        "Report from an agent: The build is green",
        "Message from another agent: schema is ready",
    ] {
        assert!(t.contains(want), "missing {want}\n{t}");
    }
    for noise in ["internal metadata", "agent-message", "hook"] {
        assert!(!t.contains(noise), "{noise}\n{t}");
    }
    // a subagent's file starts with its parent's prompt, and ends with its answer twice
    let c = chat(&[
        line(
            json!({"type": "attachment", "attachment": {"type": "queued_command", "isMeta": true, "prompt": "parent prompt"}}),
        ),
        user(json!("Reply with KIWI")),
        line(
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "KIWI"}]}}),
        ),
        call("h", "SubagentHandback", json!({"message": "KIWI"})),
    ]);
    let t = text(&c, false);
    assert!(!t.contains("parent prompt"), "{t}");
    assert_eq!(t.matches("● KIWI").count(), 1, "{t}");
}

#[test]
fn escape_codes_are_stripped() {
    let nasty = "\u{1b}[31mred\u{1b}[0m\u{1b}]0;title\u{7}\r\n\ttab\u{8}";
    let c = chat(&[
        call("a", "Bash", json!({"command": "x"})),
        result("a", json!(nasty), false),
    ]);
    let t = text(&c, true);
    assert!(t.contains("red") && t.contains("tab"));
    assert!(!t.contains("[31m") && !t.contains("title"), "{t}");
    assert!(t.chars().all(|c| c == '\n' || !c.is_control()), "{t:?}");
}

#[test]
fn wrap_handles_wide_and_long() {
    let s = format!("héllo 漢字漢字漢字 👩‍👩‍👧‍👦 {} end", "a".repeat(50));
    for w in 0..60 {
        for l in wrap(s.clone().into(), w) {
            assert!(l.width() <= w.max(2), "width {w}: {l}");
        }
    }
    let joined: String = wrap(s.clone().into(), 10)
        .iter()
        .map(|l| l.to_string())
        .collect();
    assert_eq!(joined.replace(' ', ""), s.replace(' ', ""), "nothing lost");
    assert_eq!(wrap("".into(), 10).len(), 1);
    let c = chat(&[user(json!(s)), says("```\ncode\n```\n| a | b |")]);
    for w in 0..40 {
        render(&c.entries, w, true);
    }
}

#[test]
fn queued_prompts_show() {
    let q = |p: Value| {
        line(
            json!({"type": "attachment", "attachment": {"type": "queued_command", "prompt": p, "commandMode": "prompt"}}),
        )
    };
    let c = chat(&[
        q(json!("also do this")),
        q(json!([{"type": "text", "text": "blocks too"}])),
    ]);
    assert!(matches!(&c.entries[0].item, Item::User(t) if t == "also do this"));
    assert!(matches!(&c.entries[1].item, Item::User(t) if t == "blocks too"));
}
