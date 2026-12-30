//! A scratch dashboard, shared by the tests that drive it with keys and clicks.
#![allow(dead_code)]
use agentdash::config::Config;
use agentdash::tui::{draw, App, Tab};
use agentdash::{db, hook, inbox, simulate};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const NOW: i64 = 1_796_300_000_000;

/// A scratch dashboard: events go in through the real hook code, screens come out as text.
pub struct T {
    pub dir: tempfile::TempDir,
    pub app: App,
    pub term: Terminal<TestBackend>,
    pub now: i64,
}

impl T {
    pub fn raw(w: u16, h: u16) -> T {
        std::env::set_var("TZ", "UTC");
        std::env::set_var("AGENTDASH_CONFIG", "/nonexistent/agentdash.toml");
        let dir = tempfile::tempdir().unwrap();
        let mut app = App::new(dir.path().join("e.db"), Config::default());
        app.tab = Tab::List;
        let term = Terminal::new(TestBackend::new(w, h)).unwrap();
        T {
            dir,
            app,
            term,
            now: NOW,
        }
    }
    pub fn new(w: u16, h: u16) -> T {
        let t = T::raw(w, h);
        db::open_rw(&t.db()).unwrap();
        t
    }
    /// The simulator scenario: two busy sessions, one ended, one stale.
    pub fn sim(w: u16, h: u16) -> T {
        let mut t = T::raw(w, h);
        simulate::populate(&t.db(), t.dir.path(), NOW).unwrap();
        t.tick(0);
        t
    }
    pub fn db(&self) -> PathBuf {
        self.dir.path().join("e.db")
    }
    pub fn transcript(&self, sid: &str) -> PathBuf {
        self.dir.path().join(format!("{sid}.jsonl"))
    }
    pub fn hook(&mut self, sid: &str, name: &str, extra: Value) {
        self.now += 1;
        let mut v = json!({"session_id": sid, "cwd": format!("/w/{sid}"), "hook_event_name": name, "transcript_path": self.transcript(sid)});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let c = db::open_rw(&self.db()).unwrap();
        assert_eq!(hook::handle(&c, &v, self.now), 0);
    }
    pub fn say(&self, path: &Path, text: &str) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        writeln!(
            f,
            "{}",
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": text}]}})
        )
        .unwrap();
    }
    pub fn tick(&mut self, ms: i64) {
        self.now += ms;
        self.app.refresh(self.now);
    }
    pub fn screen(&mut self) -> String {
        let app = &mut self.app;
        self.term.draw(|f| draw(f, app)).unwrap();
        self.term.backend().to_string()
    }
    pub fn press(&mut self, k: KeyCode) -> bool {
        self.app.key(KeyEvent::new(k, KeyModifiers::NONE))
    }
    pub fn ctrl(&mut self, c: char) -> bool {
        self.app
            .key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
    }
    pub fn type_in(&mut self, s: &str) {
        for c in s.chars() {
            self.press(KeyCode::Char(c));
        }
    }
    pub fn mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) {
        self.app.mouse(MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        });
    }
    pub fn click(&mut self, x: u16, y: u16) {
        self.mouse(MouseEventKind::Down(MouseButton::Left), x, y);
    }
    /// Column and row of the first occurrence of `s` on screen.
    pub fn find(&mut self, s: &str) -> (u16, u16) {
        let out = self.screen();
        for (y, l) in out.lines().enumerate() {
            let l = l.trim_start_matches('"');
            if let Some(b) = l.find(s) {
                return (l[..b].chars().count() as u16, y as u16);
            }
        }
        panic!("{s:?} not on screen:\n{out}");
    }
    /// Like `find`, but only where the list is: not in the header, banner or chat.
    pub fn find_row(&mut self, s: &str) -> (u16, u16) {
        self.screen();
        let i = self.app.rows.iter().position(|r| r.name == s).unwrap();
        let y = self
            .app
            .row_at(i)
            .unwrap_or_else(|| panic!("{s} not visible"));
        (5, y)
    }
    pub fn select(&mut self, name: &str) {
        let i = self.app.rows.iter().position(|r| r.name == name);
        self.app
            .select(i.unwrap_or_else(|| panic!("no row {name}")));
    }
    pub fn queued(&self, sid: &str) -> Vec<(Option<String>, String)> {
        let c = db::open_rw(&self.db()).unwrap();
        inbox::list(&c, sid)
            .unwrap()
            .into_iter()
            .map(|m| (m.agent_id, m.text))
            .collect()
    }
    pub fn busy(&mut self, sid: &str) {
        self.hook(sid, "UserPromptSubmit", json!({"prompt": "go"}));
    }
}

pub fn tool(agent: Option<&str>, name: &str, id: &str, input: Value) -> Value {
    let mut v = json!({"tool_name": name, "tool_use_id": id, "tool_input": input});
    if let Some(a) = agent {
        v["agent_id"] = json!(a);
        v["agent_type"] = json!("Explore");
    }
    v
}

pub fn has(out: &str, wants: &[&str]) {
    for w in wants {
        assert!(out.contains(w), "missing {w:?} in\n{out}");
    }
}
