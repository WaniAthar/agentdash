//! The Usage tab (docs/EDGE_CASES.md, K).
mod common;
use agentdash::claude::{limits, Limits};
use agentdash::tui::{Focus, Tab};
use common::*;
use ratatui::crossterm::event::KeyCode;
use serde_json::json;
use std::io::Write;

/// 1h 4m into the 5 hours with 15% used, five days into the week with 85% used.
fn plan() -> Limits {
    let at = |ms: i64| {
        chrono::DateTime::from_timestamp_millis(NOW + ms)
            .unwrap()
            .to_rfc3339()
    };
    let h = 3_600_000;
    limits(&json!({
        "rate_limits": {"limits": [
            {"kind": "session", "percent": 15, "resets_at": at(5 * h - 3_840_000)},
            {"kind": "weekly_all", "percent": 85, "resets_at": at(48 * h)}]},
        "behaviors": {"day": {
            "recommendations": [{"pct": 82, "title": "Start fresh when you switch tasks", "detail": "run /clear"}],
            "fix": {"messages": ["Fix what /usage flagged."]}}}
    }))
}

/// `tokens`: input, output, cached, `ago` minutes before now.
fn used(t: &T, path: &std::path::Path, id: &str, ago: i64, tokens: [u64; 3]) {
    let at = chrono::DateTime::from_timestamp_millis(NOW - ago * 60_000).unwrap();
    let v = json!({"type": "assistant", "timestamp": at.to_rfc3339(), "message": {"id": id, "model": "claude-x",
        "content": [], "usage": {"input_tokens": tokens[0], "output_tokens": tokens[1], "cache_read_input_tokens": tokens[2], "cache_creation_input_tokens": 0}}});
    let _ = t;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(f, "{v}").unwrap();
}

/// One session, three requests: small, big, and one that only reads its cache.
fn three() -> T {
    let mut t = T::new(150, 44);
    let p = t.transcript("s1");
    for (ago, what) in [(50, "small one"), (40, "big one"), (20, "cached one")] {
        t.now = NOW - ago * 60_000;
        t.hook("s1", "UserPromptSubmit", json!({"prompt": what}));
    }
    used(&t, &p, "a", 49, [1_000, 0, 0]);
    used(&t, &p, "b", 39, [1_000, 1_400, 0]);
    used(&t, &p, "c", 19, [0, 0, 10_000]);
    t.now = NOW;
    t.tick(0);
    t.press(KeyCode::Char('4'));
    t.tick(0);
    t
}

#[test]
fn how_much_is_left() {
    let mut t = three();
    t.app.limits = Some(plan());
    t.tick(0);
    let out = t.screen();
    has(
        &out,
        &[
            "This 5 hours",
            "85% left",
            "about 70% used by then",
            "in 3h",
            "This week",
            "15% left",
            "used up in",
            "Start fresh when you switch tasks",
        ],
    );
    // and in the header of every tab
    t.press(KeyCode::Char('1'));
    has(&t.screen(), &["5h 85% left"]);
}

#[test]
fn without_a_plan() {
    let mut t = three();
    has(&t.screen(), &["Tokens, last hour", "Where it went"]);
    t.app.limits = Some(Limits::default());
    let out = t.screen();
    has(&out, &["Plan limits are not known", "Tokens, last hour"]);
    assert!(!out.contains("% left"));
    let mut t = T::new(80, 24);
    t.app.tab = Tab::Usage;
    t.tick(0);
    has(&t.screen(), &["Nothing used"]);
}

#[test]
fn where_it_went() {
    let mut t = three();
    let out = t.screen();
    // 1000, 1000 + 5 * 1400, 10000 / 10
    has(&out, &["big one", "small one", "cached one"]);
    let line = |s: &str| out.lines().find(|l| l.contains(s)).unwrap().to_string();
    has(&line("big one"), &["80%"]);
    has(&line("small one"), &["10%"]);
    has(&line("cached one"), &["10%"]);
    let at = |s: &str| out.find(s).unwrap();
    assert!(at("big one") < at("small one"), "biggest first");
}

#[test]
fn click_goes_there() {
    let mut t = three();
    let (x, y) = t.find("big one");
    t.click(x, y);
    assert_eq!(t.app.tab, Tab::Map);
    let at = t.app.map.at.unwrap();
    assert!((at - (NOW - 40 * 60_000)).abs() < 5_000, "{at}");
    t.press(KeyCode::Char('4'));
    let (x, y) = t.find(" s1 ");
    t.click(x + 1, y);
    assert_eq!(t.app.tab, Tab::Map);
    assert_eq!(t.app.map.at, None);
    assert_eq!(t.app.focus, Focus::Chat);
}

#[test]
fn fix_is_only_a_draft() {
    let mut t = three();
    t.press(KeyCode::Char('f'));
    has(&t.screen(), &["nothing to fix"]);
    t.app.limits = Some(plan());
    t.press(KeyCode::Char('f'));
    assert_eq!(t.app.tab, Tab::Map);
    has(&t.screen(), &["Fix what /usage flagged."]);
    assert!(t.queued("s1").is_empty());
}
