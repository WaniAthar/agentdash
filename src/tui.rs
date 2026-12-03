//! The dashboard. Reads the DB read-only, polls by last event id, tails transcripts.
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
    Block, BorderType, Cell, Clear, Paragraph, Row as TRow, Sparkline, Table, TableState, Wrap,
};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// ponytail: loads sessions active in the last 24h and keeps their events in memory; add
// eviction if a dashboard left open for days gets heavy.
const WINDOW_MS: i64 = 24 * 3600 * 1000;
const LOG_KINDS: [&str; 6] = ["all", "tools", "agents", "waits", "errors", "lifecycle"];

const ACC: Color = Color::Cyan;
const ACC2: Color = Color::Magenta;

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
    pub filter: String,
    pub editing: bool,
    pub log_session_only: bool,
    pub log_kind: usize,
    pub toast: Option<(String, i64)>,
    pub now: i64,
    pub spark: Vec<u64>,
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
            filter: String::new(),
            editing: false,
            log_session_only: false,
            log_kind: 0,
            toast: None,
            now: 0,
            spark: vec![],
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
        let mut spark = vec![0u64; 60];
        let (mut hour, mut today, mut cost) = (0u64, 0u64, None::<f64>);
        for t in self.tails.values() {
            for (&m, b) in t.minutes.range(mid_min.min(now_min - 59)..) {
                let sum: u64 = b.iter().sum();
                if m > now_min - 60 && m <= now_min {
                    hour += sum;
                    spark[(59 - (now_min - m)) as usize] += sum;
                }
                if m >= mid_min {
                    today += sum;
                    if let Some(c) = self.cfg.cost_of(&t.totals.model, *b) {
                        *cost.get_or_insert(0.0) += c;
                    }
                }
            }
        }
        self.spark = spark;
        self.tok_hour = hour;
        self.tok_today = today;
        self.cost_today = cost;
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
            KeyCode::Char('p') => {
                self.paused = !self.paused;
                self.say(if self.paused {
                    "refresh paused"
                } else {
                    "refresh resumed"
                });
            }
            KeyCode::Char('f') => self.log_kind = (self.log_kind + 1) % LOG_KINDS.len(),
            KeyCode::Char('t') => self.log_session_only = !self.log_session_only,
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
            prefix: format!("{indent}{}", if last { "└─ " } else { "├─ " }),
            master: false,
            running: 0,
            totals: a.totals.clone(),
            cost: cfg.cost(&a.totals),
            agent: c,
        });
        let next = format!("{indent}{}", if last { "   " } else { "│  " });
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

fn model_short(m: &str) -> String {
    m.strip_prefix("claude-").unwrap_or(m).to_string()
}

fn dim() -> Style {
    Style::new().add_modifier(Modifier::DIM)
}

/// Status as text + glyph; color is extra, never the only signal.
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
        Status::Idle => Span::styled(
            " ◌ IDLE ",
            Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD),
        ),
        Status::Done => Span::styled(" ✔ DONE ", Style::new().fg(ACC)),
        Status::Ended => Span::styled(" ■ END  ", dim()),
        Status::Stale => Span::styled(" ☠ STALE", dim().add_modifier(Modifier::ITALIC)),
    }
}

fn ctx_bar(ctx: u64, window: u64) -> Line<'static> {
    if ctx == 0 || window == 0 {
        return Line::from(Span::styled("·····  —", dim())).right_aligned();
    }
    let pct = (ctx * 100 / window).min(999);
    let filled = ((pct + 10) / 20).min(5) as usize;
    let color = match pct {
        0..=59 => Color::Green,
        60..=84 => Color::Yellow,
        _ => Color::Red,
    };
    Line::from(vec![
        Span::styled("▰".repeat(filled), Style::new().fg(color)),
        Span::styled("▱".repeat(5 - filled), dim()),
        Span::raw(format!("{pct:>4}%")),
    ])
    .right_aligned()
}

fn num(n: u64) -> Cell<'static> {
    if n == 0 {
        Cell::from(Line::from(Span::styled("—", dim())).right_aligned())
    } else {
        Cell::from(Line::from(human(n)).right_aligned())
    }
}

fn panel<'a>(title: &'a str) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACC).add_modifier(Modifier::DIM))
        .title(Line::from(vec![
            Span::styled("⟦ ", Style::new().fg(ACC)),
            Span::styled(title, Style::new().fg(ACC2).add_modifier(Modifier::BOLD)),
            Span::styled(" ⟧", Style::new().fg(ACC)),
        ]))
}

// ── drawing ──────────────────────────────────────────────────────────────────────────────

pub fn draw(f: &mut Frame, app: &mut App) {
    let [head, body, log, foot] = Layout::vertical([
        Constraint::Length(4),
        Constraint::Min(6),
        Constraint::Length(10),
        Constraint::Length(1),
    ])
    .areas(f.area());
    draw_header(f, app, head);
    draw_table(f, app, body);
    draw_log(f, app, log);
    draw_footer(f, app, foot);
    if app.detail {
        draw_detail(f, app);
    }
    if app.help {
        draw_help(f);
    }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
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
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACC))
        .title(Line::from(vec![
            Span::styled("◢◤ ", Style::new().fg(ACC2)),
            Span::styled(
                "A G E N T D A S H",
                Style::new().fg(ACC).add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ◥◣", Style::new().fg(ACC2)),
            Span::styled("  claude code agent telemetry ", dim()),
        ]))
        .title(
            Line::from(vec![
                Span::styled(
                    format!(" {} ", clock(app.now)),
                    Style::new().fg(ACC).add_modifier(Modifier::BOLD),
                ),
                live,
                Span::raw(" "),
            ])
            .right_aligned(),
        );
    let inner = block.inner(area);
    f.render_widget(block, area);
    let spark_w = inner.width.saturating_sub(84).min(68);
    let [stats, spark] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(spark_w)]).areas(inner);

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
    let k = |t: &'static str| Span::styled(t, Style::new().fg(ACC).add_modifier(Modifier::BOLD));
    let v = |t: String| Span::styled(t, Style::new().add_modifier(Modifier::BOLD));
    let sep = || Span::styled("  │  ", dim());
    let cost = app
        .cost_today
        .map_or_else(|| "— (no prices)".into(), |c| format!("${c:.2}"));
    let l1 = Line::from(vec![
        k("⬢ SESSIONS "),
        v(active.to_string()),
        Span::styled(" active", dim()),
        sep(),
        k("⬡ SUBAGENTS "),
        v(running.to_string()),
        Span::styled(" running", dim()),
        sep(),
        k("⚠ WAITING "),
        Span::styled(
            waiting.to_string(),
            if waiting > 0 {
                Style::new()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::new().add_modifier(Modifier::BOLD)
            },
        ),
    ]);
    let l2 = Line::from(vec![
        k("↯ TOKENS "),
        Span::styled("1h ", dim()),
        v(human(app.tok_hour)),
        Span::styled("  today ", dim()),
        v(human(app.tok_today)),
        sep(),
        k("¤ EST. COST "),
        Span::styled("today ", dim()),
        v(cost),
    ]);
    f.render_widget(Paragraph::new(vec![l1, l2]), stats);
    if spark_w < 16 {
        return;
    }
    let [label, bars] =
        Layout::horizontal([Constraint::Length(8), Constraint::Fill(1)]).areas(spark);
    f.render_widget(
        Paragraph::new(vec![
            Line::from(Span::styled("tok/min", Style::new().fg(ACC2))),
            Line::from(Span::styled("60m ▸", dim())),
        ]),
        label,
    );
    f.render_widget(
        Sparkline::default()
            .data(app.spark[app.spark.len().saturating_sub(bars.width as usize)..].to_vec())
            .style(Style::new().fg(ACC2))
            .absent_value_symbol(symbols::shade::LIGHT.chars().next().unwrap_or('·'))
            .absent_value_style(dim()),
        bars,
    );
}

fn draw_table(f: &mut Frame, app: &mut App, area: Rect) {
    let wide = area.width >= 150;
    let mut heads = vec!["AGENT", "STATUS", "MODEL", "DOING NOW", "TOOLS", "ELAPSED"];
    if wide {
        heads.extend(["IN", "OUT", "CACHE R", "CACHE W"]);
    }
    heads.extend(["TOTAL", "CONTEXT", "EST.$"]);
    let numeric = |h: &str| !matches!(h, "AGENT" | "STATUS" | "MODEL" | "DOING NOW");
    let header = TRow::new(heads.iter().map(|h| {
        let l = Line::from(*h);
        Cell::from(if numeric(h) { l.right_aligned() } else { l })
    }))
    .style(Style::new().fg(ACC).add_modifier(Modifier::BOLD))
    .bottom_margin(0);

    let rows: Vec<TRow> = app
        .rows
        .iter()
        .map(|r| {
            let a = &r.agent;
            let s = &app.sessions[r.session];
            let mut name = vec![Span::styled(
                r.prefix.clone(),
                Style::new().fg(ACC).add_modifier(Modifier::DIM),
            )];
            if r.master {
                name.push(Span::styled("◆ ", Style::new().fg(ACC)));
                name.push(Span::styled(
                    project(&s.cwd).to_string(),
                    Style::new().fg(ACC).add_modifier(Modifier::BOLD),
                ));
                name.push(Span::styled(format!(" {}", short(&s.id)), dim()));
                if app.blocked.contains(&s.id) {
                    name.push(Span::styled(
                        " ⊘spawn",
                        Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
                    ));
                }
            } else if a.kind == Kind::Internal {
                name.push(Span::styled("◌ internal", dim()));
            } else {
                name.push(Span::styled("◇ ", Style::new().fg(ACC2)));
                name.push(Span::styled(
                    a.agent_type.clone(),
                    Style::new().fg(ACC2).add_modifier(Modifier::BOLD),
                ));
                if a.background {
                    name.push(Span::styled(" ⧗bg", dim()));
                }
                name.push(Span::raw(format!(" {}", a.description)));
            }
            let mut status = vec![pill(a.status)];
            if r.master && r.running > 0 {
                status.push(Span::styled(
                    format!(" +{}", r.running),
                    Style::new().fg(Color::Green).add_modifier(Modifier::BOLD),
                ));
            }
            let rel = a.doing.replace(&format!("{}/", s.cwd), "");
            let doing = if a.doing.is_empty() {
                Span::styled(
                    if a.status == Status::Running {
                        "thinking…"
                    } else {
                        "—"
                    },
                    dim(),
                )
            } else if a.status == Status::Waiting {
                Span::styled(
                    rel,
                    Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD),
                )
            } else {
                Span::raw(rel)
            };
            let t = &r.totals;
            let model = if t.model.is_empty() {
                s.model.clone()
            } else {
                t.model.clone()
            };
            let mut cells = vec![
                Cell::from(Line::from(name)),
                Cell::from(Line::from(status)),
                Cell::from(Span::styled(model_short(&model), dim())),
                Cell::from(doing),
                num(a.tools.max(a.totals.tools)),
                Cell::from(
                    Line::from(elapsed(
                        a.ended.unwrap_or(if a.status == Status::Stale {
                            a.last
                        } else {
                            app.now
                        }) - a.started,
                    ))
                    .right_aligned(),
                ),
            ];
            if wide {
                cells.extend([
                    num(t.input),
                    num(t.output),
                    num(t.cache_read),
                    num(t.cache_write),
                ]);
            }
            cells.push(Cell::from(
                Line::from(Span::styled(
                    if t.total() == 0 {
                        "—".into()
                    } else {
                        human(t.total())
                    },
                    Style::new().add_modifier(Modifier::BOLD),
                ))
                .right_aligned(),
            ));
            cells.push(Cell::from(ctx_bar(
                a.totals.context,
                app.cfg.context_window,
            )));
            cells.push(Cell::from(
                Line::from(r.cost.map_or_else(|| "—".into(), |c| format!("${c:.2}")))
                    .right_aligned(),
            ));
            let mut row = TRow::new(cells);
            if r.master {
                row = row.style(Style::new().add_modifier(Modifier::BOLD));
            }
            if matches!(a.status, Status::Ended | Status::Stale) {
                row = row.style(dim());
            }
            row
        })
        .collect();

    let mut widths = vec![
        Constraint::Fill(3),
        Constraint::Length(11),
        Constraint::Length(10),
        Constraint::Fill(2),
        Constraint::Length(5),
        Constraint::Length(7),
    ];
    if wide {
        widths.extend([
            Constraint::Length(6),
            Constraint::Length(6),
            Constraint::Length(7),
            Constraint::Length(7),
        ]);
    }
    widths.extend([
        Constraint::Length(7),
        Constraint::Length(11),
        Constraint::Length(7),
    ]);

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
        .row_highlight_style(Style::new().bg(Color::DarkGray).fg(Color::White))
        .highlight_symbol(Span::styled(
            "▌",
            Style::new().fg(ACC2).add_modifier(Modifier::BOLD),
        ))
        .highlight_spacing(ratatui::widgets::HighlightSpacing::Always);
    f.render_stateful_widget(table, area, &mut app.table);
    if empty {
        let msg = if app.conn.is_none() {
            "no data yet · run `agentdash install`, then start Claude Code (or try `agentdash simulate`)"
        } else {
            "no active sessions · press s to show ended/stale, / to change the filter"
        };
        let inner = area.inner(Margin::new(2, 3));
        f.render_widget(
            Paragraph::new(Span::styled(msg, dim())).alignment(Alignment::Center),
            inner,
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
        return ("⊘", c(Color::Red).add_modifier(Modifier::BOLD));
    }
    match e.event.as_str() {
        "PreToolUse" => ("▸", c(ACC)),
        "PostToolUse" => ("✓", c(Color::Green)),
        "PostToolUseFailure" | "StopFailure" | "PermissionDenied" => {
            ("✖", c(Color::Red).add_modifier(Modifier::BOLD))
        }
        "PermissionRequest" | "Notification" => {
            ("⚠", c(Color::Yellow).add_modifier(Modifier::BOLD))
        }
        "SubagentStart" => ("⇢", c(ACC2).add_modifier(Modifier::BOLD)),
        "SubagentStop" => ("⇠", c(ACC2)),
        "PreCompact" | "PostCompact" => ("⟳", c(ACC2)),
        "SessionStart" => ("◆", c(ACC).add_modifier(Modifier::BOLD)),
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
                            "task {} {} ({} tok final ctx)",
                            short(n["task_id"].as_str().unwrap_or("?")),
                            n["status"].as_str().unwrap_or("?"),
                            n["subagent_tokens"].as_u64().map_or("?".into(), human)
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
        "Notification" => format!(
            "{} {}",
            e.label.as_deref().unwrap_or(""),
            e.extra["message"].as_str().unwrap_or("")
        ),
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
    let projects: HashMap<&str, &str> = app
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), project(&s.cwd)))
        .collect();
    let cwds: HashMap<&str, String> = app
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), format!("{}/", s.cwd)))
        .collect();
    let fl = app.filter.to_lowercase();
    let h = area.height.saturating_sub(2) as usize;
    let mut lines: Vec<Line> = app
        .events
        .iter()
        .rev()
        .filter(|e| log_kind_ok(kind, e))
        .filter(|e| !app.log_session_only || Some(&e.session_id) == sel.as_ref())
        .filter(|e| {
            fl.is_empty()
                || e.event.to_lowercase().contains(&fl)
                || projects
                    .get(e.session_id.as_str())
                    .is_some_and(|p| p.to_lowercase().contains(&fl))
                || e.session_id.starts_with(&fl)
        })
        .take(h)
        .map(|e| {
            let (g, gs) = glyph(e);
            let who = match (&e.agent_id, e.agent_type.as_deref()) {
                (Some(id), Some(t)) if !t.is_empty() => format!("{t}·{}", &id[..id.len().min(4)]),
                (Some(_), _) => "internal".into(),
                _ => "main".into(),
            };
            Line::from(vec![
                Span::styled(format!("{} ", clock(e.ts)), dim()),
                Span::styled(
                    format!(
                        "{:<16.16} ",
                        projects.get(e.session_id.as_str()).copied().unwrap_or("?")
                    ),
                    Style::new().fg(ACC),
                ),
                Span::styled(format!("{g} "), gs),
                Span::styled(format!("{:<18.18} ", e.event), gs),
                Span::styled(format!("{who:<20.20} "), Style::new().fg(ACC2)),
                Span::raw(
                    cwds.get(e.session_id.as_str())
                        .map_or_else(|| event_text(e), |c| event_text(e).replace(c.as_str(), "")),
                ),
            ])
        })
        .collect();
    lines.reverse();
    let right = format!(
        " scope: {} (t) · kind: {} (f) ",
        if app.log_session_only {
            "selected session"
        } else {
            "all sessions"
        },
        kind
    );
    let block = panel("EVENT STREAM").title(Line::from(Span::styled(right, dim())).right_aligned());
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
            Span::styled("█", Style::new().fg(ACC).add_modifier(Modifier::SLOW_BLINK)),
            Span::styled("   enter apply · esc clear", dim()),
        ]);
        f.render_widget(Paragraph::new(l), area);
        return;
    }
    if let Some((msg, at)) = &app.toast {
        if app.now - at < 5_000 {
            let l = Line::from(vec![
                Span::styled(" ◈ ", Style::new().fg(Color::Black).bg(ACC2)),
                Span::styled(
                    format!(" {msg}"),
                    Style::new().fg(ACC2).add_modifier(Modifier::BOLD),
                ),
            ]);
            f.render_widget(Paragraph::new(l), area);
            return;
        }
    }
    let keys = [
        ("q", "quit"),
        ("↑↓", "move"),
        ("⏎", "detail"),
        ("/", "filter"),
        ("s", "ended/stale"),
        ("f", "log kind"),
        ("t", "log scope"),
        ("p", "pause"),
        ("e", "export"),
        ("b", "block spawns"),
        ("?", "help"),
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
        Span::styled(head, Style::new().fg(ACC2).add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        pill(a.status),
    ]));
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
        l.push(kv(
            "mode",
            if a.background {
                "background (run_in_background)"
            } else {
                "async (all Agent calls are async in 2.1.335)"
            },
        ));
    }
    l.push(kv("cwd", s.cwd.clone()));
    l.push(kv(
        "model",
        if r.totals.model.is_empty() {
            s.model.clone()
        } else {
            r.totals.model.clone()
        },
    ));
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
            "⊘ new subagents blocked from dashboard",
        ));
    }
    if a.blocked_spawns > 0 {
        l.push(kv("blocked spawns", a.blocked_spawns.to_string()));
    }
    l.push(Line::raw(""));
    let t = &r.totals;
    l.push(Line::from(Span::styled(
        if r.master {
            "  TOKENS · whole session (main + all subagent transcripts)"
        } else {
            "  TOKENS · this agent's transcript"
        },
        Style::new().fg(ACC2).add_modifier(Modifier::BOLD),
    )));
    l.push(kv(
        "in / out",
        format!("{} / {}", human(t.input), human(t.output)),
    ));
    l.push(kv(
        "cache r / w",
        format!("{} / {}", human(t.cache_read), human(t.cache_write)),
    ));
    l.push(kv(
        "total",
        format!(
            "{}   ({} API turns, {} tool calls, {} compactions)",
            human(t.total()),
            t.turns,
            t.tools,
            t.compactions
        ),
    ));
    l.push(kv(
        "context now",
        format!(
            "{} of {} ({}%)",
            human(a.totals.context),
            human(app.cfg.context_window),
            a.totals.context * 100 / app.cfg.context_window.max(1)
        ),
    ));
    l.push(kv(
        "est. cost",
        r.cost.map_or_else(
            || "— (add prices in config.toml)".into(),
            |c| format!("${c:.4} (estimate from your price table)"),
        ),
    ));
    if r.master {
        let own = &s.root.totals;
        l.push(kv(
            "main only",
            format!(
                "{} total · subagents {}",
                human(own.total()),
                human(t.total().saturating_sub(own.total()))
            ),
        ));
    } else if let Some(rep) = a.reported.tokens {
        let diff = if rep == t.total() {
            "same".to_string()
        } else {
            "differs: Claude Code reports the final-turn context size, the transcript sum is cumulative".to_string()
        };
        l.push(kv(
            "reported",
            format!(
                "{} tokens (task-notification) vs {} parsed · {diff}",
                human(rep),
                human(t.total())
            ),
        ));
        if let (Some(tu), Some(d)) = (a.reported.tool_uses, a.reported.duration_ms) {
            l.push(kv("", format!("{tu} tool uses · {}", elapsed(d as i64))));
        }
    }
    l.push(Line::raw(""));
    l.push(Line::from(Span::styled(
        "  TIMELINE",
        Style::new().fg(ACC2).add_modifier(Modifier::BOLD),
    )));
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
    let area = popup(f.area(), 86, 84);
    let room = (area.height as usize).saturating_sub(l.len() + 2);
    for e in mine.iter().skip(mine.len().saturating_sub(room)) {
        let (g, gs) = glyph(e);
        l.push(Line::from(vec![
            Span::styled(format!("{:>14}  ", clock(e.ts)), dim()),
            Span::styled(format!("{g} {:<18} ", e.event), gs),
            Span::raw(event_text(e)),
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
    let area = popup(f.area(), 60, 70);
    let mut l = vec![Line::from(Span::styled(
        "  KEYS",
        Style::new().fg(ACC2).add_modifier(Modifier::BOLD),
    ))];
    for (k, d) in [
        ("q / esc", "quit (or close popup)"),
        ("↑ ↓ j k", "move · PgUp PgDn · g G top/bottom"),
        ("enter", "details: ids, prompt, tokens, timeline"),
        ("/", "filter sessions, agents and the event log"),
        ("s", "show / hide ended and stale sessions"),
        (
            "f",
            "event log kind: all, tools, agents, waits, errors, lifecycle",
        ),
        ("t", "event log scope: all sessions / selected session"),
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
    l.push(Line::from(Span::styled(
        "  STATUS",
        Style::new().fg(ACC2).add_modifier(Modifier::BOLD),
    )));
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
