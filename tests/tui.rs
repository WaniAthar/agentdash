//! docs/EDGE_CASES.md, groups A, D, E, F, G: the dashboard driven by real keys and clicks.
use agentdash::config::Config;
use agentdash::tui::{App, Focus, Tab};
use agentdash::{db, inbox};
use ratatui::crossterm::event::{KeyCode, MouseEventKind};
use serde_json::json;

mod common;
use common::*;

// ── A: no agents ─────────────────────────────────────────────────────────────────────────

#[test]
fn no_database() {
    let mut t = T::raw(120, 30);
    t.tick(0);
    has(
        &t.screen(),
        &["No agents yet", "agentdash install", "agentdash simulate"],
    );
}

#[test]
fn empty_database() {
    let mut t = T::new(120, 30);
    t.tick(0);
    has(&t.screen(), &["No agents yet"]);
    assert!(!t.app.sessions.iter().any(|_| true));
}

#[test]
fn only_ended_sessions() {
    let mut t = T::new(120, 30);
    t.busy("one");
    t.hook("one", "SessionEnd", json!({"reason": "exit"}));
    t.tick(0);
    has(&t.screen(), &["Nothing running", "1 finished", "s"]);
    t.press(KeyCode::Char('s'));
    has(&t.screen(), &["one", "Ended"]);
}

#[test]
fn open_idle_session_is_listed() {
    let mut t = T::new(140, 30);
    // a session that went quiet two days ago, one agentdash never saw, one whose process died
    let day = 86_400_000;
    t.now -= 2 * day;
    t.busy("quiet");
    t.hook("quiet", "Stop", json!({}));
    t.now += 2 * day;
    let home = t.dir.path().join("claude");
    let reg = home.join("sessions");
    std::fs::create_dir_all(&reg).unwrap();
    std::fs::create_dir_all(home.join("projects/-w-unseen")).unwrap();
    let me = std::process::id();
    for (n, pid, sid) in [
        (1, me, "quiet"),
        (2, me, "unseen"),
        (3, 999_999_999, "dead"),
    ] {
        let v = json!({"pid": pid, "sessionId": sid, "cwd": format!("/w/{sid}"), "status": "idle", "statusUpdatedAt": t.now - 5_000});
        std::fs::write(reg.join(format!("{n}.json")), v.to_string()).unwrap();
    }
    t.say(&home.join("projects/-w-unseen/unseen.jsonl"), "from before");
    t.app.registry = Some(reg.clone());
    t.tick(0);
    t.tick(500);
    let names: Vec<&str> = t.app.rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["quiet", "unseen"]);
    has(&t.screen(), &["Your turn"]);
    t.select("unseen");
    has(&t.screen(), &["from before"]);
    // it closes: gone from the list
    std::fs::remove_file(reg.join("2.json")).unwrap();
    t.select("quiet");
    t.tick(500);
    assert!(t.app.rows.iter().all(|r| r.name != "unseen"));
}

#[test]
fn filter_matches_nothing() {
    let mut t = T::sim(140, 40);
    t.press(KeyCode::Char('/'));
    t.type_in("zzz");
    has(&t.screen(), &["No match for", "zzz"]);
    t.press(KeyCode::Esc);
    has(&t.screen(), &["recipe-api"]);
    // the filter also finds what agents are doing
    t.press(KeyCode::Char('/'));
    t.type_in("running tests");
    t.press(KeyCode::Enter);
    let out = t.screen();
    has(&out, &["recipe-api"]);
    assert!(t.app.rows.iter().all(|r| r.key.starts_with("a3f1")));
}

#[test]
fn every_key_with_no_agents() {
    let keys: Vec<KeyCode> = (' '..='~')
        .filter(|c| *c != 'q')
        .map(KeyCode::Char)
        .chain([
            KeyCode::Enter,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Right,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::PageUp,
            KeyCode::PageDown,
            KeyCode::Backspace,
            KeyCode::Delete,
        ])
        .collect();
    for k in keys {
        let mut t = T::new(100, 24);
        t.tick(0);
        t.press(k);
        t.press(KeyCode::Enter);
        t.type_in("hi");
        t.app.paste("pasted\ntext".into());
        t.press(KeyCode::Enter);
        for (x, y) in [(0, 0), (5, 5), (99, 23), (500, 500)] {
            t.click(x, y);
            t.mouse(MouseEventKind::ScrollDown, x, y);
            t.mouse(MouseEventKind::ScrollUp, x, y);
        }
        t.screen();
    }
}

#[test]
fn database_replaced_while_open() {
    let mut t = T::new(120, 30);
    t.busy("before");
    t.tick(0);
    has(&t.screen(), &["before"]);
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(t.dir.path().join(format!("e.db{ext}")));
    }
    t.tick(500);
    has(&t.screen(), &["No agents yet"]);
    t.busy("after");
    t.tick(500);
    let out = t.screen();
    has(&out, &["after"]);
    assert!(!out.contains("before"));
}

// ── what the list says ───────────────────────────────────────────────────────────────────

#[test]
fn rows_say_what_each_agent_is_doing() {
    let mut t = T::new(140, 30);
    t.busy("app");
    t.hook(
        "app",
        "PreToolUse",
        tool(None, "WebSearch", "1", json!({"query": "rust tui"})),
    );
    t.hook(
        "app",
        "PreToolUse",
        tool(Some("A"), "Glob", "2", json!({"pattern": "*.rs"})),
    );
    t.busy("idle-one");
    t.hook("idle-one", "Stop", json!({}));
    t.tick(3_000);
    has(
        &t.screen(),
        &[
            "Searching the web: rust tui",
            "Finding files: *.rs",
            "Your turn",
            "3s",
        ],
    );
    t.hook(
        "app",
        "PostToolUse",
        tool(None, "WebSearch", "1", json!({"query": "rust tui"})),
    );
    t.tick(500);
    has(&t.screen(), &["Thinking"]);
}

#[test]
fn selection_follows_agent() {
    let mut t = T::new(140, 30);
    t.busy("app");
    let input = json!({"subagent_type": "Explore", "description": "Map it"});
    t.hook("app", "PreToolUse", tool(None, "Agent", "T1", input));
    t.tick(0);
    t.select("Map it");
    t.press(KeyCode::Enter);
    assert_eq!(t.app.open.as_deref(), Some("app/T1"));
    t.type_in("draft");
    t.hook(
        "app",
        "PreToolUse",
        tool(Some("A"), "Read", "r", json!({"file_path": "/x"})),
    );
    t.tick(500);
    assert_eq!(t.app.selected.as_deref(), Some("app/A"));
    assert_eq!(t.app.open.as_deref(), Some("app/A"));
    has(&t.screen(), &["draft"]);
}

#[test]
fn selected_session_stays_visible() {
    let mut t = T::new(140, 30);
    t.busy("one");
    t.busy("two");
    t.tick(0);
    t.select("two");
    t.press(KeyCode::Enter);
    t.hook("two", "SessionEnd", json!({"reason": "exit"}));
    t.tick(500);
    assert_eq!(t.app.open.as_deref(), Some("two"));
    has(&t.screen(), &["two", "Ended"]);
    t.press(KeyCode::Esc);
    t.select("one");
    t.tick(500);
    assert!(t.app.rows.iter().all(|r| r.name != "two"));
}

// ── E: chat ──────────────────────────────────────────────────────────────────────────────

#[test]
fn chat_shows_the_conversation() {
    let mut t = T::sim(160, 50);
    t.select("Draft migration plan");
    t.press(KeyCode::Enter);
    let out = t.screen();
    has(
        &out,
        &[
            "Draft a migration plan for moving",
            "Read migrations/0042_catalog.sql",
            "Editing docs/migration-plan.md",
        ],
    );
}

#[test]
fn chat_without_transcript() {
    let mut t = T::new(140, 30);
    t.busy("app");
    t.tick(0);
    t.press(KeyCode::Enter);
    has(&t.screen(), &["No messages yet"]);
    let p = t.transcript("app");
    t.say(&p, "hello from the agent");
    t.tick(500);
    has(&t.screen(), &["hello from the agent"]);
}

#[test]
fn scroll_position_holds() {
    let mut t = T::new(140, 30);
    t.busy("app");
    let p = t.transcript("app");
    for i in 0..60 {
        t.say(&p, &format!("line-{i:03}"));
    }
    t.tick(0);
    t.press(KeyCode::Enter);
    has(&t.screen(), &["line-059"]);
    t.press(KeyCode::PageUp);
    let before = t.screen();
    assert!(!before.contains("line-059"));
    let top = |s: &str| s[s.find("line-").unwrap()..][..8].to_string();
    for i in 60..70 {
        t.say(&p, &format!("line-{i:03}"));
    }
    t.tick(500);
    let after = t.screen();
    assert_eq!(top(&before), top(&after), "the view did not move");
    has(&after, &["new"]);
    t.press(KeyCode::End);
    has(&t.screen(), &["line-069"]);
    // and it follows again
    t.say(&p, "line-070");
    t.tick(500);
    has(&t.screen(), &["line-070"]);
    // way past the top is just the top
    for _ in 0..50 {
        t.press(KeyCode::PageUp);
    }
    has(&t.screen(), &["line-000"]);
}

// ── F: sending ───────────────────────────────────────────────────────────────────────────

#[test]
fn typed_message_is_queued_for_that_agent() {
    let mut t = T::new(140, 30);
    t.busy("app");
    t.hook(
        "app",
        "PreToolUse",
        tool(Some("A"), "Read", "r", json!({"file_path": "/x"})),
    );
    t.tick(0);
    t.press(KeyCode::Enter);
    t.type_in("to main q?");
    t.press(KeyCode::Enter);
    t.ctrl('n');
    assert_eq!(t.app.open.as_deref(), Some("app/A"));
    t.type_in("to sub");
    t.press(KeyCode::Enter);
    assert_eq!(
        t.queued("app"),
        [
            (None, "to main q?".to_string()),
            (Some("A".to_string()), "to sub".to_string())
        ]
    );
    t.tick(500);
    let out = t.screen();
    has(&out, &["to sub", "queued"]);
    assert!(
        !out.contains("to main q?"),
        "each chat has its own messages"
    );
    // delivery shows up
    let c = db::open_rw(&t.db()).unwrap();
    inbox::claim(&c, "app", Some("A"), t.now).unwrap().unwrap();
    t.tick(500);
    has(&t.screen(), &["to sub", "delivered"]);
}

#[test]
fn blank_message_is_not_sent() {
    let mut t = T::new(140, 30);
    t.busy("app");
    t.tick(0);
    t.press(KeyCode::Enter);
    t.press(KeyCode::Enter);
    t.type_in("   ");
    t.press(KeyCode::Enter);
    assert!(t.queued("app").is_empty());
}

#[test]
fn message_to_ended_session_is_refused_and_kept() {
    let mut t = T::new(140, 30);
    t.busy("app");
    t.tick(0);
    t.press(KeyCode::Enter);
    t.type_in("precious words");
    t.hook("app", "SessionEnd", json!({"reason": "exit"}));
    t.tick(500);
    t.press(KeyCode::Enter);
    assert!(t.queued("app").is_empty());
    has(&t.screen(), &["precious words", "claude --resume app"]);
}

#[test]
fn paste_does_not_send() {
    let mut t = T::new(140, 30);
    t.busy("app");
    t.tick(0);
    t.press(KeyCode::Enter);
    t.app.paste("first\r\nsecond\nthird".into());
    assert!(t.queued("app").is_empty());
    has(&t.screen(), &["first", "second", "third"]);
    t.press(KeyCode::Enter);
    assert_eq!(t.queued("app")[0].1, "first\nsecond\nthird");
}

#[test]
fn editing_is_unicode_safe() {
    let mut t = T::new(140, 30);
    t.busy("app");
    t.tick(0);
    t.press(KeyCode::Enter);
    t.type_in("héy漢👍");
    t.press(KeyCode::Left);
    t.press(KeyCode::Backspace);
    t.press(KeyCode::Home);
    t.press(KeyCode::Delete);
    t.type_in("H");
    t.press(KeyCode::Backspace);
    t.press(KeyCode::Backspace);
    t.press(KeyCode::End);
    t.type_in("!");
    t.screen();
    t.press(KeyCode::Enter);
    assert_eq!(t.queued("app")[0].1, "éy👍!");
}

#[test]
fn drafts_belong_to_their_agent() {
    let mut t = T::new(140, 30);
    t.busy("one");
    t.busy("two");
    t.tick(0);
    t.select("one");
    t.press(KeyCode::Enter);
    t.type_in("half a thought");
    t.ctrl('n');
    assert_eq!(t.app.open.as_deref(), Some("two"));
    assert!(!t.screen().contains("half a thought"));
    t.press(KeyCode::Enter);
    assert!(t.queued("two").is_empty() && t.queued("one").is_empty());
    t.ctrl('p');
    has(&t.screen(), &["half a thought"]);
}

#[test]
fn queued_message_can_be_withdrawn() {
    let mut t = T::new(140, 30);
    t.busy("app");
    t.tick(0);
    t.press(KeyCode::Enter);
    t.type_in("oops");
    t.press(KeyCode::Enter);
    assert_eq!(t.queued("app").len(), 1);
    t.ctrl('x');
    assert!(t.queued("app").is_empty());
    t.tick(500);
    has(&t.screen(), &["oops"]); // back in the draft
}

// ── G: screen ────────────────────────────────────────────────────────────────────────────

#[test]
fn every_size_every_view() {
    for (w, h) in [
        (1, 1),
        (2, 5),
        (10, 3),
        (20, 8),
        (40, 12),
        (80, 24),
        (99, 30),
        (100, 30),
        (180, 46),
        (300, 100),
    ] {
        let mut t = T::sim(w, h);
        t.app.show_all = true;
        t.tick(1);
        t.app.paste("a draft\nwith lines".into());
        for tab in [Tab::List, Tab::Stream, Tab::Usage] {
            for focus in [Focus::List, Focus::Chat] {
                for (detail, help) in [(false, false), (true, false), (false, true)] {
                    t.app.tab = tab;
                    t.app.focus = focus;
                    t.app.detail = detail;
                    t.app.help = help;
                    for i in 0..t.app.rows.len() {
                        t.app.select(i);
                        t.screen();
                    }
                }
            }
        }
    }
}

#[test]
fn narrow_shows_one_pane() {
    let mut t = T::sim(80, 30);
    let list = t.screen();
    has(&list, &["recipe-api", "photo-gallery"]);
    t.press(KeyCode::Enter);
    let chat = t.screen();
    has(&chat, &["Also update the README section"]);
    assert!(!chat.contains("Locate album"));
    t.press(KeyCode::Esc);
    has(&t.screen(), &["Locate album"]);
}

#[test]
fn click_opens_chat() {
    let mut t = T::sim(160, 50);
    let (x, y) = t.find_row("Draft migration plan");
    t.click(x, y);
    assert_eq!(t.app.focus, Focus::Chat);
    assert!(t.app.open.as_deref().unwrap().ends_with("a3c0ffee5e771e03"));
    has(&t.screen(), &["Draft a migration plan for moving"]);
    // the second line of a row belongs to the same row
    let (x, y) = t.find_row("photo-gallery");
    t.click(x, y + 1);
    assert!(t.app.open.as_deref().unwrap().starts_with("b7e2"));
    // tabs are clickable
    let (x, y) = t.find("Usage");
    t.click(x, y);
    assert_eq!(t.app.tab, Tab::Usage);
}

#[test]
fn wheel_scrolls_under_pointer() {
    let mut t = T::sim(160, 24);
    t.screen();
    let before = t.app.selected.clone();
    let (x, y) = t.find_row("photo-gallery");
    t.mouse(MouseEventKind::ScrollDown, x, y);
    assert_eq!(t.app.selected, before, "scrolling is not selecting");
    t.press(KeyCode::Enter);
    let bottom = t.screen();
    t.mouse(MouseEventKind::ScrollUp, 150, 10);
    t.mouse(MouseEventKind::ScrollUp, 150, 10);
    assert_ne!(bottom, t.screen(), "the chat moved");
}

#[test]
fn long_list_scrolls_and_clicks() {
    let mut t = T::new(140, 20);
    for i in 0..30 {
        t.busy(&format!("proj-{i:02}"));
    }
    t.tick(0);
    t.press(KeyCode::Char('G'));
    has(&t.screen(), &["proj-29"]);
    let (x, y) = t.find_row("proj-27");
    t.click(x, y);
    assert_eq!(t.app.open.as_deref(), Some("proj-27"));
    t.press(KeyCode::Esc);
    t.press(KeyCode::Char('g'));
    has(&t.screen(), &["proj-00"]);
}

#[test]
fn folding_hides_subagents() {
    let mut t = T::sim(160, 50);
    t.select("recipe-api");
    let n = t.app.rows.len();
    t.press(KeyCode::Left);
    assert_eq!(t.app.rows.len(), n - 4);
    has(&t.screen(), &["▸ 4 agents"]);
    t.press(KeyCode::Right);
    assert_eq!(t.app.rows.len(), n);
}

#[test]
fn attention_banner_and_bell() {
    let mut t = T::new(140, 30);
    t.busy("calm");
    t.busy("app");
    t.tick(0);
    assert!(!t.app.take_bell());
    let ask = json!({"tool_name": "Bash", "tool_input": {"command": "rm -r build"}});
    t.hook("app", "PermissionRequest", ask);
    t.tick(500);
    has(&t.screen(), &["1 needs you", "Running rm -r build"]);
    assert!(t.app.take_bell() && !t.app.take_bell());
    t.tick(500);
    assert!(!t.app.take_bell(), "one bell per wait");
    t.select("calm");
    t.press(KeyCode::Char('n'));
    assert_eq!(t.app.selected.as_deref(), Some("app"));
    // also when the filter hides who is waiting
    t.press(KeyCode::Char('/'));
    t.app.paste("calm".into());
    t.press(KeyCode::Enter);
    assert_eq!(t.app.selected.as_deref(), Some("calm"));
    t.press(KeyCode::Char('n'));
    assert_eq!(t.app.selected.as_deref(), Some("app"));
    // already waiting when the dashboard opens: shown, but no bell
    let mut late = App::new(t.db(), Config::default());
    late.refresh(t.now);
    assert!(!late.take_bell());
}

#[test]
fn quit_keys() {
    let mut t = T::sim(120, 40);
    t.press(KeyCode::Enter);
    assert!(
        !t.press(KeyCode::Char('q')),
        "q is a letter in the composer"
    );
    assert!(!t.press(KeyCode::Esc), "esc leaves the chat first");
    assert_eq!(t.app.focus, Focus::List);
    assert!(
        !t.press(KeyCode::Esc),
        "one esc too many does not lose drafts"
    );
    assert!(t.press(KeyCode::Char('q')));
    assert!(t.ctrl('c'));
}
