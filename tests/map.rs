//! docs/EDGE_CASES.md, group I: the map, driven by a real pointer, clicks and keys.
use agentdash::tui::map::places;
use agentdash::tui::{App, Focus, Tab};
use ratatui::crossterm::event::{KeyCode, MouseButton, MouseEventKind};
use serde_json::json;

mod common;
use common::*;

const RECIPES: &str = "recipe-api";

fn sim(w: u16, h: u16) -> T {
    let mut t = T::sim(w, h);
    t.app.tab = Tab::Map;
    t.screen();
    t
}
fn hover(t: &mut T, x: u16, y: u16) -> String {
    t.mouse(MouseEventKind::Moved, x, y);
    t.screen()
}
/// Where a word is on the map itself, below the header, the banner and the list's title.
fn at(t: &mut T, s: &str) -> (u16, u16) {
    below(t, 4, s)
}
fn below(t: &mut T, from: usize, s: &str) -> (u16, u16) {
    let out = t.screen();
    // a list may be open on the right
    let wide = if t.app.map.panel.is_some() { 95 } else { 999 };
    let mut rows = out.lines().enumerate().skip(from);
    rows.find_map(|(y, l)| {
        let l: String = l.trim_start_matches('"').chars().take(wide).collect();
        let x = l[..l.find(s)?].chars().count();
        Some((x as u16, y as u16))
    })
    .unwrap_or_else(|| panic!("{s:?} not on the map:\n{out}"))
}
/// Row and first column of an agent's line on the timeline.
fn lane(t: &mut T, name: &str) -> (u16, u16) {
    let out = t.screen();
    let rows: Vec<&str> = out.lines().collect();
    let y = rows.iter().rposition(|l| l.contains(name)).unwrap();
    let l = rows[y].trim_start_matches('"');
    let x = l.find(['·', '─', '▇']).unwrap();
    (l[..x].chars().count() as u16, y as u16)
}

#[test]
fn it_is_the_first_thing_you_see() {
    let t = T::new(120, 40);
    let mut a = App::new(t.db(), Default::default());
    assert_eq!(a.tab, Tab::Map);
    a.refresh(NOW);
    let mut t = sim(160, 50);
    let out = t.screen();
    has(
        &out,
        &[RECIPES, "Files", "Tests", "Draft migration plan", "live"],
    );
}

#[test]
fn places_are_stable() {
    // three at once; the place of the first is only given away once it has left the map
    let v = [
        (0, Some(100_000)),
        (1, None),
        (2, None),
        (50_000, None),
        (200_000, None),
    ];
    assert_eq!(places(&v[..3], 5), [Some(0), Some(1), Some(2)]);
    assert_eq!(
        places(&v[..4], 60_000),
        [Some(0), Some(1), Some(2), Some(3)]
    );
    assert_eq!(
        places(&v, 200_000),
        [None, Some(1), Some(2), Some(3), Some(0)]
    );
    // not started yet at that moment
    assert_eq!(places(&v[..3], 1), [Some(0), Some(1), None]);
    let many = vec![(0, None); 70];
    assert_eq!(places(&many, 5).iter().flatten().count(), 56);
}

/// `n` agents at work, named job00, job01 and so on.
fn crowd(n: usize, w: u16, h: u16) -> T {
    let mut t = T::new(w, h);
    t.app.tab = Tab::Map;
    t.busy("s");
    for i in 0..n {
        let input = json!({"pattern": "x"});
        let mut v = tool(Some(&format!("a{i}")), "Grep", &format!("c{i}"), input);
        v["agent_type"] = json!(format!("job{i:02}"));
        t.hook("s", "PreToolUse", v);
    }
    t.tick(1_000);
    t
}

#[test]
fn a_crowd_fits() {
    // all of them on the map, and on the timeline once it is made bigger
    let mut t = crowd(20, 215, 62);
    let out = t.screen();
    let map: String = out
        .lines()
        .take_while(|l| !l.contains("last 3 min"))
        .collect();
    t.press(KeyCode::Char('T'));
    let big = t.screen();
    for i in 0..20 {
        let name = format!("job{i:02}");
        assert!(map.contains(&name), "{name}:\n{out}");
        assert!(big.contains(&format!("└ {name}")), "{name}:\n{big}");
    }
    has(&out, &["20 agents: 20 working"]);
    // too many for names: still there, and each says who it is
    let mut t = crowd(50, 215, 62);
    t.screen();
    let mut seen = std::collections::HashSet::new();
    let click = MouseEventKind::Down(MouseButton::Left);
    for y in 3..53 {
        for x in 0..215 {
            t.mouse(click, x, y);
            seen.extend(t.app.open.clone().filter(|k| k.contains('/')));
        }
    }
    assert_eq!(seen.len(), 50, "{seen:?}");
    has(&crowd(60, 215, 62).screen(), &["+4 more agents"]);
}

/// The timeline has one height: agents coming and going never move the map.
#[test]
fn the_map_stays_put() {
    for (w, h) in [(215, 62), (150, 40), (100, 30)] {
        let scale = |n: usize, big: bool| {
            let mut t = crowd(n, w, h);
            if big {
                t.press(KeyCode::Char('T'));
            }
            let out = t.screen();
            out.lines().position(|l| l.contains("last 3 min")).unwrap()
        };
        let y = scale(0, false);
        assert!(y >= h as usize * 3 / 4, "the map has most of {w}x{h}: {y}");
        for n in [1, 5, 20] {
            assert_eq!(scale(n, false), y, "{n} agents at {w}x{h}");
            assert_eq!(scale(n, true), scale(0, true), "{n} agents at {w}x{h}, big");
        }
    }
}

/// What is done makes room for what comes next, and can still be looked up.
#[test]
fn finished_agents_leave() {
    let mut t = crowd(10, 215, 62);
    for i in 0..8 {
        t.hook("s", "SubagentStop", json!({"agent_id": format!("a{i}")}));
    }
    t.tick(1_000);
    has(&t.screen(), &["job00", "job05"]); // long enough to notice
    t.tick(7_000);
    let out = t.screen();
    for gone in ["job00", "job05", "job07"] {
        assert!(!out.contains(gone), "{gone}:\n{out}");
    }
    has(&out, &["job08", "job09", "└ job08", "└ job09"]);
    has(&out, &["10 agents: 2 working, 8 finished  T for all"]);
    // up and down only stop at what is there
    t.app.select(0);
    t.press(KeyCode::Down);
    assert_eq!(t.app.selected.as_deref(), Some("s/a8"));
    t.press(KeyCode::Down);
    assert_eq!(t.app.selected.as_deref(), Some("s/a9"));
    t.press(KeyCode::Down);
    assert_eq!(t.app.selected.as_deref(), Some("s/a9"));
    t.press(KeyCode::Up);
    t.press(KeyCode::Up);
    assert_eq!(t.app.selected.as_deref(), Some("s"));
    // the bigger timeline has them all, and so has the past
    t.press(KeyCode::Char('T'));
    has(&t.screen(), &["└ job00", "└ job07", "└ job09"]);
    t.press(KeyCode::Char('T'));
    t.tick(4_000);
    t.press(KeyCode::Left); // ten seconds
    has(&t.screen(), &["job00", "job07"]);
}

/// With little room, those at work are the ones to see.
#[test]
fn timeline_shows_who_works() {
    let mut t = crowd(20, 215, 62);
    for i in 2..20 {
        t.hook("s", "SubagentStop", json!({"agent_id": format!("a{i}")}));
    }
    t.tick(1_000);
    has(
        &t.screen(),
        &["└ job00", "└ job01", "2 working, 18 finished"],
    );
}

#[test]
fn long_timeline_scrolls() {
    let mut t = crowd(20, 150, 40);
    let out = t.screen();
    let names = |out: &str| -> Vec<String> {
        let l = out
            .lines()
            .filter_map(|l| Some(l.split_once("└ ")?.1[..5].to_string()));
        l.collect()
    };
    let end = names(&out);
    assert!(end.len() < 20 && end.last().unwrap() == "job19", "{out}");
    has(&out, &["of 20"]);
    let (x, y) = (3, lane(&mut t, "└ job19").1);
    for _ in 0..20 {
        t.mouse(MouseEventKind::ScrollUp, x, y);
    }
    let out = t.screen();
    assert_eq!(names(&out)[0], "job00", "{out}");
    has(&out, &["last 3 minutes"]);
    // choosing one that is out of sight brings it into sight
    t.app.map.panel = None;
    let i = t.app.rows.iter().position(|r| r.name == "job19").unwrap();
    t.app.select(i);
    assert_eq!(names(&t.screen()).last().unwrap(), "job19");
    // over the blocks the wheel still zooms
    t.mouse(MouseEventKind::ScrollUp, 100, y);
    has(&t.screen(), &["10 minutes"]);
}

#[test]
fn hover_explains() {
    let mut t = sim(170, 50);
    let (x, y) = at(&mut t, "Draft migration plan");
    let out = hover(&mut t, x + 2, y);
    has(&out, &["click to talk to it"]);
    let (x, y) = at(&mut t, "Tests ");
    let out = hover(&mut t, x + 1, y);
    has(&out, &["Run full test suite", "click for every call"]);
    let (x, y) = below(&mut t, 2, "photo-gallery");
    has(&hover(&mut t, x + 1, y), &["/work/photo-gallery"]);
    // a block on the timeline, and the thinking next to it
    let (x, y) = lane(&mut t, "Run full test suite");
    let end = 168;
    has(
        &hover(&mut t, end, y),
        &["cargo test", "click to go back to it"],
    );
    let out = hover(&mut t, x, y);
    assert!(
        !out.contains("click to go back"),
        "nothing was happening there"
    );
    // nowhere in particular
    let out = hover(&mut t, 0, 5);
    assert!(!out.contains("click to talk") && !out.contains("click for every"));
}

#[test]
fn click_agent_and_talk() {
    let mut t = sim(170, 50);
    let (x, y) = at(&mut t, "Draft migration plan");
    t.click(x + 2, y);
    assert_eq!(t.app.focus, Focus::Chat);
    has(&t.screen(), &["Draft a migration plan for moving", "Tests"]);
    t.type_in("also cover rollback");
    t.press(KeyCode::Enter);
    let sent = t.queued("a1c0ffee-0001-4000-8000-000000000001");
    let all: Vec<_> = t.app.sessions.iter().map(|s| s.id.clone()).collect();
    let sent = if sent.is_empty() {
        all.iter().flat_map(|s| t.queued(s)).collect()
    } else {
        sent
    };
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1, "also cover rollback");
    assert!(sent[0].0.as_deref().unwrap().ends_with("5e771e03"));
    t.press(KeyCode::Esc);
    assert_eq!((t.app.focus, t.app.tab), (Focus::List, Tab::Map));
    assert!(!t.screen().contains("Draft a migration plan for moving"));
    // a click on empty space closes it too
    t.click(x + 2, y);
    t.screen();
    t.click(1, 6);
    assert_eq!(t.app.focus, Focus::List);
}

/// Opening something makes the map narrower. What ends up under the pointer was not pointed at.
#[test]
fn no_card_after_a_click() {
    for x in (6..164).step_by(16) {
        for y in [12, 20, 28] {
            let mut t = sim(170, 50);
            t.screen();
            for k in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                t.mouse(k, x, y);
                let out = t.screen();
                assert!(!out.contains("click to talk to it"), "{x},{y}:\n{out}");
                assert!(!out.contains("click for every call"), "{x},{y}:\n{out}");
            }
        }
    }
    // it is back as soon as you point at something
    let mut t = sim(170, 50);
    let (x, y) = at(&mut t, "Tests ");
    t.click(1, 6);
    has(&hover(&mut t, x + 1, y), &["click for every call"]);
}

/// Dragging along the timeline is about the time, not about the row under the pointer.
#[test]
fn dragging_dims_nothing() {
    let mut t = sim(170, 50);
    let ink = |t: &mut T| {
        t.screen();
        let b = t.term.backend().buffer();
        let cells = (4..30).flat_map(|y| (0..170).map(move |x| (x, y)));
        cells.map(|c| b[c].fg).collect::<Vec<_>>()
    };
    let (_, y) = lane(&mut t, "Run full test suite");
    t.mouse(MouseEventKind::Down(MouseButton::Left), 150, y);
    t.mouse(MouseEventKind::Drag(MouseButton::Left), 160, y);
    let dragging = ink(&mut t);
    t.mouse(MouseEventKind::Up(MouseButton::Left), 160, y);
    t.mouse(MouseEventKind::Moved, 1, 6);
    assert!(dragging == ink(&mut t), "the map is dimmed while dragging");
}

#[test]
fn click_tool_then_call() {
    let mut t = sim(170, 50);
    let (x, y) = at(&mut t, "Files ");
    t.click(x + 1, y);
    has(&t.screen(), &["migration-plan.md", "change", "by "]);
    t.press(KeyCode::Esc);
    assert_eq!(t.app.map.panel, None);
    let (x, y) = at(&mut t, "Search ");
    t.click(x + 1, y);
    let out = t.screen();
    has(&out, &["Search  3 calls", "Searching code"]);
    assert_eq!(t.app.map.at, None);
    let (x, y) = t.find("▌✓ ");
    t.click(x + 4, y);
    assert!(t.app.map.at.is_some_and(|a| a < t.now), "went to that call");
    has(&t.screen(), &["back to live", "play"]);
    // the same tool again closes its list
    let (x, y) = at(&mut t, "Search");
    t.click(x + 1, y);
    assert_eq!(t.app.map.panel, None);
}

#[test]
fn click_you() {
    let mut t = T::new(170, 50);
    t.app.tab = Tab::Map;
    t.hook("s", "UserPromptSubmit", json!({"prompt": "fix the login"}));
    t.now += 20_000;
    t.hook(
        "s",
        "PreToolUse",
        tool(None, "Edit", "e", json!({"file_path": "/w/s/a.rs"})),
    );
    t.now += 30_000;
    t.hook(
        "s",
        "PostToolUse",
        tool(None, "Edit", "e", json!({"file_path": "/w/s/a.rs"})),
    );
    t.hook("s", "Stop", json!({}));
    t.tick(5_000);
    let out = t.screen();
    has(&out, &["Your turn", "1 file changed · 1 step in 50s"]);
    let (x, y) = t.find("Your turn");
    t.click(x + 2, y);
    has(
        &t.screen(),
        &[
            "What you asked",
            "fix the login",
            "thinking 40%",
            "tools 60%",
        ],
    );
}

#[test]
fn timeline_goes_back() {
    let mut t = sim(170, 50);
    has(&t.screen(), &["Run full test suite"]);
    let (x, y) = lane(&mut t, RECIPES);
    let first = t
        .app
        .events
        .iter()
        .filter(|e| e.cwd.as_deref() == Some("/work/recipe-api"));
    let first = first.map(|e| e.ts).min().unwrap();
    // left end of the timeline: before this session began, so its very beginning
    t.click(x, y);
    assert_eq!(t.app.map.at, Some(first));
    let out = t.screen();
    has(&out, &["back to live"]);
    assert!(
        !out.contains("Running tests"),
        "nobody runs tests yet:\n{out}"
    );
    // dragging follows the pointer, also when it leaves the line
    t.mouse(MouseEventKind::Drag(MouseButton::Left), 160, y - 10);
    let later = t.app.map.at.unwrap();
    assert!(later > first && later < t.now);
    t.mouse(MouseEventKind::Up(MouseButton::Left), 160, y);
    t.mouse(MouseEventKind::Drag(MouseButton::Left), x + 3, y);
    assert_eq!(t.app.map.at, Some(later), "let go");
    // wheel: more time on the same line
    has(&t.screen(), &["3 minutes"]);
    t.mouse(MouseEventKind::ScrollUp, x + 5, y);
    let out = t.screen();
    has(&out, &["10 minutes"]);
    assert_eq!(t.app.map.at, Some(later));
    // and no empty future: the tests that still run reach the right end
    let l = out
        .lines()
        .rfind(|l| l.contains("Run full test suite"))
        .unwrap();
    assert!(l.trim_end_matches(['"', ' ']).ends_with('▇'), "{l}");
}

#[test]
fn chat_goes_back_too() {
    let mut t = T::new(170, 50);
    t.app.tab = Tab::Map;
    t.busy("s");
    let p = t.transcript("s");
    let line = |ts: i64, s: &str| {
        let iso = chrono::DateTime::from_timestamp_millis(ts)
            .unwrap()
            .to_rfc3339();
        json!({"type": "assistant", "timestamp": iso, "message": {"content": [{"type": "text", "text": s}]}})
    };
    let text = format!(
        "{}\n{}\n",
        line(NOW + 1_000, "FIRST WORDS"),
        line(NOW + 100_000, "LAST WORDS")
    );
    std::fs::write(&p, text).unwrap();
    t.tick(120_000);
    t.press(KeyCode::Enter);
    has(&t.screen(), &["FIRST WORDS", "LAST WORDS"]);
    t.app.map.at = Some(NOW + 50_000);
    let out = t.screen();
    has(&out, &["FIRST WORDS", "as it was at"]);
    assert!(!out.contains("LAST WORDS"));
    // the list tab always shows now
    t.app.tab = Tab::List;
    has(&t.screen(), &["LAST WORDS"]);
}

#[test]
fn past_stays_put() {
    let mut t = sim(170, 50);
    t.press(KeyCode::Left);
    let then = t.app.map.at.unwrap();
    assert_eq!(then, t.now - 10_000);
    t.busy("new");
    t.tick(3_000);
    t.screen();
    assert_eq!(t.app.map.at, Some(then));
    t.press(KeyCode::Char('l'));
    assert_eq!(t.app.map.at, None);
    // stepping past the end is now
    t.press(KeyCode::Left);
    t.press(KeyCode::Right);
    t.press(KeyCode::Right);
    assert_eq!(t.app.map.at, None);
    // esc leaves the past before anything else
    t.press(KeyCode::Left);
    assert!(!t.press(KeyCode::Esc));
    assert_eq!(t.app.map.at, None);
}

#[test]
fn replay_skips_quiet() {
    let mut t = T::new(150, 46);
    t.app.tab = Tab::Map;
    t.hook("s", "UserPromptSubmit", json!({"prompt": "one"}));
    t.now += 3_600_000; // an hour of nothing
    t.hook(
        "s",
        "PreToolUse",
        tool(None, "Bash", "b", json!({"command": "ls"})),
    );
    t.now += 2_000;
    t.hook(
        "s",
        "PostToolUse",
        tool(None, "Bash", "b", json!({"command": "ls"})),
    );
    t.hook("s", "Stop", json!({}));
    t.tick(60_000);
    t.screen();
    t.press(KeyCode::Char('r'));
    assert_eq!(t.app.map.at, Some(NOW + 1));
    assert!(t.app.map.playing);
    t.app.map.speed = 1.;
    t.tick(100);
    t.screen();
    let at = t.app.map.at.unwrap();
    assert!((NOW + 3_590_000..NOW + 3_600_100).contains(&at), "{at}");
    for _ in 0..8 {
        t.tick(1_000);
        t.screen();
    }
    assert_eq!(t.app.map.at, None, "live again after the last event");
    // space holds it, space lets it go
    t.press(KeyCode::Char('R'));
    t.press(KeyCode::Char(' '));
    let held = t.app.map.at;
    t.tick(500);
    assert_eq!(t.app.map.at, held);
    t.press(KeyCode::Char(' '));
    assert!(t.app.map.playing);
}

#[test]
fn keys_do_it_all() {
    let mut t = sim(170, 50);
    t.press(KeyCode::Down);
    let out = t.screen();
    has(&out, &["click to talk to it"]); // the card of the agent picked with the keys
    t.press(KeyCode::Enter);
    assert_eq!(t.app.focus, Focus::Chat);
    t.press(KeyCode::Esc);
    t.press(KeyCode::Char('t'));
    has(&t.screen(), &["What you asked"]);
    let mut seen = vec![];
    while let Some(p) = t.app.map.panel {
        seen.push(p);
        t.screen();
        t.press(KeyCode::Char('t'));
    }
    assert!(
        seen.len() > 3 && seen.windows(2).all(|w| w[0] < w[1]),
        "{seen:?}"
    );
    t.press(KeyCode::Char('t'));
    t.press(KeyCode::Char('t'));
    t.press(KeyCode::Down);
    t.press(KeyCode::Enter);
    assert!(t.app.map.at.is_some());
    t.press(KeyCode::Esc);
    t.press(KeyCode::Esc);
    let sid = |t: &T| {
        t.app
            .selected
            .clone()
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .to_string()
    };
    let a = sid(&t);
    t.press(KeyCode::Tab);
    assert_ne!(sid(&t), a);
    t.press(KeyCode::BackTab);
    assert_eq!(sid(&t), a);
    t.press(KeyCode::Char('n'));
    assert_eq!(t.app.tab, Tab::Map);
    has(&t.screen(), &["Needs you"]);
    assert!(t.press(KeyCode::Char('q')));
}

#[test]
fn waiting_on() {
    let mut t = T::new(150, 46);
    t.app.tab = Tab::Map;
    t.busy("s");
    for (i, took) in [(1, 60_000), (2, 60_000)] {
        let v = tool(
            None,
            "Bash",
            &format!("t{i}"),
            json!({"command": "cargo test"}),
        );
        t.hook("s", "PreToolUse", v.clone());
        t.now += took;
        t.hook("s", "PostToolUse", v);
    }
    let v = tool(None, "Bash", "t3", json!({"command": "cargo test"}));
    t.hook("s", "PreToolUse", v);
    t.tick(20_000);
    has(
        &t.screen(),
        &[
            "Waiting on  Running tests: cargo test",
            "usually 1m00s, about 40s left",
        ],
    );
    t.tick(100_000);
    has(&t.screen(), &["slower than normal"]);
}

#[test]
fn terminal_unknown() {
    let mut t = sim(150, 46);
    t.press(KeyCode::Char('g'));
    has(&t.screen(), &["cannot tell which terminal"]);
}

#[test]
fn every_size_every_cell() {
    for (w, h) in [
        (1, 1),
        (3, 9),
        (20, 8),
        (40, 12),
        (80, 24),
        (100, 30),
        (171, 47),
    ] {
        for empty in [false, true] {
            let mut t = if empty { T::new(w, h) } else { T::sim(w, h) };
            t.app.tab = Tab::Map;
            t.tick(1);
            t.screen();
            let step = (w as usize * h as usize / 120).max(1);
            for c in (0..w as usize * h as usize).step_by(step) {
                let (x, y) = ((c % w as usize) as u16, (c / w as usize) as u16);
                t.mouse(MouseEventKind::Moved, x, y);
                t.screen();
                t.click(x, y);
                t.mouse(MouseEventKind::ScrollDown, x, y);
                t.screen();
                t.mouse(MouseEventKind::Drag(MouseButton::Left), w, 0);
                t.mouse(MouseEventKind::Up(MouseButton::Left), 0, h);
                if c % 7 == 0 {
                    t.app.tab = Tab::Map;
                    t.press(KeyCode::Esc);
                    t.press(KeyCode::Char('r'));
                    t.tick(700);
                }
                t.app.tab = Tab::Map;
            }
            for k in "tttttttttzZzzzzzz+-rR lgnsbeop?".chars() {
                t.app.focus = Focus::List;
                t.app.tab = Tab::Map;
                t.press(KeyCode::Char(k));
                t.tick(50);
                t.screen();
            }
        }
    }
}
