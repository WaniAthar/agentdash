//! The dashboard: a live map of what every agent is doing (`map`), and the same as a list
//! with conversations (`view`). Reads the DB read-only (except to queue a message), tails transcripts.
use crate::chat::{self, Chat, Entry, Item};
use crate::claude::{self, Cmd, Limits};
use crate::config::{self, Config};
use crate::db::{self, Event};
use crate::extras::export_value;
use crate::hook::now_ms;
use crate::inbox::{self, Msg, Reach};
use crate::live;
use crate::state::{self, Agent, Ext, Kind, Session, Status};
use crate::transcript::{Tail, Totals};
use anyhow::Result;
use chrono::{Local, TimeZone};
use ratatui::crossterm::event::{
    self, Event as CEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::crossterm::{execute, terminal::SetTitle};
use ratatui::layout::Position;
use ratatui::prelude::*;
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

pub mod map;
pub mod terminal;
pub mod usage;
mod view;
use map::Map;
use terminal::Peek;
use usage::Spend;
use view::*;
pub use view::{draw, human};

// ponytail: loads sessions active in the last 24h and keeps their events in memory; add
// eviction if a dashboard left open for days gets heavy.
const WINDOW_MS: i64 = 24 * 3600 * 1000;
const LOG_KINDS: [&str; 6] = ["all", "tools", "agents", "waits", "errors", "lifecycle"];
/// Id of an event made up for a session known only from the registry.
const SYNTHETIC: i64 = -1;
/// Below this width the list and the chat take turns on screen.
const SPLIT_AT: u16 = 100;

const PALETTE: [Color; 5] = [
    Color::Indexed(111),
    Color::Indexed(176),
    Color::Indexed(114),
    Color::Indexed(180),
    Color::Indexed(80),
];

/// Stable color per session (hash of the id), shared by the list, chart and stream.
pub fn scolor(sid: &str) -> Color {
    let h = sid
        .bytes()
        .fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    PALETTE[h as usize % PALETTE.len()]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Map,
    List,
    Stream,
    Usage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    List,
    Chat,
}

pub struct Row {
    /// `<session>` or `<session>/<agent>`.
    pub key: String,
    pub session: usize,
    pub name: String,
    pub agent: Agent,
    pub prefix: String,
    pub master: bool,
    /// Subagents of this session that are not shown because it is folded.
    pub folded: usize,
    pub totals: Totals,
    pub cost: Option<f64>,
}

/// One half-typed message. `at` counts characters.
#[derive(Default, Clone)]
struct Draft {
    text: String,
    at: usize,
}

impl Draft {
    fn byte(&self, at: usize) -> usize {
        self.text
            .char_indices()
            .nth(at)
            .map_or(self.text.len(), |(i, _)| i)
    }
    fn insert(&mut self, s: &str) {
        self.text.insert_str(self.byte(self.at), s);
        self.at += s.chars().count();
    }
    fn delete(&mut self, from: usize, to: usize) {
        let (a, b) = (self.byte(from), self.byte(to));
        self.text.replace_range(a..b, "");
        self.at = from;
    }
    fn len(&self) -> usize {
        self.text.chars().count()
    }
}

/// What a click at some place means. Rebuilt on every draw.
#[derive(Clone, PartialEq, Debug)]
enum Hit {
    Row(usize),
    Tab(Tab),
    Chat,
    NextWaiting,
    // on the map
    Map,
    /// Its key, like `Row::key`.
    Agent(String),
    Station(usize),
    Session(String),
    /// One agent's line on the timeline.
    Lane(Option<String>),
    Panel,
    Entry(usize),
    Play,
    Live,
    /// A row of the `/` menu.
    Command(usize),
    /// Out of a session's terminal.
    Back,
    /// Something that happened in a session.
    Moment(String, i64),
}

/// What Claude Code answered, from the thread that asked.
enum News {
    Commands(String, Vec<Cmd>),
    Limits(Limits),
}

pub struct App {
    pub db: PathBuf,
    conn: Option<Connection>,
    ino: u64,
    pub cfg: Config,
    /// Claude Code's own process registry. None in tests and simulations.
    pub registry: Option<PathBuf>,
    /// Claude Code, to ask for its commands and limits. None in tests and simulations.
    pub claude: Option<PathBuf>,
    pub rex: PathBuf,
    news: (Sender<News>, Receiver<News>),
    /// Per folder.
    commands: HashMap<String, Vec<Cmd>>,
    /// Commands to show before Claude Code has answered.
    known: Vec<Cmd>,
    menu_at: usize,
    menu_off: bool,
    menu_asked: bool,
    peek: Option<Peek>,
    pub limits: Option<Limits>,
    limits_next: i64,
    spend: Spend,
    /// Usage of the last 24 hours instead of the running 5.
    usage_day: bool,
    pub events: Vec<Event>,
    last_id: i64,
    pub tails: HashMap<String, Tail>,
    links: HashMap<String, String>,
    /// Open sessions we already looked up in the DB and on disk.
    fetched: HashSet<String>,
    procs: HashMap<String, state::Proc>,
    pub sessions: Vec<Session>,
    pub blocked: HashSet<String>,
    pub rows: Vec<Row>,
    pub selected: Option<String>,
    list_top: usize,
    /// Scrolled with the wheel: stop keeping the selection in view until it moves.
    list_free: bool,
    folded: HashSet<String>,
    pub tab: Tab,
    pub focus: Focus,
    pub map: Map,
    /// Whose conversation is on the right.
    pub open: Option<String>,
    chat: Chat,
    chat_path: Option<String>,
    lines: Vec<Line<'static>>,
    lines_for: (u64, usize, bool, usize),
    messages: Vec<Msg>,
    waiter: bool,
    /// The session whose chat is open, and whether we can type into its terminal.
    typable: (String, bool),
    /// First visible line; None follows the end.
    scroll: Option<usize>,
    /// Lines in the chat when scrolling away from the end, to count what is new.
    seen: usize,
    view_h: usize,
    expanded: bool,
    drafts: HashMap<String, Draft>,
    hits: Vec<(Rect, Hit)>,
    pub show_all: bool,
    pub paused: bool,
    pub detail: bool,
    pub help: bool,
    pub filter: String,
    pub editing: bool,
    pub log_session_only: bool,
    pub log_kind: usize,
    pub toast: Option<(String, i64)>,
    pub now: i64,
    waiting: HashSet<(String, i64)>,
    loaded: bool,
    bell: bool,
    /// Per session: tokens per minute, last 60 minutes.
    pub series: Vec<(String, Vec<u64>)>,
    pub tok_hour: u64,
    pub tok_today: u64,
    pub cost_today: Option<f64>,
}

impl App {
    pub fn new(db: PathBuf, cfg: Config) -> App {
        App {
            db,
            conn: None,
            ino: 0,
            cfg,
            registry: None,
            claude: None,
            rex: "rex".into(),
            news: channel(),
            commands: HashMap::new(),
            known: claude::commands(&serde_json::Value::Null, ""),
            menu_at: 0,
            menu_off: false,
            menu_asked: false,
            peek: None,
            limits: None,
            limits_next: 0,
            spend: Spend::default(),
            usage_day: false,
            events: vec![],
            last_id: 0,
            tails: HashMap::new(),
            links: HashMap::new(),
            fetched: HashSet::new(),
            procs: HashMap::new(),
            sessions: vec![],
            blocked: HashSet::new(),
            rows: vec![],
            selected: None,
            list_top: 0,
            list_free: false,
            folded: HashSet::new(),
            tab: Tab::Map,
            focus: Focus::List,
            map: Map::default(),
            open: None,
            chat: Chat::default(),
            chat_path: None,
            lines: vec![],
            lines_for: (u64::MAX, 0, false, 0),
            messages: vec![],
            waiter: false,
            typable: (String::new(), false),
            scroll: None,
            seen: 0,
            view_h: 0,
            expanded: false,
            drafts: HashMap::new(),
            hits: vec![],
            show_all: false,
            paused: false,
            detail: false,
            help: false,
            filter: String::new(),
            editing: false,
            log_session_only: false,
            log_kind: 0,
            toast: None,
            now: 0,
            waiting: HashSet::new(),
            loaded: false,
            bell: false,
            series: vec![],
            tok_hour: 0,
            tok_today: 0,
            cost_today: None,
        }
    }

    fn stale_ms(&self) -> i64 {
        self.cfg.stale_minutes as i64 * 60_000
    }

    // ── data ─────────────────────────────────────────────────────────────────────────────

    pub fn refresh(&mut self, now: i64) {
        self.pass(now);
        self.read_news();
        if !self.paused {
            self.sync();
        }
    }

    fn sync(&mut self) {
        self.read_events();
        self.read_registry();
        self.rebuild();
        let mut changed = false;
        let paths: Vec<(String, String)> = self
            .sessions
            .iter()
            .flat_map(|s| s.root.walk())
            .filter_map(|a| Some((a.id.clone(), a.transcript.clone()?)))
            .collect();
        for (id, p) in paths {
            if !self.links.contains_key(&id) && p.contains("/subagents/") {
                if let Some(call) = live::launched_by(Path::new(&p)) {
                    self.links.insert(id, call);
                    changed = true;
                }
            }
            changed |= self.tails.entry(p.clone()).or_default().poll(Path::new(&p));
        }
        if changed {
            self.rebuild();
        }
        self.metrics();
        self.read_chat();
        self.watch_waits();
    }

    fn read_events(&mut self) {
        // deleted or replaced underneath us (a new simulation, a manual cleanup)
        let ino = std::fs::metadata(&self.db).map_or(0, |m| m.ino());
        if ino != self.ino {
            self.ino = ino;
            self.conn = None;
            self.events.clear();
            self.fetched.clear();
            self.last_id = 0;
        }
        if self.conn.is_none() && ino != 0 {
            self.conn = db::open_ro(&self.db).ok();
        }
        let Some(c) = &self.conn else {
            self.messages.clear();
            return;
        };
        if let Ok((new, max)) = db::load(c, self.last_id, self.now - WINDOW_MS) {
            // a session from before the window came back: fetch its history too
            let known: HashSet<&str> = self.events.iter().map(|e| e.session_id.as_str()).collect();
            let back: HashSet<String> = new
                .iter()
                .filter(|e| self.last_id > 0 && !known.contains(e.session_id.as_str()))
                .map(|e| e.session_id.clone())
                .collect();
            for sid in &back {
                // up to max: a hook may have written since, and the next read brings that
                let old = db::load_session(c, sid).unwrap_or_default();
                self.events.extend(old.into_iter().filter(|e| e.id <= max));
            }
            self.events
                .extend(new.into_iter().filter(|e| !back.contains(&e.session_id)));
            self.last_id = max;
        }
        self.blocked = db::blocked_all(c).unwrap_or_default();
    }

    /// Sessions that are open right now but have no event in the window: quiet for a day,
    /// or started before agentdash was installed. Their process is the proof they exist.
    fn read_registry(&mut self) {
        let Some(dir) = &self.registry else { return };
        self.procs = live::sessions(dir);
        // an open session we only know from here closes when its process does
        let procs = &self.procs;
        self.fetched.retain(|sid| procs.contains_key(sid));
        self.events
            .retain(|e| e.id != SYNTHETIC || procs.get(&e.session_id).is_some_and(|p| p.alive));
        for e in &mut self.events {
            if e.id == SYNTHETIC && e.transcript.is_none() {
                let t = live::transcript(dir, &e.session_id);
                e.transcript = t.map(|t| t.to_string_lossy().into_owned());
            }
        }
        let known: HashSet<&str> = self.events.iter().map(|e| e.session_id.as_str()).collect();
        let missing: Vec<(String, state::Proc)> = procs
            .iter()
            .filter(|(sid, p)| {
                p.alive && !known.contains(sid.as_str()) && !self.fetched.contains(*sid)
            })
            .map(|(sid, p)| (sid.clone(), p.clone()))
            .collect();
        for (sid, p) in missing {
            let mut evs = self
                .conn
                .as_ref()
                .and_then(|c| db::load_session(c, &sid).ok())
                .unwrap_or_default();
            evs.retain(|e| e.id <= self.last_id);
            if evs.is_empty() {
                evs.push(Event {
                    id: SYNTHETIC,
                    ts: p.since - 1, // so that a busy process counts as newer
                    session_id: sid.clone(),
                    event: "SessionStart".into(),
                    cwd: Some(p.cwd),
                    transcript: live::transcript(dir, &sid)
                        .map(|t| t.to_string_lossy().into_owned()),
                    ..Default::default()
                });
            }
            self.events.extend(evs);
            self.fetched.insert(sid);
        }
    }

    fn rebuild(&mut self) {
        let ext = Ext {
            totals: self
                .tails
                .iter()
                .map(|(k, t)| (k.clone(), t.totals.clone()))
                .collect(),
            phases: self
                .tails
                .iter()
                .map(|(k, t)| (k.clone(), t.phase))
                .collect(),
            live: self.procs.clone(),
            links: self.links.clone(),
            window: self.cfg.context_window,
        };
        self.sessions = state::build(&self.events, self.now, self.stale_ms(), &ext);
        // several open sessions in one folder need more than its name
        let open = |s: &&Session| !matches!(s.root.status, Status::Ended | Status::Stale);
        let mut same: HashMap<String, usize> = HashMap::new();
        for s in self.sessions.iter().filter(open) {
            *same.entry(session_name(s)).or_default() += 1;
        }
        for s in &mut self.sessions {
            let folder = session_name(s);
            if same.get(&folder).is_some_and(|n| *n > 1) {
                let own = s.name.clone().unwrap_or_else(|| short(&s.id));
                s.label = format!("{folder} · {}", cut(Line::raw(own), 24));
            }
        }
        self.rebuild_rows();
    }

    fn rebuild_rows(&mut self) {
        let f = self.filter.to_lowercase();
        let keep = |id: &str| {
            [&self.selected, &self.open]
                .into_iter()
                .flatten()
                .any(|k| k.split('/').next() == Some(id))
        };
        let mut rows = vec![];
        for (si, s) in self.sessions.iter().enumerate() {
            let over = matches!(s.root.status, Status::Ended | Status::Stale);
            if over && !self.show_all && !keep(&s.id) {
                continue;
            }
            if !f.is_empty() && !matches_filter(s, &f) {
                continue;
            }
            let mut m = s.root.clone();
            m.children.clear();
            let cost = s
                .root
                .walk()
                .iter()
                .filter_map(|a| self.cfg.cost(&a.totals))
                .reduce(|a, b| a + b);
            let mut kids = vec![];
            push_children(&s.root.children, si, &s.id, "", &self.cfg, &mut kids);
            let fold = self.folded.contains(&s.id);
            rows.push(Row {
                key: s.id.clone(),
                session: si,
                name: session_name(s),
                agent: m,
                prefix: String::new(),
                master: true,
                folded: if fold { kids.len() } else { 0 },
                totals: s.totals(),
                cost,
            });
            if !fold {
                rows.extend(kids);
            }
        }
        self.rows = rows;
        // "Starting" rows are keyed by their tool call until the agent has an id
        let follow = |k: &String| -> Option<String> {
            if self.rows.iter().any(|r| &r.key == k) {
                return Some(k.clone());
            }
            let (sid, id) = k.split_once('/')?;
            self.rows
                .iter()
                .find(|r| {
                    r.agent.tool_use_id.as_deref() == Some(id)
                        && r.key.split('/').next() == Some(sid)
                })
                .map(|r| r.key.clone())
        };
        let at = self.cursor();
        let selected = self.selected.as_ref().and_then(follow);
        let open = self.open.as_ref().and_then(follow);
        if let (Some(old), Some(new)) = (&self.open, &open) {
            if old != new {
                if let Some(d) = self.drafts.remove(old) {
                    self.drafts.insert(new.clone(), d);
                }
            }
        }
        // a filtered-out or folded chat stays open: only its row is hidden
        self.open = open.or(self.open.take());
        self.selected = selected.or_else(|| {
            let i = at.min(self.rows.len().saturating_sub(1));
            self.rows.get(i).map(|r| r.key.clone())
        });
        if self.focus == Focus::List {
            self.open.clone_from(&self.selected);
        }
    }

    /// Index of the selected row; remembers the last position when the row is gone.
    fn cursor(&self) -> usize {
        self.rows
            .iter()
            .position(|r| Some(&r.key) == self.selected.as_ref())
            .unwrap_or(self.list_top)
    }

    fn read_chat(&mut self) {
        let target = self.target().map(|(s, a)| {
            let over = !a.status.live() && a.kind != Kind::Master
                || matches!(s.root.status, Status::Ended | Status::Stale);
            (s.id.clone(), s.cwd.clone(), a.transcript.clone(), over)
        });
        let Some((sid, cwd, path, over)) = target else {
            self.chat = Chat::default();
            self.chat_path = None;
            self.messages.clear();
            return;
        };
        if path != self.chat_path {
            self.chat = Chat::new(cwd);
            self.lines_for.0 = u64::MAX;
            self.chat_path.clone_from(&path);
        }
        if let Some(p) = &path {
            self.chat.poll(Path::new(p));
        }
        if over {
            self.chat.settle();
        }
        if let Some(c) = &self.conn {
            self.messages = inbox::list(c, &sid).unwrap_or_default();
            self.waiter = inbox::waiter_pid(c, &sid).is_some();
        }
        // finding the pane starts a process: once per conversation
        if self.typable.0 != sid {
            self.typable = (sid.clone(), self.pane(&sid).is_some());
        }
    }

    fn metrics(&mut self) {
        let now_min = self.now.div_euclid(60_000);
        let midnight = Local
            .timestamp_millis_opt(self.now)
            .single()
            .and_then(|d| d.date_naive().and_hms_opt(0, 0, 0))
            .and_then(|d| d.and_local_timezone(Local).earliest())
            .map_or(self.now, |d| d.timestamp_millis());
        let mid_min = midnight.div_euclid(60_000);
        let owner: HashMap<&str, &str> = self
            .sessions
            .iter()
            .flat_map(|s| {
                s.root
                    .walk()
                    .into_iter()
                    .filter_map(move |a| a.transcript.as_deref().map(|p| (p, s.id.as_str())))
            })
            .collect();
        let mut per: HashMap<String, Vec<u64>> = HashMap::new();
        let (mut hour, mut today, mut cost) = (0u64, 0u64, None::<f64>);
        for (path, t) in &self.tails {
            let sid = owner.get(path.as_str()).copied().unwrap_or("?");
            for (&m, b) in t.minutes.range(mid_min.min(now_min - 59)..) {
                let sum: u64 = b.iter().sum();
                if m > now_min - 60 && m <= now_min {
                    let i = (59 - (now_min - m)) as usize;
                    hour += sum;
                    per.entry(sid.to_string()).or_insert_with(|| vec![0; 60])[i] += sum;
                }
                if m >= mid_min {
                    today += sum;
                    if let Some(c) = self.cfg.cost_of(&t.totals.model, *b) {
                        *cost.get_or_insert(0.0) += c;
                    }
                }
            }
        }
        let mut series: Vec<(String, Vec<u64>)> = per.into_iter().collect();
        series.sort_by_key(|(id, v)| (std::cmp::Reverse(v.iter().sum::<u64>()), id.clone()));
        self.series = series;
        self.tok_hour = hour;
        self.tok_today = today;
        self.cost_today = cost;
    }

    /// Ring once for each new wait. Waits that were there before we opened stay quiet.
    fn watch_waits(&mut self) {
        let now: HashSet<(String, i64)> =
            self.waiting_agents().map(|(k, a)| (k, a.since)).collect();
        self.bell |= self.loaded && self.cfg.bell && now.iter().any(|w| !self.waiting.contains(w));
        self.waiting = now;
        self.loaded = true;
    }

    /// True once per new wait: time to ring the terminal bell.
    pub fn take_bell(&mut self) -> bool {
        std::mem::take(&mut self.bell)
    }

    fn waiting_agents(&self) -> impl Iterator<Item = (String, &Agent)> {
        self.sessions.iter().flat_map(|s| {
            s.root
                .walk()
                .into_iter()
                .filter(|a| a.status == Status::Waiting)
                .map(|a| (row_key(s, a), a))
        })
    }

    fn find(&self, key: &str) -> Option<(&Session, &Agent)> {
        let sid = key.split('/').next()?;
        let s = self.sessions.iter().find(|s| s.id == sid)?;
        let a = s.root.walk().into_iter().find(|a| row_key(s, a) == key)?;
        Some((s, a))
    }

    /// The agent whose chat is open.
    fn target(&self) -> Option<(&Session, &Agent)> {
        self.find(self.open.as_ref()?)
    }

    fn selected_row(&self) -> Option<&Row> {
        self.rows
            .iter()
            .find(|r| Some(&r.key) == self.selected.as_ref())
    }

    fn selected_session(&self) -> Option<&Session> {
        self.selected_row().map(|r| &self.sessions[r.session])
    }

    fn say(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), self.now));
    }

    // ── input ────────────────────────────────────────────────────────────────────────────

    /// Whether a row can be seen: the map leaves out what has finished.
    fn there(&self, i: usize) -> bool {
        let r = &self.rows[i];
        self.tab != Tab::Map || r.master || self.map.on_screen(&r.agent, self.now)
    }

    pub fn select(&mut self, i: usize) {
        if self.rows.is_empty() {
            return;
        }
        let key = self.rows[i.min(self.rows.len() - 1)].key.clone();
        self.selected = Some(key.clone());
        self.list_free = false;
        self.show(key);
    }

    fn show(&mut self, key: String) {
        if self.open.as_ref() != Some(&key) {
            self.open = Some(key);
            self.scroll = None;
        }
        self.read_chat();
    }

    fn next_waiting(&mut self) {
        let all: Vec<String> = self.waiting_agents().map(|(k, _)| k).collect();
        let at = all.iter().position(|k| Some(k) == self.selected.as_ref());
        let Some(k) = all.get(at.map_or(0, |i| (i + 1) % all.len())).cloned() else {
            return self.say("nobody is waiting for you");
        };
        if let Some(sid) = k.split('/').next() {
            self.folded.remove(sid);
        }
        if self.tab != Tab::Map {
            self.tab = Tab::List;
        }
        self.selected = Some(k.clone());
        self.list_free = false;
        self.rebuild_rows();
        if self.selected.as_ref() != Some(&k) {
            self.filter.clear(); // it was hiding the one who needs you
            self.selected = Some(k.clone());
            self.rebuild_rows();
        }
        self.show(k);
    }

    /// Returns true to quit.
    pub fn key(&mut self, k: KeyEvent) -> bool {
        if self.terminal_shown() {
            self.terminal_key(k);
            return false;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            return true;
        }
        if self.editing {
            match k.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.editing = false;
                }
                KeyCode::Enter => self.editing = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                }
                KeyCode::Char(c) if !ctrl => self.filter.push(c),
                _ => {}
            }
            self.rebuild_rows();
            self.read_chat();
            return false;
        }
        if self.help || self.detail {
            match k.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?' | 'i') => {
                    self.help = false;
                    self.detail = false;
                    return false;
                }
                KeyCode::Char('q') => return true,
                _ => {}
            }
        }
        if matches!(self.tab, Tab::Map | Tab::List) && self.focus == Focus::Chat {
            self.chat_key(k);
            return false;
        }
        if (self.tab == Tab::Map && self.map_key(k))
            || (self.tab == Tab::Usage && self.usage_key(k))
        {
            return false;
        }
        let cur = self.cursor();
        match k.code {
            KeyCode::Char('q') => return true,
            KeyCode::Esc if self.tab != Tab::Map => self.tab = Tab::Map,
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.rebuild_rows();
            }
            KeyCode::Esc => self.say("q quits"),
            KeyCode::Char('1') => self.tab = Tab::Map,
            KeyCode::Char('2') => self.tab = Tab::List,
            KeyCode::Char('3') => self.tab = Tab::Stream,
            KeyCode::Char('4') => self.tab = Tab::Usage,
            KeyCode::Down | KeyCode::Char('j') => {
                let next = (cur + 1..self.rows.len()).find(|&i| self.there(i));
                self.select(next.unwrap_or(cur));
            }
            KeyCode::Up | KeyCode::Char('k') => {
                let next = (0..cur).rev().find(|&i| self.there(i));
                self.select(next.unwrap_or(cur));
            }
            KeyCode::PageDown => self.select(cur + 10),
            KeyCode::PageUp => self.select(cur.saturating_sub(10)),
            KeyCode::Home | KeyCode::Char('g') => self.select(0),
            KeyCode::End | KeyCode::Char('G') => self.select(usize::MAX),
            KeyCode::Left | KeyCode::Char('h') => self.fold(true),
            KeyCode::Right | KeyCode::Char('l') => self.fold(false),
            KeyCode::Enter | KeyCode::Tab => {
                if self.tab != Tab::Map {
                    self.tab = Tab::List;
                }
                if self.target().is_some() {
                    self.focus = Focus::Chat;
                }
            }
            KeyCode::Char('n') => self.next_waiting(),
            KeyCode::Char('a') => self.show_terminal(),
            KeyCode::Char('/') => self.editing = true,
            KeyCode::Char('s') => {
                self.show_all = !self.show_all;
                self.rebuild_rows();
                self.read_chat();
                self.say(if self.show_all {
                    "showing finished sessions"
                } else {
                    "hiding finished sessions"
                });
            }
            KeyCode::Char('i') => self.detail = self.selected_row().is_some(),
            KeyCode::Char('?') => self.help = true,
            KeyCode::Char('o') => self.expanded = !self.expanded,
            KeyCode::Char('p') => {
                self.paused = !self.paused;
                self.say(if self.paused { "paused" } else { "live again" });
            }
            KeyCode::Char('f') if self.tab == Tab::Stream => {
                self.log_kind = (self.log_kind + 1) % LOG_KINDS.len();
            }
            KeyCode::Char('t') if self.tab == Tab::Stream => {
                self.log_session_only = !self.log_session_only;
            }
            KeyCode::Char('e') => self.export(),
            KeyCode::Char('b') => self.toggle_block(),
            _ => {}
        }
        false
    }

    fn fold(&mut self, on: bool) {
        let Some(key) = &self.selected else { return };
        let sid = key.split('/').next().unwrap_or("").to_string();
        if on {
            self.folded.insert(sid.clone());
            self.selected = Some(sid);
        } else {
            self.folded.remove(&sid);
        }
        self.rebuild_rows();
        self.read_chat();
    }

    fn chat_key(&mut self, k: KeyEvent) {
        let Some(key) = self.open.clone() else {
            self.focus = Focus::List;
            return;
        };
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let page = self.view_h.saturating_sub(2).max(1) as isize;
        let empty = self.drafts.get(&key).is_none_or(|d| d.text.is_empty());
        if self.menu_key(k) {
            return;
        }
        match k.code {
            KeyCode::Char('t') if ctrl => return self.show_terminal(),
            KeyCode::Esc => {
                self.focus = Focus::List;
                self.rebuild_rows();
                self.read_chat();
                return;
            }
            KeyCode::Tab => return self.step(1),
            KeyCode::BackTab => return self.step(-1),
            KeyCode::PageUp => return self.scroll_by(-page),
            KeyCode::PageDown => return self.scroll_by(page),
            KeyCode::Up => return self.scroll_by(-1),
            KeyCode::Down => return self.scroll_by(1),
            KeyCode::End if empty => {
                self.scroll = None;
                return;
            }
            KeyCode::Home if empty => {
                self.scroll = Some(0);
                self.seen = self.lines.len();
                return;
            }
            KeyCode::Enter if !alt && !shift => return self.send(&key),
            KeyCode::Char('n') if ctrl => return self.step(1),
            KeyCode::Char('p') if ctrl => return self.step(-1),
            KeyCode::Char('o') if ctrl => {
                self.expanded = !self.expanded;
                return;
            }
            KeyCode::Char('x') if ctrl => return self.withdraw(&key),
            _ => {}
        }
        let d = self.drafts.entry(key).or_default();
        let (at, len) = (d.at, d.len());
        match k.code {
            KeyCode::Enter => d.insert("\n"),
            KeyCode::Char('j') if ctrl => d.insert("\n"),
            KeyCode::Char('u') if ctrl => d.delete(0, at),
            KeyCode::Char('a') if ctrl => d.at = 0,
            KeyCode::Char('e') if ctrl => d.at = len,
            KeyCode::Char('w') if ctrl => {
                let left: Vec<char> = d.text.chars().take(at).collect();
                let word = left.iter().rposition(|c| !c.is_whitespace()).unwrap_or(0);
                let from = left[..word].iter().rposition(|c| c.is_whitespace());
                d.delete(from.map_or(0, |i| i + 1), at);
            }
            KeyCode::Char(c) if !ctrl && !alt => d.insert(&c.to_string()),
            KeyCode::Backspace if at > 0 => d.delete(at - 1, at),
            KeyCode::Delete if at < len => d.delete(at, at + 1),
            KeyCode::Left => d.at = at.saturating_sub(1),
            KeyCode::Right => d.at = (at + 1).min(len),
            KeyCode::Home => d.at = 0,
            KeyCode::End => d.at = len,
            _ => {}
        }
        self.edited();
    }

    /// Next / previous agent without leaving the chat.
    fn step(&mut self, by: isize) {
        let n = self.rows.len();
        if n > 0 {
            let i = self.cursor() as isize + by;
            self.select(i.rem_euclid(n as isize) as usize);
        }
    }

    fn scroll_by(&mut self, by: isize) {
        let end = self.lines.len().saturating_sub(self.view_h);
        let from = self.scroll.unwrap_or(end);
        let to = from.saturating_add_signed(by);
        if self.scroll.is_none() {
            self.seen = self.lines.len();
        }
        self.scroll = (to < end).then_some(to);
    }

    pub fn paste(&mut self, s: String) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        if self.terminal_shown() {
            return self.terminal_paste(&s);
        }
        if self.editing {
            self.filter.push_str(s.lines().next().unwrap_or(""));
            self.rebuild_rows();
        } else if let (Focus::Chat, Some(k)) = (self.focus, &self.open) {
            self.drafts.entry(k.clone()).or_default().insert(&s);
            self.edited();
        }
    }

    fn hit_at(&self, p: Position) -> Option<Hit> {
        let hit = self.hits.iter().rev().find(|(r, _)| r.contains(p));
        hit.map(|(_, h)| h.clone())
    }

    pub fn mouse(&mut self, m: MouseEvent) {
        let hit = self.hit_at(Position::new(m.column, m.row));
        if self.help || self.detail {
            if matches!(m.kind, MouseEventKind::Down(_)) {
                self.help = false;
                self.detail = false;
            }
            return;
        }
        let click = matches!(m.kind, MouseEventKind::Down(MouseButton::Left));
        if self.terminal_shown() {
            let page = match m.kind {
                MouseEventKind::ScrollUp => KeyCode::PageUp,
                MouseEventKind::ScrollDown => KeyCode::PageDown,
                _ if !click => return,
                _ => {
                    if matches!(hit, Some(Hit::Back | Hit::Tab(_))) {
                        self.leave_terminal();
                    }
                    if let Some(Hit::Tab(t)) = hit {
                        self.tab = t;
                    }
                    return;
                }
            };
            return self.terminal_key(KeyEvent::new(page, KeyModifiers::NONE));
        }
        if let (true, Some(Hit::Command(i))) = (click, &hit) {
            return self.take_command(*i, " ");
        }
        let p = Some(Position::new(m.column, m.row));
        self.map.still = match m.kind {
            MouseEventKind::Moved => self.map.still && self.map.pointer == p,
            MouseEventKind::Down(_) | MouseEventKind::Drag(_) | MouseEventKind::Up(_) => true,
            _ => self.map.still,
        };
        self.map.pointer = p;
        if self.tab == Tab::Map {
            self.map_mouse(m, hit.clone());
        }
        let wheel = match m.kind {
            _ if self.tab == Tab::Map && !matches!(m.kind, MouseEventKind::Down(_)) => return,
            MouseEventKind::ScrollUp => -3,
            MouseEventKind::ScrollDown => 3,
            MouseEventKind::Down(MouseButton::Left) => 0,
            _ => return,
        };
        match hit {
            Some(Hit::Chat) if wheel != 0 => self.scroll_by(wheel),
            Some(Hit::Row(_)) if wheel != 0 => {
                self.list_top = self
                    .list_top
                    .saturating_add_signed(wheel.signum())
                    .min(self.rows.len().saturating_sub(1));
                self.list_free = true;
            }
            _ if wheel != 0 => {}
            Some(Hit::Row(i)) => {
                self.select(i);
                self.focus = Focus::Chat;
            }
            Some(Hit::Tab(t)) => self.tab = t,
            Some(Hit::Session(k)) if self.tab == Tab::Usage => {
                self.tab = Tab::Map;
                self.go_live();
                self.talk(k);
            }
            Some(Hit::Moment(k, ts)) => {
                self.tab = Tab::Map;
                self.pick_session(k);
                self.read_scene();
                self.go(ts);
            }
            Some(Hit::Chat) if self.target().is_some() => self.focus = Focus::Chat,
            Some(Hit::NextWaiting) => self.next_waiting(),
            _ => {}
        }
    }

    /// Screen line where row `i` was last drawn, if it was.
    pub fn row_at(&self, i: usize) -> Option<u16> {
        self.hits.iter().find_map(|(r, h)| match h {
            Hit::Row(n) if *n == i && !r.is_empty() => Some(r.y),
            _ => None,
        })
    }

    fn reach(&self) -> Option<Reach> {
        let (s, a) = self.target()?;
        Some(inbox::reach(s, a, self.waiter))
    }

    fn send(&mut self, key: &str) {
        let text = self
            .drafts
            .get(key)
            .map_or("", |d| d.text.trim())
            .to_string();
        if text.is_empty() {
            return;
        }
        // the open chat can be a moment behind: judge by what is true now
        self.sync();
        let Some((s, a)) = self.target() else { return };
        let (sid, id, master) = (s.id.clone(), a.id.clone(), a.kind == Kind::Master);
        let row = row_key(s, a);
        let command = claude::is_command(&text);
        if command && !master {
            return self.say("not sent: commands go to the main agent, not to a subagent");
        }
        // an idle session: typed there it is an ordinary prompt, and starts it right away
        let idle = matches!(self.reach(), Some(Reach::NextPrompt | Reach::Wakes));
        if command || (master && idle) {
            if self.type_there(&sid, &text) {
                self.drafts.remove(key);
                self.scroll = None;
                return;
            }
            if command {
                return;
            }
        }
        let via = match self.reach() {
            Some(Reach::No(why)) => return self.say(format!("not sent: {why}")),
            r => r == Some(Reach::ViaMain),
        };
        let agent = (!master).then_some(id.as_str());
        let now = self.now;
        let r = db::open_rw(&self.db).and_then(|c| {
            let id = inbox::send(&c, &sid, agent, &text, now)?;
            if via {
                inbox::send_via_main(&c, id)?;
            }
            Ok(())
        });
        match r {
            Ok(()) => {
                // a "Starting" agent can have got its real key in the sync above
                self.drafts.remove(key);
                self.drafts.remove(&row);
                self.scroll = None;
                self.read_chat();
            }
            Err(e) => self.say(format!("not sent: {e}")),
        }
    }

    /// Take back the newest message that has not been delivered, into the draft.
    fn withdraw(&mut self, key: &str) {
        let Some(m) = self.mine().filter(|m| m.delivered.is_none()).last() else {
            return self.say("nothing queued to take back");
        };
        let (id, text) = (m.id, m.text.clone());
        match db::open_rw(&self.db).and_then(|c| inbox::withdraw(&c, id)) {
            Ok(true) => {
                let d = self.drafts.entry(key.to_string()).or_default();
                if !d.text.is_empty() {
                    d.text.push('\n');
                }
                d.text.push_str(&text);
                d.at = d.len();
            }
            Ok(false) => self.say("already delivered"),
            Err(e) => self.say(format!("could not take it back: {e}")),
        }
        self.read_chat();
    }

    /// Messages sent to the agent whose chat is open.
    fn mine(&self) -> impl Iterator<Item = &Msg> {
        let id = self
            .open
            .as_deref()
            .and_then(|k| k.split_once('/'))
            .map(|(_, a)| a);
        self.messages
            .iter()
            .filter(move |m| m.agent_id.as_deref() == id)
    }

    fn export(&mut self) {
        let Some(s) = self.selected_session() else {
            return;
        };
        let evs: Vec<Event> = self
            .events
            .iter()
            .filter(|e| e.session_id == s.id)
            .cloned()
            .collect();
        let v = export_value(s, &evs);
        let dir = self.db.with_file_name("exports");
        let path = dir.join(format!(
            "{}-{}.json",
            s.id,
            Local::now().format("%Y%m%d-%H%M%S")
        ));
        let res = db::ensure_private_dir(&dir)
            .and_then(|_| Ok(std::fs::write(&path, serde_json::to_string_pretty(&v)?)?));
        match res {
            Ok(()) => self.say(format!("exported → {}", path.display())),
            Err(e) => self.say(format!("export failed: {e}")),
        }
    }

    fn toggle_block(&mut self) {
        if !self.cfg.guards.dashboard_control {
            self.say(format!(
                "spawn control is off: set [guards] dashboard_control = true in {}",
                config::path().display()
            ));
            return;
        }
        let Some(sid) = self.selected_session().map(|s| s.id.clone()) else {
            return;
        };
        let on = !self.blocked.contains(&sid);
        match db::open_rw(&self.db).and_then(|c| db::set_block(&c, &sid, on)) {
            Ok(()) => {
                if on {
                    self.blocked.insert(sid.clone());
                } else {
                    self.blocked.remove(&sid);
                }
                self.say(if on {
                    format!("⊘ no new agents for {}", short(&sid))
                } else {
                    format!("new agents allowed for {}", short(&sid))
                });
            }
            Err(e) => self.say(format!("could not write flag: {e}")),
        }
    }
}

// ── running ──────────────────────────────────────────────────────────────────────────────

fn capture(on: bool) {
    let mut out = std::io::stdout();
    let _ = if on {
        execute!(out, event::EnableMouseCapture, event::EnableBracketedPaste)
    } else {
        execute!(
            out,
            event::DisableMouseCapture,
            event::DisableBracketedPaste,
            SetTitle("")
        )
    };
}

pub fn run(db_path: PathBuf, cfg: Config, registry: Option<PathBuf>) -> Result<()> {
    let _ = db::open_rw(&db_path); // create it, or bring an older one up to date
    let mut app = App::new(db_path, cfg);
    // a simulation has no registry, and nothing to ask about
    app.claude = registry.is_some().then(|| "claude".into());
    app.registry = registry;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |i| {
        capture(false);
        hook(i);
    }));
    let mut term = ratatui::init();
    capture(true);
    let res = main_loop(&mut app, &mut term);
    capture(false);
    ratatui::restore();
    res
}

fn main_loop(app: &mut App, term: &mut ratatui::DefaultTerminal) -> Result<()> {
    let mut last: Option<Instant> = None;
    let mut title = String::new();
    loop {
        // the map moves: it needs fresher news and more pictures
        let (news, frame) = if app.tab == Tab::Map {
            (250, 50)
        } else {
            (500, 100)
        };
        if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(news)) {
            app.refresh(now_ms());
            last = Some(Instant::now());
            // visible from another tab
            let (work, wait, _) = counts(app);
            let t = match (wait, work) {
                (0, 0) => "agentdash".to_string(),
                (0, n) => format!("agentdash · {n} working"),
                (n, _) => format!("⚠ {} · agentdash", needs(n)),
            };
            if t != title {
                execute!(std::io::stdout(), SetTitle(&t))?;
                title = t;
            }
        }
        if app.take_bell() {
            execute!(std::io::stdout(), ratatui::crossterm::style::Print('\u{7}'))?;
        }
        if !app.paused {
            app.pass(now_ms());
        }
        app.look(now_ms());
        term.draw(|f| draw(f, app))?;
        // a paste or a spinning wheel arrives as many events: take them all, then draw once
        let mut wait = Duration::from_millis(frame);
        while event::poll(wait)? {
            match event::read()? {
                CEvent::Key(k) if k.kind != KeyEventKind::Release => {
                    if app.key(k) {
                        return Ok(());
                    }
                }
                CEvent::Mouse(m) => app.mouse(m),
                CEvent::Paste(s) => app.paste(s),
                _ => {} // resize: the next draw picks up the new size
            }
            wait = Duration::ZERO;
        }
    }
}
