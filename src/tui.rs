//! The dashboard. Reads the DB read-only, polls by last event id, tails transcripts.
//! Visual first: big-digit tiles, a token-flow chart, a fleet bar chart, context gauges,
//! and an agent tree whose rows carry an activity lane and a token bar. Exact numbers
//! live in the detail popup (enter).
use crate::config::{self, Config};
use crate::db::{self, Event};
use crate::extras::export_value;
use crate::hook::now_ms;
use crate::state::{self, Agent, Kind, Session, Status};
use crate::transcript::{Tail, Totals};
use anyhow::Result;
use chrono::{Local, TimeZone};
use ratatui::crossterm::event::{
    self, Event as CEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers,
};
use ratatui::prelude::*;
use ratatui::widgets::{
    Axis, Bar, BarChart, BarGroup, Block, BorderType, Cell, Chart, Clear, Dataset, GraphType,
    LegendPosition, LineGauge, Paragraph, Row as TRow, Table, TableState, Wrap,
};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// ponytail: loads sessions active in the last 24h and keeps their events in memory; add
// eviction if a dashboard left open for days gets heavy.
const WINDOW_MS: i64 = 24 * 3600 * 1000;
const LOG_KINDS: [&str; 6] = ["all", "tools", "agents", "waits", "errors", "lifecycle"];
/// Activity lane: LANE columns of BUCKET_MS each (30 x 20 s = last 10 minutes).
const LANE: usize = 30;
const BUCKET_MS: i64 = 20_000;

const ACC: Color = Color::Cyan;
const ACC2: Color = Color::Magenta;
const PALETTE: [Color; 4] = [Color::Cyan, Color::Magenta, Color::Green, Color::Blue];

/// Stable color per session (hash of the id), shared by tree, chart and stream.
pub fn scolor(sid: &str) -> Color {
    let h = sid
        .bytes()
        .fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    PALETTE[h as usize % PALETTE.len()]
}

pub struct Row {
    pub key: String,
    pub session: usize,
    pub agent: Agent,
    pub prefix: String,
    pub master: bool,
    pub running: usize,
    pub totals: Totals,
    pub cost: Option<f64>,
}

pub struct App {
    pub db: PathBuf,
    conn: Option<Connection>,
    pub cfg: Config,
    pub events: Vec<Event>,
    last_id: i64,
    pub tails: HashMap<String, Tail>,
    pub sessions: Vec<Session>,
    pub blocked: HashSet<String>,
    pub rows: Vec<Row>,
    pub selected: Option<String>,
    pub table: TableState,
    pub show_all: bool,
    pub paused: bool,
    pub detail: bool,
    pub help: bool,
    pub show_log: bool,
    pub filter: String,
    pub editing: bool,
    pub log_session_only: bool,
    pub log_kind: usize,
    pub toast: Option<(String, i64)>,
    pub now: i64,
    pub spark: Vec<u64>,
    /// Per session: tokens per minute, last 60 minutes.
    pub series: Vec<(String, Vec<u64>)>,
    /// Row key -> events per lane bucket.
    pub activity: HashMap<String, [u32; LANE]>,
    /// Row key -> when it started waiting (permission/input).
    pub wait_since: HashMap<String, i64>,
    pub tok_hour: u64,
    pub tok_today: u64,
    pub cost_today: Option<f64>,
}

impl App {
    pub fn new(db: PathBuf, cfg: Config) -> App {
        App {
            db,
            conn: None,
            cfg,
            events: vec![],
            last_id: 0,
            tails: HashMap::new(),
            sessions: vec![],
            blocked: HashSet::new(),
            rows: vec![],
            selected: None,
            table: TableState::default(),
            show_all: false,
            paused: false,
            detail: false,
            help: false,
            show_log: true,
            filter: String::new(),
            editing: false,
            log_session_only: false,
            log_kind: 0,
            toast: None,
            now: 0,
            spark: vec![],
            series: vec![],
            activity: HashMap::new(),
            wait_since: HashMap::new(),
            tok_hour: 0,
            tok_today: 0,
            cost_today: None,
        }
    }

    fn stale_ms(&self) -> i64 {
        self.cfg.stale_minutes as i64 * 60_000
    }

    pub fn refresh(&mut self, now: i64) {
        self.now = now;
        if self.paused {
            return;
        }
        if self.conn.is_none() && self.db.exists() {
            self.conn = db::open_ro(&self.db).ok();
        }
        if let Some(c) = &self.conn {
            if let Ok(new) = db::load(c, self.last_id, now - WINDOW_MS) {
                if let Some(l) = new.last() {
                    self.last_id = l.id;
                }
                self.events.extend(new);
            }
            self.blocked = db::blocked_all(c).unwrap_or_default();
        }
        self.rebuild();
        let paths: Vec<String> = self
            .sessions
            .iter()
            .flat_map(|s| {
                s.root
                    .walk()
                    .into_iter()
                    .filter_map(|a| a.transcript.clone())
            })
            .collect();
        let mut changed = false;
        for p in paths {
            changed |= self.tails.entry(p.clone()).or_default().poll(Path::new(&p));
        }
        if changed {
            self.rebuild();
        }
        self.metrics();
        self.lanes();
    }

    fn rebuild(&mut self) {
        let totals: HashMap<String, Totals> = self
            .tails
            .iter()
            .map(|(k, t)| (k.clone(), t.totals.clone()))
            .collect();
        self.sessions = state::build(&self.events, self.now, self.stale_ms(), &totals);
        self.rebuild_rows();
    }

    fn rebuild_rows(&mut self) {
        let f = self.filter.to_lowercase();
        let mut rows = vec![];
        for (si, s) in self.sessions.iter().enumerate() {
            if !self.show_all && matches!(s.root.status, Status::Ended | Status::Stale) {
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
            rows.push(Row {
                key: s.id.clone(),
                session: si,
                agent: m,
                prefix: String::new(),
                master: true,
                running: s.running_subagents(),
                totals: s.totals(),
                cost,
            });
            push_children(
                &s.root.children,
                si,
                &s.id,
                "",
                self.cfg.show_internal,
                &self.cfg,
                &mut rows,
            );
        }
        self.rows = rows;
        let idx = self
            .selected
            .as_ref()
            .and_then(|k| self.rows.iter().position(|r| &r.key == k))
            .unwrap_or_else(|| self.table.selected().unwrap_or(0))
            .min(self.rows.len().saturating_sub(1));
        self.table.select((!self.rows.is_empty()).then_some(idx));
        self.selected = self.rows.get(idx).map(|r| r.key.clone());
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
        let mut spark = vec![0u64; 60];
        let mut per: HashMap<String, Vec<u64>> = HashMap::new();
        let (mut hour, mut today, mut cost) = (0u64, 0u64, None::<f64>);
        for (path, t) in &self.tails {
            let sid = owner.get(path.as_str()).copied().unwrap_or("?");
            for (&m, b) in t.minutes.range(mid_min.min(now_min - 59)..) {
                let sum: u64 = b.iter().sum();
                if m > now_min - 60 && m <= now_min {
                    let i = (59 - (now_min - m)) as usize;
                    hour += sum;
                    spark[i] += sum;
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
        series.sort_by_key(|(_, v)| std::cmp::Reverse(v.iter().sum::<u64>()));
        self.series = series;
        self.spark = spark;
        self.tok_hour = hour;
        self.tok_today = today;
        self.cost_today = cost;
    }

    fn lanes(&mut self) {
        let start = self.now - LANE as i64 * BUCKET_MS;
        let mut act: HashMap<String, [u32; LANE]> = HashMap::new();
        let mut wait: HashMap<String, i64> = HashMap::new();
        for e in &self.events {
            let key = match &e.agent_id {
                Some(a) => format!("{}/{a}", e.session_id),
                None => e.session_id.clone(),
            };
            match e.event.as_str() {
                "PermissionRequest" => {
                    wait.insert(key.clone(), e.ts);
                }
                "Notification"
                    if matches!(
                        e.label.as_deref(),
                        Some("permission_prompt" | "idle_prompt")
                    ) =>
                {
                    wait.entry(key.clone()).or_insert(e.ts);
                }
                "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" | "UserPromptSubmit"
                | "SubagentStop" | "Stop" | "SessionEnd" => {
                    wait.remove(&key);
                }
                _ => {}
            }
            if e.ts >= start
                && matches!(
                    e.event.as_str(),
                    "PreToolUse" | "UserPromptSubmit" | "SubagentStart" | "PreCompact"
                )
            {
                let i = ((e.ts - start) / BUCKET_MS).clamp(0, LANE as i64 - 1) as usize;
                act.entry(key).or_insert([0; LANE])[i] += 1;
            }
        }
        self.activity = act;
        self.wait_since = wait;
    }

    fn selected_row(&self) -> Option<&Row> {
        self.table.selected().and_then(|i| self.rows.get(i))
    }

    fn selected_session(&self) -> Option<&Session> {
        self.selected_row().map(|r| &self.sessions[r.session])
    }

    fn say(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), self.now));
    }

    fn select(&mut self, i: usize) {
        if self.rows.is_empty() {
            return;
        }
        let i = i.min(self.rows.len() - 1);
        self.table.select(Some(i));
        self.selected = Some(self.rows[i].key.clone());
    }

    /// Returns true to quit.
    pub fn key(&mut self, k: KeyEvent) -> bool {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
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
                KeyCode::Char(c) => self.filter.push(c),
                _ => {}
            }
            self.rebuild_rows();
            return false;
        }
        if self.help || self.detail {
            match k.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') => {
                    self.help = false;
                    self.detail = false;
                    return false;
                }
                KeyCode::Char('q') => return true,
                _ => {}
            }
        }
        let cur = self.table.selected().unwrap_or(0);
        match k.code {
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Down | KeyCode::Char('j') => self.select(cur + 1),
            KeyCode::Up | KeyCode::Char('k') => self.select(cur.saturating_sub(1)),
            KeyCode::PageDown => self.select(cur + 10),
            KeyCode::PageUp => self.select(cur.saturating_sub(10)),
            KeyCode::Home | KeyCode::Char('g') => self.select(0),
            KeyCode::End | KeyCode::Char('G') => self.select(usize::MAX),
            KeyCode::Char('/') => self.editing = true,
            KeyCode::Char('s') => {
                self.show_all = !self.show_all;
                self.rebuild_rows();
                self.say(if self.show_all {
                    "showing ended + stale sessions"
                } else {
                    "hiding ended + stale sessions"
                });
            }
            KeyCode::Enter => self.detail = !self.detail,
            KeyCode::Char('?') => self.help = !self.help,
            KeyCode::Char('l') => self.show_log = !self.show_log,
            KeyCode::Char('p') => {
                self.paused = !self.paused;
                self.say(if self.paused {
                    "refresh paused"
                } else {
                    "refresh resumed"
                });
            }
            KeyCode::Char('f') => {
                self.log_kind = (self.log_kind + 1) % LOG_KINDS.len();
                self.show_log = true;
            }
            KeyCode::Char('t') => {
                self.log_session_only = !self.log_session_only;
                self.show_log = true;
            }
            KeyCode::Char('e') => self.export(),
            KeyCode::Char('b') => self.toggle_block(),
            _ => {}
        }
        false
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
        let dir = db::data_dir().join("exports");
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
                    format!("⊘ new subagents BLOCKED for {}", short(&sid))
                } else {
                    format!("new subagents allowed for {}", short(&sid))
                });
            }
            Err(e) => self.say(format!("could not write flag: {e}")),
        }
    }
}

fn matches_filter(s: &Session, f: &str) -> bool {
    let hay = |x: &str| x.to_lowercase().contains(f);
    hay(&s.id)
        || hay(&s.cwd)
        || hay(&s.model)
        || s.root
            .walk()
            .iter()
            .any(|a| hay(&a.agent_type) || hay(&a.description) || hay(a.status.label()))
}

fn push_children(
    children: &[Agent],
    si: usize,
    sid: &str,
    indent: &str,
    internal: bool,
    cfg: &Config,
    rows: &mut Vec<Row>,
) {
    let vis: Vec<&Agent> = children
        .iter()
        .filter(|a| a.kind != Kind::Internal || internal)
        .collect();
    for (i, a) in vis.iter().enumerate() {
        let last = i + 1 == vis.len();
        let mut c = (*a).clone();
        c.children.clear();
        rows.push(Row {
            key: format!("{sid}/{}", a.id),
            session: si,
            prefix: format!("{indent}{}", if last { "└─" } else { "├─" }),
            master: false,
            running: 0,
            totals: a.totals.clone(),
            cost: cfg.cost(&a.totals),
            agent: c,
        });
        let next = format!("{indent}{}", if last { "  " } else { "│ " });
        push_children(&a.children, si, sid, &next, internal, cfg, rows);
    }
}

// ── formatting ───────────────────────────────────────────────────────────────────────────

pub fn human(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.2}M", n as f64 / 1e6),
    }
}

/// Compact form for big digits: 3 significant-ish chars.
fn compact(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=9_999 => format!("{:.1}k", n as f64 / 1e3),
        10_000..=999_999 => format!("{}k", n / 1000),
        1_000_000..=9_999_999 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{}M", n / 1_000_000),
    }
}

fn elapsed(ms: i64) -> String {
    let s = (ms / 1000).max(0);
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
    }
}

fn clock(ts: i64) -> String {
    Local
        .timestamp_millis_opt(ts)
        .single()
        .map_or_else(|| "--:--:--".into(), |d| d.format("%H:%M:%S").to_string())
}

fn short(id: &str) -> &str {
    &id[..id.len().min(8)]
}

fn project(cwd: &str) -> &str {
    cwd.rsplit('/').find(|s| !s.is_empty()).unwrap_or(cwd)
}

fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

fn bold(c: Color) -> Style {
    Style::new().fg(c).add_modifier(Modifier::BOLD)
}

fn status_color(st: Status) -> Color {
    match st {
        Status::Running => Color::Green,
        Status::Waiting => Color::Yellow,
        Status::Compacting => Color::Magenta,
        Status::Failed => Color::Red,
        Status::Idle => Color::Blue,
        Status::Done => Color::Cyan,
        Status::Ended | Status::Stale => Color::Gray,
    }
}

/// Status as glyph + text; color is extra, never the only signal.
fn pill(st: Status) -> Span<'static> {
    let solid = |t: &'static str, bg: Color| {
        Span::styled(
            t,
            Style::new()
                .fg(Color::Black)
                .bg(bg)
                .add_modifier(Modifier::BOLD),
        )
    };
    match st {
        Status::Running => solid(" ▶ RUN  ", Color::Green),
        Status::Waiting => solid(" ⚠ WAIT ", Color::Yellow),
        Status::Compacting => solid(" ⟳ CMPCT", Color::Magenta),
        Status::Failed => solid(" ✖ FAIL ", Color::Red),
        Status::Idle => Span::styled(" ◌ IDLE ", bold(Color::Blue)),
        Status::Done => Span::styled(" ✔ DONE ", Style::new().fg(ACC)),
        Status::Ended => Span::styled(" ■ END  ", dim()),
        Status::Stale => Span::styled(" ☠ STALE", dim().add_modifier(Modifier::ITALIC)),
    }
}

/// 3-row block font for the stat tiles.
fn glyph3(c: char) -> [&'static str; 3] {
    match c {
        '0' => ["█▀█", "█ █", "▀▀▀"],
        '1' => ["▀█ ", " █ ", "▀▀▀"],
        '2' => ["▀▀█", "█▀▀", "▀▀▀"],
        '3' => ["▀▀█", " ▀█", "▀▀▀"],
        '4' => ["█ █", "▀▀█", "  ▀"],
        '5' => ["█▀▀", "▀▀█", "▀▀▀"],
        '6' => ["█▀▀", "█▀█", "▀▀▀"],
        '7' => ["▀▀█", "  █", "  ▀"],
        '8' => ["█▀█", "█▀█", "▀▀▀"],
        '9' => ["█▀█", "▀▀█", "▀▀▀"],
        '.' => [" ", " ", "▄"],
        'k' => ["█  ", "█▄▀", "▀ ▀"],
        'M' => ["█▄ ▄█", "█ ▀ █", "▀   ▀"],
        '$' => ["▄█▀", "▀█▄", "▀▀ "],
        _ => ["   ", "▀▀▀", "   "],
    }
}

fn big(s: &str, style: Style) -> Vec<Line<'static>> {
    let mut rows = [String::new(), String::new(), String::new()];
    for (i, c) in s.chars().enumerate() {
        let g = glyph3(c);
        for r in 0..3 {
            if i > 0 {
                rows[r].push(' ');
            }
            rows[r].push_str(g[r]);
        }
    }
    rows.into_iter()
        .map(|r| Line::from(Span::styled(r, style)))
        .collect()
}

const LOGO: [&str; 2] = [
    "▄▀█ █▀▀ █▀▀ █▄ █ ▀█▀ █▀▄ ▄▀█ █▀ █ █",
    "█▀█ █▄█ ██▄ █ ▀█  █  █▄▀ █▀█ ▄█ █▀█",
];

/// Horizontal bar with eighth-block resolution.
fn hbar(v: u64, max: u64, width: usize) -> String {
    const EIGHTHS: [char; 9] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];
    if max == 0 {
        return " ".repeat(width);
    }
    let units = ((v as f64 / max as f64) * (width * 8) as f64).round() as usize;
    let units = units.clamp(usize::from(v > 0), width * 8);
    let mut s = "█".repeat(units / 8);
    if units % 8 > 0 {
        s.push(EIGHTHS[units % 8]);
    }
    let n = s.chars().count();
    s + &" ".repeat(width - n)
}

fn ctx_gauge(ctx: u64, window: u64) -> Line<'static> {
    if ctx == 0 || window == 0 {
        return Line::from(Span::styled("        ·", dim())).right_aligned();
    }
    let pct = (ctx * 100 / window).min(999);
    let color = match pct {
        0..=59 => Color::Green,
        60..=84 => Color::Yellow,
        _ => Color::Red,
    };
    let filled = ((pct + 10) / 20).min(5) as usize;
    Line::from(vec![
        Span::styled("▰".repeat(filled), Style::new().fg(color)),
        Span::styled("▱".repeat(5 - filled), dim()),
        Span::raw(format!("{pct:>3}%")),
    ])
    .right_aligned()
}

fn panel<'a>(title: &'a str) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACC).add_modifier(Modifier::DIM))
        .title(Line::from(vec![
            Span::styled("◢ ", Style::new().fg(ACC)),
            Span::styled(title, bold(ACC2)),
            Span::raw(" "),
        ]))
}

// ── drawing ──────────────────────────────────────────────────────────────────────────────

pub fn draw(f: &mut Frame, app: &mut App) {
    let log_h = if app.show_log { 8 } else { 0 };
    let graphs_h = if f.area().height >= 34 { 11 } else { 0 };
    let [head, graphs, body, log, foot] = Layout::vertical([
        Constraint::Length(6),
        Constraint::Length(graphs_h),
        Constraint::Min(6),
        Constraint::Length(log_h),
        Constraint::Length(1),
    ])
    .areas(f.area());
    draw_header(f, app, head);
    if graphs_h > 0 {
        draw_graphs(f, app, graphs);
    }
    draw_table(f, app, body);
    if app.show_log {
        draw_log(f, app, log);
    }
    draw_footer(f, app, foot);
    if app.detail {
        draw_detail(f, app);
    }
    if app.help {
        draw_help(f);
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACC));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let active = app
        .sessions
        .iter()
        .filter(|s| s.root.status.live() || s.root.status == Status::Idle)
        .count();
    let running: usize = app.sessions.iter().map(Session::running_subagents).sum();
    let waiting = app
        .sessions
        .iter()
        .flat_map(|s| s.root.walk())
        .filter(|a| a.status == Status::Waiting)
        .count();
    let mut tiles: Vec<(&str, String, Style)> = vec![
        ("SESSIONS", active.to_string(), bold(ACC)),
        ("SUBAGENTS ▶", running.to_string(), bold(Color::Green)),
        (
            if waiting > 0 {
                "⚠ WAITING"
            } else {
                "WAITING"
            },
            waiting.to_string(),
            if waiting > 0 {
                bold(Color::Yellow)
            } else {
                dim()
            },
        ),
        ("TOKENS · 1H", compact(app.tok_hour), bold(ACC2)),
        ("TOKENS · TODAY", compact(app.tok_today), bold(ACC2)),
    ];
    if let Some(c) = app.cost_today {
        tiles.push(("EST. $ TODAY", format!("{c:.0}"), bold(Color::Green)));
    }
    let tile_w: Vec<u16> = tiles
        .iter()
        .map(|(l, v, _)| {
            let digits: u16 = v
                .chars()
                .map(|c| glyph3(c)[0].chars().count() as u16 + 1)
                .sum();
            digits.max(l.chars().count() as u16) + 3
        })
        .collect();
    let logo_w = 38u16;
    let mut cons = vec![Constraint::Length(logo_w)];
    // drop tiles from the right until they fit
    let mut used = logo_w;
    let mut n = 0;
    for w in &tile_w {
        if used + w > inner.width {
            break;
        }
        used += w;
        n += 1;
    }
    cons.extend(tile_w[..n].iter().map(|w| Constraint::Length(*w)));
    cons.push(Constraint::Fill(1));
    let cols = Layout::horizontal(cons).split(inner);

    let live = if app.paused {
        Span::styled(
            " ❚❚ PAUSED ",
            Style::new()
                .fg(Color::Black)
                .bg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            " ◉ LIVE ",
            Style::new()
                .fg(Color::Black)
                .bg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )
    };
    let logo = vec![
        Line::from(vec![
            Span::styled(
                &LOGO[0][..LOGO[0].char_indices().nth(20).map_or(0, |x| x.0)],
                bold(ACC),
            ),
            Span::styled(
                &LOGO[0][LOGO[0].char_indices().nth(20).map_or(0, |x| x.0)..],
                bold(ACC2),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                &LOGO[1][..LOGO[1].char_indices().nth(20).map_or(0, |x| x.0)],
                bold(ACC),
            ),
            Span::styled(
                &LOGO[1][LOGO[1].char_indices().nth(20).map_or(0, |x| x.0)..],
                bold(ACC2),
            ),
        ]),
        Line::from(Span::styled("claude code · agent telemetry", dim())),
        Line::from(vec![
            live,
            Span::styled(format!(" {}", clock(app.now)), bold(ACC)),
        ]),
    ];
    f.render_widget(Paragraph::new(logo), cols[0].inner(Margin::new(1, 0)));
    for (i, (label, v, style)) in tiles.into_iter().take(n).enumerate() {
        let mut lines = vec![Line::from(Span::styled(label, dim()))];
        lines.extend(big(&v, style));
        let area = cols[i + 1];
        f.render_widget(
            Paragraph::new(lines).block(
                Block::new()
                    .borders(ratatui::widgets::Borders::LEFT)
                    .border_style(dim()),
            ),
            area,
        );
    }
}

fn draw_graphs(f: &mut Frame, app: &App, area: Rect) {
    let narrow = area.width < 150;
    let [flow, fleet, ctx] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(if narrow { 32 } else { 36 }),
        Constraint::Length(if narrow { 30 } else { 40 }),
    ])
    .areas(area);

    // ── token flow: one braille line per session ──
    let names: HashMap<&str, &str> = app
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), project(&s.cwd)))
        .collect();
    let top: Vec<&(String, Vec<u64>)> = app.series.iter().take(4).collect();
    let data: Vec<Vec<(f64, f64)>> = top
        .iter()
        .map(|(_, v)| {
            v.iter()
                .enumerate()
                .map(|(i, &y)| (i as f64 - 59.0, y as f64))
                .collect()
        })
        .collect();
    let ymax = app
        .series
        .iter()
        .flat_map(|(_, v)| v.iter().copied())
        .max()
        .unwrap_or(0);
    let block = panel("TOKEN FLOW")
        .title(Line::from(Span::styled(" tok/min · last 60 min ", dim())).right_aligned());
    if ymax == 0 {
        f.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::raw(""),
                Line::from(Span::styled(
                    "· · ·  no tokens in the last hour  · · ·",
                    dim(),
                )),
            ])
            .alignment(Alignment::Center)
            .block(block),
            flow,
        );
    } else {
        let datasets: Vec<Dataset> = top
            .iter()
            .zip(&data)
            .map(|((sid, _), d)| {
                Dataset::default()
                    .name(names.get(sid.as_str()).copied().unwrap_or("?").to_string())
                    .marker(symbols::Marker::Braille)
                    .graph_type(GraphType::Line)
                    .style(Style::new().fg(scolor(sid)))
                    .data(d)
            })
            .collect();
        let chart = Chart::new(datasets)
            .block(block)
            .legend_position(Some(LegendPosition::TopLeft))
            .hidden_legend_constraints((Constraint::Percentage(60), Constraint::Percentage(60)))
            .x_axis(
                Axis::default()
                    .bounds([-59.0, 0.0])
                    .style(dim())
                    .labels(["-60m", "-30m", "now"]),
            )
            .y_axis(
                Axis::default()
                    .bounds([0.0, ymax as f64 * 1.1])
                    .style(dim())
                    .labels(["0".to_string(), human(ymax / 2), human(ymax)]),
            );
        f.render_widget(chart, flow);
    }

    // ── fleet: agents by status ──
    let all: Vec<&Agent> = app
        .sessions
        .iter()
        .filter(|s| app.show_all || !matches!(s.root.status, Status::Ended | Status::Stale))
        .flat_map(|s| s.root.walk())
        .filter(|a| a.kind != Kind::Internal)
        .collect();
    let count = |st: Status| all.iter().filter(|a| a.status == st).count() as u64;
    let bars: Vec<Bar> = [
        (Status::Running, "RUN"),
        (Status::Waiting, "WAIT"),
        (Status::Idle, "IDLE"),
        (Status::Done, "DONE"),
        (Status::Failed, "FAIL"),
    ]
    .into_iter()
    .map(|(st, l)| {
        let c = status_color(st);
        Bar::default()
            .value(count(st))
            .label(Line::from(l))
            .style(Style::new().fg(c))
            .value_style(
                Style::new()
                    .fg(Color::Black)
                    .bg(c)
                    .add_modifier(Modifier::BOLD),
            )
    })
    .collect();
    f.render_widget(
        BarChart::default()
            .block(panel("FLEET"))
            .data(BarGroup::default().bars(&bars))
            .bar_width(if narrow { 4 } else { 5 })
            .bar_gap(if narrow { 2 } else { 1 })
            .label_style(dim()),
        fleet,
    );

    // ── context per live session ──
    let block = panel("CONTEXT");
    let inner = block.inner(ctx);
    f.render_widget(block, ctx);
    let live: Vec<&Session> = app
        .sessions
        .iter()
        .filter(|s| !matches!(s.root.status, Status::Ended | Status::Stale))
        .take(inner.height as usize / 2)
        .collect();
    let window = app.cfg.context_window.max(1);
    for (i, s) in live.iter().enumerate() {
        let r = (s.root.totals.context as f64 / window as f64).min(1.0);
        let color = match (r * 100.0) as u64 {
            0..=59 => Color::Green,
            60..=84 => Color::Yellow,
            _ => Color::Red,
        };
        let y = inner.y + i as u16 * 2;
        let label = Line::from(vec![
            Span::styled("● ", Style::new().fg(scolor(&s.id))),
            Span::styled(
                format!(
                    "{:<w$.w$}",
                    project(&s.cwd),
                    w = (inner.width as usize).saturating_sub(16).min(18)
                ),
                Style::new().add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{:>4.0}%", r * 100.0), Style::new().fg(color)),
            Span::styled(format!("  {}", human(s.root.totals.context)), dim()),
        ]);
        f.render_widget(Paragraph::new(label), Rect::new(inner.x, y, inner.width, 1));
        f.render_widget(
            LineGauge::default()
                .ratio(r)
                .label("")
                .filled_style(Style::new().fg(color))
                .unfilled_style(dim())
                .filled_symbol("━")
                .unfilled_symbol("─"),
            Rect::new(inner.x + 2, y + 1, inner.width.saturating_sub(3), 1),
        );
    }
    if live.is_empty() {
        f.render_widget(
            Paragraph::new(Span::styled("no live sessions", dim())).alignment(Alignment::Center),
            inner,
        );
    }
}

fn lane(app: &App, r: &Row, w: usize) -> Line<'static> {
    const LEVELS: [char; 4] = ['▂', '▄', '▆', '█'];
    let a = &r.agent;
    let color = if r.master {
        scolor(&app.sessions[r.session].id)
    } else {
        ACC2
    };
    let counts = app.activity.get(&r.key).copied().unwrap_or([0; LANE]);
    let start = app.now - LANE as i64 * BUCKET_MS;
    let end = match a.status {
        Status::Stale => a.last,
        _ => a.ended.unwrap_or(app.now),
    };
    let waiting = (a.status == Status::Waiting)
        .then(|| app.wait_since.get(&r.key).copied())
        .flatten();
    let spans: Vec<Span> = (LANE - w.min(LANE)..LANE)
        .map(|i| {
            let b0 = start + i as i64 * BUCKET_MS;
            let b1 = b0 + BUCKET_MS;
            let alive = a.started < b1 && end >= b0;
            if let Some(w) = waiting {
                if b1 > w && alive {
                    return Span::styled("▒", Style::new().fg(Color::Yellow));
                }
            }
            match counts[i] {
                0 if alive => Span::styled("·", Style::new().fg(color).add_modifier(Modifier::DIM)),
                0 => Span::raw(" "),
                c => Span::styled(
                    LEVELS[(c as usize - 1).min(3)].to_string(),
                    Style::new().fg(color),
                ),
            }
        })
        .collect();
    Line::from(spans)
}

fn draw_table(f: &mut Frame, app: &mut App, area: Rect) {
    let max_tok = app.rows.iter().map(|r| r.totals.total()).max().unwrap_or(0);
    let narrow = area.width < 150;
    let bar_w = if narrow { 6 } else { 10 };
    let lane_w = if narrow { 18 } else { LANE };
    let rows: Vec<TRow> = app
        .rows
        .iter()
        .map(|r| {
            let a = &r.agent;
            let s = &app.sessions[r.session];
            let sc = scolor(&s.id);
            let mut name = vec![Span::styled(
                r.prefix.clone(),
                Style::new().fg(sc).add_modifier(Modifier::DIM),
            )];
            if r.master {
                name.push(Span::styled("◆ ", Style::new().fg(sc)));
                name.push(Span::styled(project(&s.cwd).to_string(), bold(sc)));
                if app.blocked.contains(&s.id) {
                    name.push(Span::styled(" ⊘", bold(Color::Red)));
                }
            } else if a.kind == Kind::Internal {
                name.push(Span::styled("◌ internal", dim()));
            } else {
                name.push(Span::styled(
                    if a.background { "⧗ " } else { "◇ " },
                    Style::new().fg(ACC2),
                ));
                name.push(Span::styled(a.description.clone(), Style::new()));
                name.push(Span::styled(
                    format!(" {}", a.agent_type),
                    Style::new().fg(ACC2).add_modifier(Modifier::DIM),
                ));
            }
            let mut status = vec![pill(a.status)];
            if r.master && r.running > 0 {
                status.push(Span::styled(format!(" +{}", r.running), bold(Color::Green)));
            }
            let rel = a.doing.replace(&format!("{}/", s.cwd), "");
            let doing = if a.doing.is_empty() {
                Span::styled(
                    if a.status == Status::Running {
                        "thinking…"
                    } else {
                        ""
                    },
                    dim(),
                )
            } else if a.status == Status::Waiting {
                Span::styled(rel, bold(Color::Yellow))
            } else {
                Span::styled(rel, dim())
            };
            let t = r.totals.total();
            let tokens = Line::from(vec![
                Span::styled(
                    hbar(t, max_tok, bar_w),
                    Style::new().fg(if r.master { sc } else { ACC2 }),
                ),
                Span::styled(
                    format!("{:>7}", if t == 0 { "·".into() } else { human(t) }),
                    Style::new().add_modifier(Modifier::BOLD),
                ),
            ]);
            let el = elapsed(
                a.ended.unwrap_or(if a.status == Status::Stale {
                    a.last
                } else {
                    app.now
                }) - a.started,
            );
            let mut row = TRow::new(vec![
                Cell::from(Line::from(name)),
                Cell::from(Line::from(status)),
                Cell::from(lane(app, r, lane_w)),
                Cell::from(tokens),
                Cell::from(ctx_gauge(a.totals.context, app.cfg.context_window)),
                Cell::from(Line::from(Span::styled(el, dim())).right_aligned()),
                Cell::from(doing),
            ]);
            if matches!(a.status, Status::Ended | Status::Stale) {
                row = row.style(dim());
            }
            row
        })
        .collect();
    let header = TRow::new(vec![
        Cell::from("AGENT"),
        Cell::from("STATUS"),
        Cell::from(Line::from(vec![
            Span::raw("ACTIVITY "),
            Span::styled(if narrow { "‹6m" } else { "‹10m" }, dim()),
        ])),
        Cell::from(Line::from("TOKENS").right_aligned()),
        Cell::from(Line::from("CONTEXT").right_aligned()),
        Cell::from(Line::from("⏱").right_aligned()),
        Cell::from("NOW"),
    ])
    .style(bold(ACC));
    let name_w = app
        .rows
        .iter()
        .map(|r| {
            let s = &app.sessions[r.session];
            let n = if r.master {
                project(&s.cwd).chars().count() + 4
            } else {
                r.agent.description.chars().count() + r.agent.agent_type.chars().count() + 3
            };
            r.prefix.chars().count() + n
        })
        .max()
        .unwrap_or(20)
        .clamp(20, 52) as u16;
    let widths = [
        Constraint::Length(name_w),
        Constraint::Length(11),
        Constraint::Length(lane_w as u16),
        Constraint::Length(bar_w as u16 + 7),
        Constraint::Length(9),
        Constraint::Length(6),
        Constraint::Fill(2),
    ];
    let shown = app.rows.iter().filter(|r| r.master).count();
    let hidden = app.sessions.len() - shown;
    let right = format!(
        " {shown} sessions{}{} ",
        if hidden > 0 {
            format!(" · {hidden} hidden (s)")
        } else {
            String::new()
        },
        if app.filter.is_empty() {
            String::new()
        } else {
            format!(" · filter “{}”", app.filter)
        }
    );
    let block = panel("AGENTS").title(Line::from(Span::styled(right, dim())).right_aligned());
    let empty = app.rows.is_empty();
    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .column_spacing(1)
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .highlight_symbol(Span::styled("▌", bold(ACC2)))
        .highlight_spacing(ratatui::widgets::HighlightSpacing::Always);
    f.render_stateful_widget(table, area, &mut app.table);
    if empty {
        let msg = if app.conn.is_none() {
            "◌  no data yet · `agentdash install`, then start Claude Code · or try `agentdash simulate`"
        } else {
            "◌  no active sessions · s shows ended/stale · / changes the filter"
        };
        f.render_widget(
            Paragraph::new(Span::styled(msg, dim())).alignment(Alignment::Center),
            area.inner(Margin::new(2, 3)),
        );
    }
}

fn log_kind_ok(kind: &str, e: &Event) -> bool {
    let spawn = crate::hook::is_spawn(e.tool.as_deref());
    match kind {
        "tools" => matches!(
            e.event.as_str(),
            "PreToolUse" | "PostToolUse" | "PostToolUseFailure"
        ),
        "agents" => matches!(e.event.as_str(), "SubagentStart" | "SubagentStop") || spawn,
        "waits" => matches!(e.event.as_str(), "PermissionRequest" | "Notification"),
        "errors" => {
            matches!(
                e.event.as_str(),
                "PostToolUseFailure" | "StopFailure" | "PermissionDenied"
            ) || e.extra.get("blocked").is_some()
        }
        "lifecycle" => matches!(
            e.event.as_str(),
            "SessionStart"
                | "SessionEnd"
                | "Stop"
                | "UserPromptSubmit"
                | "PreCompact"
                | "PostCompact"
        ),
        _ => true,
    }
}

fn glyph(e: &Event) -> (&'static str, Style) {
    let c = |c: Color| Style::new().fg(c);
    if e.extra.get("blocked").is_some() {
        return ("⊘", bold(Color::Red));
    }
    match e.event.as_str() {
        "PreToolUse" => ("▸", c(ACC)),
        "PostToolUse" => ("✓", c(Color::Green)),
        "PostToolUseFailure" | "StopFailure" | "PermissionDenied" => ("✖", bold(Color::Red)),
        "PermissionRequest" | "Notification" => ("⚠", bold(Color::Yellow)),
        "SubagentStart" => ("⇢", bold(ACC2)),
        "SubagentStop" => ("⇠", c(ACC2)),
        "PreCompact" | "PostCompact" => ("⟳", c(ACC2)),
        "SessionStart" => ("◆", bold(ACC)),
        "SessionEnd" => ("■", dim()),
        "UserPromptSubmit" => ("✎", Style::new().add_modifier(Modifier::BOLD)),
        "Stop" => ("◌", c(Color::Blue)),
        _ => ("·", dim()),
    }
}

fn event_text(e: &Event) -> String {
    if let Some(b) = e.extra["blocked"].as_str() {
        return format!("spawn blocked: {b}");
    }
    match e.event.as_str() {
        "UserPromptSubmit" => {
            if let Some(ns) = e.extra["notifications"].as_array() {
                ns.iter()
                    .map(|n| {
                        format!(
                            "task {} {}",
                            short(n["task_id"].as_str().unwrap_or("?")),
                            n["status"].as_str().unwrap_or("?")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            } else {
                e.extra["prompt"]
                    .as_str()
                    .map_or_else(|| "prompt".into(), |p| format!("“{p}”"))
            }
        }
        "PostToolUseFailure" => format!(
            "{} {}",
            e.tool.as_deref().unwrap_or(""),
            e.extra["error"].as_str().unwrap_or("")
        ),
        "Notification" => e.extra["message"].as_str().unwrap_or("").to_string(),
        "SubagentStart" => "started".into(),
        "SubagentStop" => "finished".into(),
        "Stop" => "turn done".into(),
        "SessionStart" => format!("session {}", e.label.as_deref().unwrap_or("start")),
        "SessionEnd" => format!("session ended ({})", e.label.as_deref().unwrap_or("?")),
        "PreCompact" => "compacting…".into(),
        "PostCompact" => "compacted".into(),
        _ => {
            let t = e.tool.as_deref().unwrap_or("");
            let l = e.label.as_deref().unwrap_or("");
            format!("{t} {l}").trim().to_string()
        }
    }
}

fn draw_log(f: &mut Frame, app: &App, area: Rect) {
    let kind = LOG_KINDS[app.log_kind];
    let sel = app.selected_session().map(|s| s.id.clone());
    let cwds: HashMap<&str, String> = app
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), format!("{}/", s.cwd)))
        .collect();
    let projects: HashMap<&str, &str> = app
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), project(&s.cwd)))
        .collect();
    let fl = app.filter.to_lowercase();
    let h = area.height.saturating_sub(2) as usize;
    let mut lines: Vec<Line> = app
        .events
        .iter()
        .rev()
        .filter(|e| e.event != "PostToolUse" || kind != "all") // ✓ lines halve the signal
        .filter(|e| log_kind_ok(kind, e))
        .filter(|e| !app.log_session_only || Some(&e.session_id) == sel.as_ref())
        .filter(|e| {
            fl.is_empty()
                || e.event.to_lowercase().contains(&fl)
                || projects
                    .get(e.session_id.as_str())
                    .is_some_and(|p| p.to_lowercase().contains(&fl))
        })
        .take(h)
        .map(|e| {
            let (g, gs) = glyph(e);
            let who = match (&e.agent_id, e.agent_type.as_deref()) {
                (Some(_), Some(t)) if !t.is_empty() => {
                    Span::styled(format!("{t:<15.15} "), Style::new().fg(ACC2))
                }
                (Some(_), _) => Span::styled(format!("{:<15} ", "internal"), dim()),
                _ => Span::styled(format!("{:<15} ", "main"), dim()),
            };
            let text = cwds
                .get(e.session_id.as_str())
                .map_or_else(|| event_text(e), |c| event_text(e).replace(c.as_str(), ""));
            Line::from(vec![
                Span::styled(format!("{} ", clock(e.ts)), dim()),
                Span::styled("● ", Style::new().fg(scolor(&e.session_id))),
                Span::styled(format!("{g} "), gs),
                who,
                Span::raw(text),
            ])
        })
        .collect();
    lines.reverse();
    let mut right = String::from(" ");
    if app.log_session_only {
        right += "selected session · ";
    }
    if kind != "all" {
        right += &format!("{kind} · ");
    }
    right += "f kind · t scope · l hide ";
    let block = panel("STREAM").title(Line::from(Span::styled(right, dim())).right_aligned());
    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    if app.editing {
        let l = Line::from(vec![
            Span::styled(
                " / FILTER ",
                Style::new()
                    .fg(Color::Black)
                    .bg(ACC)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(" {}", app.filter)),
            Span::styled("█", Style::new().fg(ACC)),
            Span::styled("   enter apply · esc clear", dim()),
        ]);
        f.render_widget(Paragraph::new(l), area);
        return;
    }
    if let Some((msg, at)) = &app.toast {
        if app.now - at < 5_000 {
            let l = Line::from(vec![
                Span::styled(" ◈ ", Style::new().fg(Color::Black).bg(ACC2)),
                Span::styled(format!(" {msg}"), bold(ACC2)),
            ]);
            f.render_widget(Paragraph::new(l), area);
            return;
        }
    }
    let keys = [
        ("⏎", "detail"),
        ("/", "filter"),
        ("s", "all"),
        ("b", "block spawns"),
        ("e", "export"),
        ("?", "help"),
        ("q", "quit"),
    ];
    let mut spans = vec![];
    for (k, d) in keys {
        spans.push(Span::styled(
            format!(" {k} "),
            Style::new()
                .fg(Color::Black)
                .bg(ACC)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(format!(" {d}  "), dim()));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn popup(area: Rect, pw: u16, ph: u16) -> Rect {
    let w = area.width * pw / 100;
    let h = area.height * ph / 100;
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

fn kv(k: &str, v: impl Into<String>) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{k:>14}  "), Style::new().fg(ACC)),
        Span::raw(v.into()),
    ])
}

/// Stacked composition bar: in, out, cache read, cache write.
fn composition(t: &Totals, width: usize) -> Line<'static> {
    let parts = [
        (t.input, Color::Green, "in"),
        (t.output, ACC2, "out"),
        (t.cache_read, ACC, "cache r"),
        (t.cache_write, Color::Blue, "cache w"),
    ];
    let total = t.total().max(1);
    let mut spans = vec![Span::raw(format!("{:>16}", ""))];
    let mut used = 0;
    for (i, (v, c, _)) in parts.iter().enumerate() {
        let mut w = (*v as f64 / total as f64 * width as f64).round() as usize;
        if i == parts.len() - 1 {
            w = width.saturating_sub(used);
        }
        let w = w.min(width - used);
        used += w;
        spans.push(Span::styled("█".repeat(w), Style::new().fg(*c)));
    }
    spans.push(Span::raw("  "));
    for (v, c, l) in parts {
        spans.push(Span::styled("■ ", Style::new().fg(c)));
        spans.push(Span::styled(format!("{l} {}  ", human(v)), dim()));
    }
    Line::from(spans)
}

fn draw_detail(f: &mut Frame, app: &App) {
    let Some(r) = app.selected_row() else {
        return;
    };
    let s = &app.sessions[r.session];
    let a = &r.agent;
    let mut l: Vec<Line> = vec![];
    let head = if r.master {
        format!("◆ {} · main agent", project(&s.cwd))
    } else {
        format!("◇ {} · {}", a.agent_type, a.description)
    };
    l.push(Line::from(vec![
        Span::styled(head, bold(ACC2)),
        Span::raw("  "),
        pill(a.status),
    ]));
    l.push(Line::raw(""));
    let t = &r.totals;
    l.push(composition(t, 40));
    l.push(kv(
        "total",
        format!(
            "{}   {} API turns · {} tool calls · {} compactions · est. {}",
            human(t.total()),
            t.turns,
            t.tools,
            t.compactions,
            r.cost
                .map_or_else(|| "— (no prices)".into(), |c| format!("${c:.4}"))
        ),
    ));
    let window = app.cfg.context_window.max(1);
    let pct = a.totals.context * 100 / window;
    l.push(Line::from(vec![
        Span::styled(format!("{:>14}  ", "context now"), Style::new().fg(ACC)),
        Span::styled(
            hbar(a.totals.context, window, 40),
            Style::new().fg(if pct < 60 {
                Color::Green
            } else if pct < 85 {
                Color::Yellow
            } else {
                Color::Red
            }),
        ),
        Span::raw(format!("  {pct}% of {}", human(window))),
    ]));
    if r.master {
        let own = &s.root.totals;
        l.push(kv(
            "main / subs",
            format!(
                "{} main · {} subagents",
                human(own.total()),
                human(t.total().saturating_sub(own.total()))
            ),
        ));
    } else if let Some(rep) = a.reported.tokens {
        l.push(kv(
            "reported",
            format!(
                "{} (task-notification: final-turn context) vs {} cumulative from transcript",
                human(rep),
                human(t.total())
            ),
        ));
    }
    l.push(Line::raw(""));
    l.push(kv("session", s.id.clone()));
    if !r.master {
        l.push(kv("agent id", a.id.clone()));
        l.push(kv(
            "tool_use_id",
            a.tool_use_id.clone().unwrap_or_else(|| "—".into()),
        ));
        l.push(kv(
            "linked by",
            if a.linked_by.is_empty() {
                "— (no Agent call seen)"
            } else {
                a.linked_by
            },
        ));
    }
    l.push(kv(
        "model",
        if t.model.is_empty() {
            s.model.clone()
        } else {
            t.model.clone()
        },
    ));
    l.push(kv("cwd", s.cwd.clone()));
    l.push(kv(
        "transcript",
        a.transcript.clone().unwrap_or_else(|| "—".into()),
    ));
    if let Some(p) = &a.prompt {
        l.push(kv("prompt", p.clone()));
    }
    if app.blocked.contains(&s.id) {
        l.push(kv(
            "spawn control",
            "⊘ new subagents blocked from dashboard (b)",
        ));
    }
    if a.blocked_spawns > 0 {
        l.push(kv("blocked spawns", a.blocked_spawns.to_string()));
    }
    l.push(Line::raw(""));
    l.push(Line::from(Span::styled("  ◢ TIMELINE", bold(ACC2))));
    let mine: Vec<&Event> = app
        .events
        .iter()
        .filter(|e| e.session_id == s.id)
        .filter(|e| {
            if r.master {
                e.agent_id.is_none()
            } else {
                e.agent_id.as_deref() == Some(a.id.as_str())
                    || (a.tool_use_id.is_some() && e.tool_use_id == a.tool_use_id)
            }
        })
        .collect();
    let area = popup(f.area(), 88, 86);
    let room = (area.height as usize).saturating_sub(l.len() + 2);
    let cwd = format!("{}/", s.cwd);
    for e in mine.iter().skip(mine.len().saturating_sub(room)) {
        let (g, gs) = glyph(e);
        l.push(Line::from(vec![
            Span::styled(format!("{:>14}  ", clock(e.ts)), dim()),
            Span::styled(format!("{g} {:<18} ", e.event), gs),
            Span::raw(event_text(e).replace(&cwd, "")),
        ]));
    }
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(l).wrap(Wrap { trim: false }).block(
            panel("DETAIL").title(Line::from(Span::styled(" esc close ", dim())).right_aligned()),
        ),
        area,
    );
}

fn draw_help(f: &mut Frame) {
    let area = popup(f.area(), 64, 84);
    let h = |t: &'static str| Line::from(Span::styled(t, bold(ACC2)));
    let mut l = vec![h("  ◢ KEYS")];
    for (k, d) in [
        ("q / esc", "quit (or close popup)"),
        ("↑ ↓ j k", "move · PgUp PgDn · g G top/bottom"),
        ("enter", "details: exact tokens, ids, prompt, timeline"),
        ("/", "filter sessions, agents and the stream"),
        ("s", "show / hide ended and stale sessions"),
        ("l", "show / hide the event stream"),
        (
            "f  t",
            "stream kind (all, tools, agents, waits, errors, lifecycle) · scope",
        ),
        ("p", "pause / resume refresh"),
        (
            "e",
            "export selected session to ~/.claude/agentdash/exports",
        ),
        ("b", "block / allow new subagents for the selected session"),
    ] {
        l.push(kv(k, d));
    }
    l.push(Line::raw(""));
    l.push(h("  ◢ STATUS"));
    for (st, d) in [
        (Status::Running, "working (tool call or thinking)"),
        (
            Status::Idle,
            "turn finished (Stop); +N = subagents still running",
        ),
        (Status::Waiting, "needs you: permission prompt or input"),
        (Status::Compacting, "context compaction in progress"),
        (Status::Done, "subagent finished (SubagentStop)"),
        (Status::Failed, "launch failed, API error, or failed task"),
        (Status::Ended, "session ended (SessionEnd)"),
        (
            Status::Stale,
            "no events for stale_minutes and no SessionEnd",
        ),
    ] {
        l.push(Line::from(vec![
            Span::raw("  "),
            pill(st),
            Span::raw(format!("  {d}")),
        ]));
    }
    l.push(Line::raw(""));
    l.push(h("  ◢ READING THE ROWS"));
    l.push(kv(
        "activity",
        "last 10 min, 20 s per cell: · alive  ▂▄▆█ tool calls  ▒ waiting on you",
    ));
    l.push(kv(
        "tokens",
        "bar scaled to the busiest row; main row = whole session",
    ));
    l.push(kv("context", "▰ = 20% of context_window (config.toml)"));
    l.push(kv("◇ ⧗", "subagent · background subagent"));
    l.push(kv(
        "stream",
        "▸ tool  ✖ failed  ⚠ needs you  ⇢⇠ subagent start/stop  ⟳ compact  ✎ prompt",
    ));
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(l).block(panel("HELP")), area);
}

pub fn run(db_path: PathBuf, cfg: Config) -> Result<()> {
    if !db_path.exists() {
        let _ = db::open_rw(&db_path);
    }
    let mut app = App::new(db_path, cfg);
    let mut term = ratatui::init();
    let res = (|| -> Result<()> {
        let mut last: Option<Instant> = None;
        loop {
            if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(1000)) {
                app.refresh(now_ms());
                last = Some(Instant::now());
            }
            term.draw(|f| draw(f, &mut app))?;
            if event::poll(Duration::from_millis(200))? {
                match event::read()? {
                    CEvent::Key(k) if k.kind == KeyEventKind::Press => {
                        if app.key(k) {
                            break;
                        }
                        app.now = now_ms();
                    }
                    _ => {} // resize: next draw picks up the new size
                }
            }
        }
        Ok(())
    })();
    ratatui::restore();
    res
}
