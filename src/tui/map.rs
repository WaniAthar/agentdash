//! The map: one session as a picture. Its agents in the middle, the places they work in
//! around them, a timeline below. Everything on it answers to the pointer and to a click,
//! and all of it can be put back in time.
use super::*;
use crate::calls::{self, Call, Turn, FILES, STATIONS, YOU};
use crate::chat::{FAINT, RAISED};
use crate::state::window_for;
use ratatui::symbols::Marker;
use ratatui::widgets::canvas::{Canvas, Circle, Context, Line as Stroke, Points};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};
use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::sync::OnceLock;

type C3 = (u8, u8, u8);
const BG: C3 = (13, 14, 20);
const GREY: C3 = (98, 104, 122);
const TEXT: C3 = (226, 228, 236);
const GOLD: C3 = (240, 184, 92);
const RED: C3 = (240, 96, 84);
const YELLOW: C3 = (250, 214, 70);
const GREEN: C3 = (108, 210, 120);
/// One per station, in the order of `STATIONS`.
const HUES: [C3; 8] = [
    (236, 236, 240),
    (74, 200, 190),
    (92, 156, 255),
    (150, 130, 255),
    GREEN,
    (240, 160, 80),
    (240, 120, 160),
    (190, 160, 230),
];
/// How much time the timeline shows.
const SPANS: [(i64, &str); 6] = [
    (180_000, "3 minutes"),
    (600_000, "10 minutes"),
    (1_800_000, "30 minutes"),
    (7_200_000, "2 hours"),
    (28_800_000, "8 hours"),
    (86_400_000, "24 hours"),
];
/// When a subagent that ended leaves the screen: soon, so that there is room for new ones.
/// One that failed stays long enough to be noticed.
fn leaves(a: &Agent) -> Option<i64> {
    let stay = match a.status {
        Status::Failed => 90_000,
        _ => 6_000,
    };
    a.ended.map(|e| e.saturating_add(stay))
}
/// Stretches without anything happening are skipped in a replay.
const QUIET: i64 = 6_000;
const FLY: f64 = 700.;

fn tone(c: C3) -> Color {
    static FULL: OnceLock<bool> = OnceLock::new();
    let full = *FULL
        .get_or_init(|| std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit"));
    if full {
        return Color::Rgb(c.0, c.1, c.2);
    }
    Color::Indexed(indexed(c))
}

/// The nearest of the 256 colors: the cube starts at 95, so anything faint is a grey.
fn indexed((r, g, b): C3) -> u8 {
    let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
    if hi - lo < 24 || hi < 75 {
        let v = (r as u16 + g as u16 + b as u16) / 3;
        return 232 + (v.saturating_sub(4) / 10).min(23) as u8;
    }
    let q = |v: u8| match v {
        0..=47 => 0,
        48..=114 => 1,
        _ => (v - 35) / 40,
    };
    16 + 36 * q(r) + 6 * q(g) + q(b)
}

/// `c` at strength `k` on the background.
fn faded(c: C3, k: f64) -> Color {
    let f = |b: u8, x: u8| (b as f64 + (x as f64 - b as f64) * k.clamp(0., 1.)) as u8;
    tone((f(BG.0, c.0), f(BG.1, c.1), f(BG.2, c.2)))
}

fn hue(st: Status) -> C3 {
    match st {
        Status::Running | Status::Compacting => GOLD,
        Status::Waiting => YELLOW,
        Status::Failed => RED,
        Status::Done => GREEN,
        _ => GREY,
    }
}

/// The session on the map, at the moment on the map.
struct Scene {
    sid: String,
    /// `events.len()` and last id when this was read.
    seen: (usize, i64),
    events: Vec<Event>,
    /// Every call, also those after the moment shown.
    all: Vec<Call>,
    /// When the main agent was at work.
    work: Vec<(i64, Option<i64>)>,
    t: i64,
    session: Session,
    calls: Vec<Call>,
    turns: Vec<Turn>,
}

#[derive(Default)]
pub struct Map {
    pub(super) pointer: Option<Position>,
    /// Clicked or dragged, and not moved since: what is under the pointer now was not chosen.
    pub(super) still: bool,
    hover: Option<Hit>,
    /// The station whose list is open.
    pub panel: Option<usize>,
    /// Selected entry in that list, and the first line shown.
    item: usize,
    top: usize,
    /// The moment shown; None is now.
    pub at: Option<i64>,
    pub playing: bool,
    pub speed: f64,
    zoom: usize,
    /// Right end of the timeline while looking at the past.
    edge: i64,
    /// Where the timeline was drawn, its first moment, and time per column.
    lane: (Rect, i64, i64),
    dragging: bool,
    /// First agent on the timeline (None: the newest are shown), how many do not fit, and
    /// the selection it last followed.
    lane_top: Option<usize>,
    lane_more: usize,
    lane_sel: Option<String>,
    /// The timeline was made bigger.
    tall: bool,
    scene: Option<Scene>,
}

/// Places on the map: 8 with room for everything, 24 with a name, the rest as dots.
const NAMED: usize = 24;
const PLACES: usize = 56;

impl Map {
    /// Finished agents are only there for a moment, unless you look at the past or ask for more.
    pub(super) fn on_screen(&self, a: &Agent, now: i64) -> bool {
        self.tall || self.at.is_some() || leaves(a).is_none_or(|t| t > now)
    }
}

/// One entry of a station's list.
struct Entry {
    lines: Vec<Line<'static>>,
    ts: i64,
}

/// A place for each agent (when it starts, when it leaves), in order of start: it keeps it while it is shown.
/// None: not on the map now, or no room.
pub fn places(agents: &[(i64, Option<i64>)], now: i64) -> Vec<Option<usize>> {
    let mut taken = [i64::MIN; PLACES];
    agents
        .iter()
        .map(|&(start, leave)| {
            let i = taken.iter().position(|until| *until <= start)?;
            taken[i] = leave.unwrap_or(i64::MAX);
            (start <= now && now < taken[i]).then_some(i)
        })
        .collect()
}

fn subs(s: &Session) -> Vec<&Agent> {
    let mut v: Vec<&Agent> = s.subagents().filter(|a| a.kind == Kind::Sub).collect();
    v.sort_by_key(|a| (a.started, a.id.clone()));
    v
}

fn id_of(a: &Agent) -> Option<&str> {
    (a.kind != Kind::Master).then_some(a.id.as_str())
}

/// "usually 2m10s, about 28s left", and whether it is unusually slow.
fn estimate(all: &[Call], c: &Call, t: i64) -> Option<(String, bool)> {
    let u = calls::usual(all, c)?;
    let e = c.worked(t);
    let s = elapsed(u);
    Some(if e <= u {
        (format!("usually {s}, about {} left", elapsed(u - e)), false)
    } else if e < u * 3 / 2 {
        (format!("usually {s}"), false)
    } else {
        (format!("usually {s}, slower than normal"), true)
    })
}

fn call_mark(c: &Call) -> Span<'static> {
    let (g, k) = match c {
        Call { end: None, .. } if c.asked.is_some_and(|a| a.1.is_none()) => ("⚠", YELLOW),
        Call { end: None, .. } => ("●", GOLD),
        Call {
            failed: Some(_), ..
        } => ("✖", RED),
        Call { cut: true, .. } => ("■", GREY),
        _ => ("✓", GREEN),
    };
    Span::styled(format!("{g} "), fg(tone(k)))
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

fn recap(t: &Turn) -> String {
    let mut v = vec![];
    if t.files > 0 {
        v.push(format!("{} changed", plural(t.files, "file")));
    }
    v.push(plural(t.calls, "step"));
    match t.tests {
        Some(true) => v.push("tests passed".into()),
        Some(false) => v.push("tests failed".into()),
        None => {}
    }
    if t.failed > 0 {
        v.push(format!("{} failed", plural(t.failed, "step")));
    }
    v.join(" · ")
}

impl Scene {
    fn agent(&self, id: Option<&str>) -> Option<&Agent> {
        self.session
            .root
            .walk()
            .into_iter()
            .find(|a| id_of(a) == id)
    }
    fn name(&self, id: Option<&str>) -> String {
        match (id, self.agent(id)) {
            (Some(_), Some(a)) => agent_name(a),
            (Some(id), None) => short(id),
            _ => "main".into(),
        }
    }
    fn key(&self, id: Option<&str>) -> String {
        id.map_or(self.sid.clone(), |a| format!("{}/{a}", self.sid))
    }
    /// Calls of what is being worked on now, else of the whole session.
    fn recent(&self) -> &[Call] {
        let from = self.turns.last().map_or(0, |t| t.start);
        &self.calls[self.calls.partition_point(|c| c.start < from)..]
    }

    /// The subagents on the map with their places, and how many at work found none.
    fn placed(&self) -> (Vec<(&Agent, usize)>, usize) {
        let kids = subs(&self.session);
        let when: Vec<(i64, Option<i64>)> = kids.iter().map(|a| (a.started, leaves(a))).collect();
        let (mut v, mut hidden) = (vec![], 0);
        for (a, p) in kids.into_iter().zip(places(&when, self.t)) {
            match p {
                Some(p) => v.push((a, p)),
                None => hidden += a.status.live() as usize,
            }
        }
        (v, hidden)
    }

    /// How the subagents of the last request are doing, all together.
    fn tally(&self) -> String {
        let from = self.turns.last().map_or(0, |x| x.start);
        let mut v = subs(&self.session);
        v.retain(|a| a.started >= from || a.status.live());
        if v.len() < 2 {
            return String::new();
        }
        let n = |f: fn(Status) -> bool| v.iter().filter(|a| f(a.status)).count();
        let waiting = n(|s| s == Status::Waiting);
        let failed = n(|s| s == Status::Failed);
        let working = n(Status::live) - waiting;
        let done = v.len() - working - waiting - failed;
        let parts = [
            (waiting, "waiting for you"),
            (working, "working"),
            (failed, "failed"),
            (done, "finished"),
        ];
        let parts = parts.iter().filter(|p| p.0 > 0);
        let parts: Vec<String> = parts.map(|(n, s)| format!("{n} {s}")).collect();
        format!("{}: {}", plural(v.len(), "agent"), parts.join(", "))
    }

    /// What everything is waiting for, in one line, and who is doing it.
    fn headline(&self) -> (Line<'static>, Option<String>) {
        let (s, t) = (&self.session, self.t);
        let waiting = s
            .root
            .walk()
            .into_iter()
            .find(|a| a.status == Status::Waiting);
        if let Some(a) = waiting {
            let l = vec![
                Span::styled(" Waiting for you  ", bold(tone(YELLOW))),
                Span::raw(a.doing.clone()),
                Span::styled("  a answers it here · g goes to its terminal", dim()),
            ];
            return (l.into(), Some(self.key(id_of(a))));
        }
        let c = self
            .calls
            .iter()
            .find(|c| c.end.is_none() && c.station.is_some());
        if let Some(c) = c {
            let id = c.agent.as_deref();
            let mut l = vec![
                Span::styled(" Waiting on  ", bold(tone(GOLD))),
                Span::raw(c.text.clone()),
            ];
            if id.is_some() {
                l.push(Span::styled(format!("  by {}", self.name(id)), dim()));
            }
            l.push(Span::styled(format!("  {}", elapsed(t - c.start)), dim()));
            if let Some((e, slow)) = estimate(&self.calls, c, t) {
                let k = if slow { tone(YELLOW) } else { tone(GREEN) };
                l.push(Span::styled(format!("  {e}"), fg(k)));
            }
            return (l.into(), Some(self.key(id)));
        }
        let walk = s.root.walk();
        let live = |a: &&&Agent| {
            matches!(a.status, Status::Running | Status::Compacting) && a.kind != Kind::Internal
        };
        if let Some(a) = walk.iter().filter(live).min_by_key(|a| a.since) {
            let mut l = vec![Span::styled(format!(" {}  ", a.doing), bold(tone(GOLD)))];
            if id_of(a).is_some() {
                l.push(Span::raw(format!("{}  ", agent_name(a))));
            }
            l.push(Span::styled(elapsed(t - a.since), dim()));
            return (l.into(), Some(self.key(id_of(a))));
        }
        let mut l = vec![Span::styled(
            format!(" {}  ", s.root.doing),
            bold(tone(if s.root.status == Status::Idle {
                GREEN
            } else {
                GREY
            })),
        )];
        if let Some(x) = self.turns.last() {
            l.push(Span::raw(format!("{} in {}", recap(x), elapsed(x.took))));
        }
        (l.into(), Some(self.sid.clone()))
    }

    fn entries(&self, station: usize, width: usize) -> Vec<Entry> {
        let at = |ts: i64| Line::styled(format!("{} ", clock(ts)), dim());
        if station == YOU {
            return self
                .turns
                .iter()
                .rev()
                .map(|x| turn_entry(x, width))
                .collect();
        }
        let mine = self.calls.iter().filter(|c| c.station == Some(station));
        if station == FILES {
            let mut by: BTreeMap<&str, Vec<&Call>> = BTreeMap::new();
            for c in mine {
                by.entry(&c.label).or_default().push(c);
            }
            let mut v: Vec<(usize, Entry)> = by
                .into_iter()
                .map(|(name, cs)| {
                    let n = cs.iter().filter(|c| calls::edits(&c.tool)).count();
                    let last = cs[cs.len() - 1];
                    let mut who: Vec<String> = vec![];
                    for c in &cs {
                        let w = self.name(c.agent.as_deref());
                        if !who.contains(&w) {
                            who.push(w);
                        }
                    }
                    let mut what = vec![];
                    if n > 0 {
                        what.push(plural(n, "change"));
                    }
                    if cs.len() > n {
                        what.push(plural(cs.len() - n, "read"));
                    }
                    let style = if n > 0 {
                        bold(tone(TEXT))
                    } else {
                        fg(tone(TEXT))
                    };
                    let g = if n > 0 { "✎ " } else { "  " };
                    let head = vec![
                        Span::styled(g, fg(tone(HUES[FILES]))),
                        Span::styled(name.to_string(), style),
                    ];
                    let more = format!("  {}  by {}", what.join(" · "), who.join(", "));
                    let mut lines = vec![
                        ends(head.into(), at(last.start), width),
                        cut(Line::styled(more, dim()), width),
                    ];
                    if let Some(e) = last.failed.as_ref() {
                        let l = Line::styled(format!("  {e}"), fg(tone(RED)));
                        lines.push(cut(l, width));
                    }
                    (
                        n,
                        Entry {
                            lines,
                            ts: last.start,
                        },
                    )
                })
                .collect();
            // what changed first, then what was read; newest first
            v.sort_by_key(|(n, e)| (*n == 0, std::cmp::Reverse(e.ts)));
            return v.into_iter().map(|(_, e)| e).collect();
        }
        mine.rev()
            .map(|c| {
                let took = elapsed(c.worked(self.t));
                let right = vec![Span::raw(format!("{took}  ")), at(c.start).spans.remove(0)];
                let head = vec![call_mark(c), Span::raw(c.text.clone())];
                let mut lines = vec![ends(head.into(), right.into(), width)];
                let mut more = vec![];
                if c.agent.is_some() {
                    more.push(format!("by {}", self.name(c.agent.as_deref())));
                }
                if !c.label.is_empty() && !c.text.contains(&c.label) {
                    more.push(c.label.clone());
                }
                if !more.is_empty() {
                    let l = Line::styled(format!("  {}", more.join("  ")), dim());
                    lines.push(cut(l, width));
                }
                if let Some(e) = &c.failed {
                    lines.push(cut(Line::styled(format!("  {e}"), fg(tone(RED))), width));
                }
                Entry { lines, ts: c.start }
            })
            .collect()
    }

    fn agent_card(&self, a: &Agent, app: &App) -> Vec<Line<'static>> {
        let id = id_of(a);
        let (g, _) = mark(a.status, self.t);
        let mut l = vec![Line::from(vec![
            Span::styled(format!("{g} {}", a.doing), fg(tone(hue(a.status)))),
            Span::styled(format!("  {}", elapsed(self.t - a.since)), dim()),
        ])];
        let mine = || self.calls.iter().filter(|c| c.agent.as_deref() == id);
        let running = mine().find(|c| c.end.is_none() && c.station.is_some());
        if let Some((e, _)) = running.and_then(|c| estimate(&self.calls, c, self.t)) {
            l.push(Line::styled(e, dim()));
        }
        let mut used = vec![];
        for (i, name) in STATIONS.iter().enumerate().skip(1) {
            let n = mine().filter(|c| c.station == Some(i)).count();
            if n > 0 {
                used.push(Span::styled(format!("{name} {n}  "), fg(tone(HUES[i]))));
            }
        }
        if !used.is_empty() {
            l.push(used.into());
        }
        let bad = mine().filter(|c| c.failed.is_some()).count();
        if bad > 0 {
            let s = format!("{} failed", plural(bad, "step"));
            l.push(Line::styled(s, fg(tone(RED))));
        }
        let win = window_for(&a.totals, app.cfg.context_window);
        let pct = (a.totals.context * 100).checked_div(win).unwrap_or(0);
        if pct > 0 {
            l.push(Line::from(vec![
                Span::styled(format!("context {pct}% full"), fg(context_color(pct))),
                Span::styled(format!("  {} tokens", human(a.totals.total())), dim()),
            ]));
        }
        let warn = |x: &String| Line::styled(format!("! {x}"), fg(tone(YELLOW)));
        l.extend(a.alerts.iter().map(warn));
        l.push(Line::styled("click to talk to it", fg(FAINT)));
        l
    }

    fn station_card(&self, i: usize) -> Vec<Line<'static>> {
        let mut l = vec![];
        if i == YOU {
            if let Some(x) = self.turns.last() {
                let s = format!("{} ago you asked", elapsed(self.t - x.start));
                l.push(Line::styled(s, dim()));
                let p = x.prompt.lines().next().unwrap_or("").to_string();
                l.push(cut(Line::raw(p), 88));
                l.push(Line::raw(recap(x)));
            }
            let s = "click for everything you asked and what came of it";
            l.push(Line::styled(s, fg(FAINT)));
            return l;
        }
        let mine: Vec<&Call> = self.calls.iter().filter(|c| c.station == Some(i)).collect();
        let Some(last) = mine.last() else {
            return vec![Line::styled("not used yet", dim())];
        };
        let running: Vec<&&Call> = mine.iter().filter(|c| c.end.is_none()).collect();
        let one = |c: &Call| {
            let mut v = vec![
                call_mark(c),
                Span::raw(c.text.clone()),
                Span::styled(format!("  {}", elapsed(c.worked(self.t))), dim()),
            ];
            if c.agent.is_some() {
                let who = self.name(c.agent.as_deref());
                v.push(Span::styled(format!("  {who}"), dim()));
            }
            Line::from(v)
        };
        for c in running.iter().take(4) {
            l.push(one(c));
            if let Some((e, _)) = estimate(&self.calls, c, self.t) {
                l.push(Line::styled(format!("  {e}"), dim()));
            }
        }
        if running.is_empty() {
            l.push(one(last));
            if let Some(e) = &last.failed {
                l.push(cut(Line::styled(format!("  {e}"), fg(tone(RED))), 88));
            }
        }
        let bad = mine.iter().filter(|c| c.failed.is_some()).count();
        let sum: i64 = mine.iter().map(|c| c.worked(self.t)).sum();
        let mut s = format!("{} · {} in all", plural(mine.len(), "call"), elapsed(sum));
        if bad > 0 {
            s += &format!(" · {bad} failed");
        }
        l.push(Line::styled(s, dim()));
        l.push(Line::styled("click for every call", fg(FAINT)));
        l
    }
}

fn turn_entry(x: &Turn, width: usize) -> Entry {
    let mut lines = vec![ends(
        Line::styled(
            x.prompt.lines().next().unwrap_or("").to_string(),
            bold(tone(TEXT)),
        ),
        Line::styled(format!("{} ", clock(x.start)), dim()),
        width,
    )];
    let state = if x.open { "so far " } else { "" };
    let s = format!("{state}{}  {}", elapsed(x.took), recap(x));
    let k = if x.tests == Some(false) { RED } else { GREY };
    lines.push(cut(Line::styled(s, fg(tone(k))), width));
    // where the time went
    if x.took >= 10_000 && width > 20 {
        let thought = x.took - x.tools - x.waited;
        let parts = [
            (thought, GOLD, "thinking"),
            (x.tools, HUES[FILES], "tools"),
            (x.waited, YELLOW, "waiting for you"),
        ];
        let w = (width / 3) as i64;
        let mut l: Vec<Span> = vec![];
        for (ms, k, _) in parts {
            let n = (ms * w / x.took) as usize;
            l.push(Span::styled("━".repeat(n), fg(tone(k))));
        }
        for (ms, k, name) in parts.into_iter().filter(|p| p.0 * 50 >= x.took) {
            let pct = (ms * 100 + x.took / 2) / x.took;
            l.push(Span::styled(format!("  {name} {pct}%"), fg(faded(k, 0.7))));
        }
        lines.push(cut(l.into(), width));
    }
    Entry { lines, ts: x.start }
}

// ── state ────────────────────────────────────────────────────────────────────────────────

impl App {
    /// The moment shown, if it is not now.
    pub(super) fn past(&self) -> Option<i64> {
        self.map.at.filter(|_| self.tab == Tab::Map)
    }

    fn map_sid(&self) -> Option<String> {
        let sel = self.selected.as_ref().or(self.rows.first().map(|r| &r.key));
        Some(sel?.split('/').next()?.to_string())
    }

    pub(super) fn read_scene(&mut self) {
        let Some(sid) = self.map_sid() else {
            self.map.scene = None;
            return;
        };
        let seen = (self.events.len(), self.last_id);
        let old = self.map.scene.take().filter(|s| s.sid == sid);
        let fresh = old.as_ref().is_some_and(|s| s.seen == seen);
        let (events, all, work) = match old {
            Some(s) if fresh => (s.events, s.all, s.work),
            _ => {
                let mut evs: Vec<Event> = self
                    .events
                    .iter()
                    .filter(|e| e.session_id == sid)
                    .cloned()
                    .collect();
                evs.sort_by_key(|e| (e.ts, e.id));
                let (all, work) = (calls::calls(&evs), calls::work(&evs));
                (evs, all, work)
            }
        };
        let t = self.map.at.unwrap_or(self.now);
        let (session, calls, turns) = if self.map.at.is_none() {
            let s = self.sessions.iter().find(|s| s.id == sid).cloned();
            let turns = calls::turns(&events, &all, t);
            (s, all.clone(), turns)
        } else {
            let evs = &events[..events.partition_point(|e| e.ts <= t)];
            let x = Ext {
                links: self.links.clone(),
                ..Default::default()
            };
            let s = state::build(evs, t, i64::MAX, &x).pop();
            let calls = calls::calls(evs);
            let turns = calls::turns(evs, &calls, t);
            (s, calls, turns)
        };
        self.map.scene = session.map(|session| Scene {
            sid,
            seen,
            events,
            all,
            work,
            t,
            session,
            calls,
            turns,
        });
    }

    /// Time passes: for the clock, and for a replay.
    pub(super) fn pass(&mut self, now: i64) {
        let dt = (now - self.now).clamp(0, 2_000);
        self.now = now;
        let (Some(at), true) = (self.map.at, self.map.playing) else {
            return;
        };
        let mut to = at + (dt as f64 * self.map.speed) as i64;
        if let Some(s) = &self.map.scene {
            let busy = |c: &Call| c.start <= to && c.end.is_none_or(|e| e + 1_500 > to);
            let busy = s.all.iter().any(busy);
            let next = s.events.iter().map(|e| e.ts).find(|ts| *ts > to);
            match next {
                Some(n) if !busy && n - to > QUIET => to = n - 1_500,
                None if !busy => to = now,
                _ => {}
            }
        }
        if to >= now {
            self.go_live();
            self.say("live again");
        } else {
            self.map.at = Some(to);
        }
    }

    pub(super) fn go_live(&mut self) {
        self.map.at = None;
        self.map.playing = false;
    }

    /// Show the moment `ts`.
    pub(super) fn go(&mut self, ts: i64) {
        if ts >= self.now {
            return self.go_live();
        }
        if self.map.at.is_none() {
            self.map.edge = self.now;
        }
        let first = self.map.scene.as_ref().and_then(|s| s.events.first());
        self.map.at = Some(ts.max(first.map_or(ts, |e| e.ts)));
        self.map.playing = false;
        if self.map.speed == 0. {
            self.map.speed = 1.;
        }
    }

    fn replay(&mut self, whole: bool) {
        let Some(s) = &self.map.scene else { return };
        let first = s.events.first().map(|e| e.ts);
        let last_turn = s.turns.last().map(|t| t.start);
        let from = if whole { first } else { last_turn.or(first) };
        let Some(from) = from else { return };
        let last = s.events.last().map_or(from, |e| e.ts);
        // about twenty seconds, whatever its length
        let speed = ((last - from) as f64 / 20_000.).clamp(1., 32.);
        self.go(from);
        self.map.speed = 2f64.powf(speed.log2().round());
        self.map.playing = self.map.at.is_some();
    }

    fn next_session(&mut self, by: isize) {
        let v: Vec<String> = self
            .rows
            .iter()
            .filter(|r| r.master)
            .map(|r| r.key.clone())
            .collect();
        let cur = self.map_sid();
        let i = v.iter().position(|k| Some(k) == cur.as_ref()).unwrap_or(0) as isize;
        if !v.is_empty() {
            let k = v[(i + by).rem_euclid(v.len() as isize) as usize].clone();
            self.pick_session(k);
        }
    }

    pub(super) fn pick_session(&mut self, key: String) {
        if self.map_sid().as_ref() != Some(&key) {
            self.go_live();
            self.map.item = 0;
        }
        self.selected = Some(key.clone());
        self.show(key);
    }

    fn open_panel(&mut self, station: Option<usize>) {
        self.focus = Focus::List;
        self.map.panel = station;
        self.map.item = 0;
        self.map.top = 0;
    }

    pub(super) fn talk(&mut self, key: String) {
        self.map.panel = None;
        self.selected = Some(key.clone());
        self.show(key);
        if self.target().is_some() {
            self.focus = Focus::Chat;
        }
    }

    fn zoom(&mut self, by: isize) {
        let old = SPANS[self.map.zoom].0;
        self.map.zoom = self.map.zoom.saturating_add_signed(by).min(SPANS.len() - 1);
        let new = SPANS[self.map.zoom].0;
        if let Some(at) = self.map.at {
            // what you look at stays where it is
            self.map.edge = at + (self.map.edge - at) * new / old;
        }
    }

    fn entry_times(&self) -> Vec<i64> {
        match (&self.map.scene, self.map.panel) {
            (Some(s), Some(p)) => s.entries(p, 80).iter().map(|e| e.ts).collect(),
            _ => vec![],
        }
    }

    /// Take the user to the terminal the session on the map runs in.
    fn go_to_terminal(&mut self) {
        let Some(pane) = self.map_sid().and_then(|sid| self.pane(&sid)) else {
            return self.say("cannot tell which terminal this session is in (works in Rex)");
        };
        if !pane.focus() {
            self.say("could not switch to its terminal");
        }
    }

    /// True if the key meant something here.
    pub(super) fn map_key(&mut self, k: KeyEvent) -> bool {
        self.map.pointer = None;
        self.map.hover = None;
        let step = SPANS[self.map.zoom].0 / 18;
        let t = self.map.at.unwrap_or(self.now);
        let list = self.map.panel.is_some();
        match k.code {
            KeyCode::Esc if list => self.open_panel(None),
            KeyCode::Esc if self.map.at.is_some() => self.go_live(),
            KeyCode::Down | KeyCode::Char('j') if list => {
                let n = self.entry_times().len();
                self.map.item = (self.map.item + 1).min(n.saturating_sub(1));
            }
            KeyCode::Up | KeyCode::Char('k') if list => {
                self.map.item = self.map.item.saturating_sub(1);
            }
            KeyCode::Enter if list => {
                if let Some(&ts) = self.entry_times().get(self.map.item) {
                    self.go(ts);
                }
            }
            KeyCode::Tab => self.next_session(1),
            KeyCode::BackTab => self.next_session(-1),
            KeyCode::Left | KeyCode::Char('h') => self.go(t - step),
            KeyCode::Right => self.go(t + step),
            KeyCode::Char(' ') if self.map.at.is_none() => self.go(self.now - 1),
            KeyCode::Char(' ') => self.map.playing = !self.map.playing,
            KeyCode::Char('l') => self.go_live(),
            KeyCode::Char('r') => self.replay(false),
            KeyCode::Char('R') => self.replay(true),
            KeyCode::Char('+' | '=') => self.map.speed = (self.map.speed * 2.).clamp(0.5, 64.),
            KeyCode::Char('-') => self.map.speed = (self.map.speed / 2.).clamp(0.5, 64.),
            KeyCode::Char('z') => self.zoom(1),
            KeyCode::Char('Z') => self.zoom(-1),
            KeyCode::Char('T') => {
                self.map.tall = !self.map.tall;
                self.map.lane_sel = None; // keep the selection in view
            }
            KeyCode::Char('t') => {
                let used = |i: &usize| {
                    let has = |s: &Scene| s.calls.iter().any(|c| c.station == Some(*i));
                    *i == YOU || self.map.scene.as_ref().is_some_and(has)
                };
                let from = self.map.panel.map_or(0, |p| p + 1);
                let next = (from..STATIONS.len()).find(used);
                self.open_panel(next);
            }
            KeyCode::Char('g') => self.go_to_terminal(),
            _ => return false,
        }
        true
    }

    /// Where the pointer is on the timeline, in time.
    fn lane_time(&self, x: u16) -> i64 {
        let (r, t0, per) = self.map.lane;
        let last = r.width.saturating_sub(1);
        t0 + x.saturating_sub(r.x).min(last) as i64 * per
    }

    pub(super) fn map_mouse(&mut self, m: MouseEvent, hit: Option<Hit>) {
        self.map.hover = hit.clone().filter(|_| !self.map.still);
        let wheel = match m.kind {
            MouseEventKind::ScrollUp => -1,
            MouseEventKind::ScrollDown => 1,
            _ => 0,
        };
        match (m.kind, hit) {
            (_, Some(Hit::Chat)) if wheel != 0 => self.scroll_by(wheel * 3),
            // over the names, when they do not all fit
            (_, Some(Hit::Lane(_)))
                if wheel != 0 && self.map.lane_more > 0 && m.column < self.map.lane.0.x =>
            {
                let more = self.map.lane_more;
                let top = self.map.lane_top.unwrap_or(more);
                let top = top.saturating_add_signed(wheel);
                self.map.lane_top = (top < more).then_some(top);
            }
            (_, Some(Hit::Lane(_))) if wheel != 0 => self.zoom(-wheel),
            (_, Some(Hit::Entry(_) | Hit::Panel)) if wheel != 0 => {
                let n = self.entry_times().len();
                let i = self.map.item.saturating_add_signed(wheel);
                self.map.item = i.min(n.saturating_sub(1));
            }
            (MouseEventKind::Up(_), _) => self.map.dragging = false,
            (MouseEventKind::Drag(_), _) if self.map.dragging => self.go(self.lane_time(m.column)),
            (MouseEventKind::Down(MouseButton::Left), Some(hit)) => match hit {
                Hit::Agent(k) => self.talk(k),
                Hit::Station(i) if self.map.panel == Some(i) => self.open_panel(None),
                Hit::Station(i) => self.open_panel(Some(i)),
                Hit::Session(k) => self.pick_session(k),
                Hit::Lane(_) if m.column >= self.map.lane.0.x => {
                    self.map.dragging = true;
                    self.go(self.lane_time(m.column));
                }
                Hit::Lane(id) => {
                    if let Some(k) = self.map.scene.as_ref().map(|s| s.key(id.as_deref())) {
                        self.talk(k);
                    }
                }
                Hit::Entry(i) => {
                    self.map.item = i;
                    if let Some(&ts) = self.entry_times().get(i) {
                        self.go(ts);
                    }
                }
                Hit::Play => self.map.playing = !self.map.playing,
                Hit::Live => self.go_live(),
                Hit::Map => {
                    self.open_panel(None);
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// The call under the pointer on the timeline.
    fn lane_call(&self, id: Option<&str>) -> Option<&Call> {
        let (r, t0, per) = self.map.lane;
        let x = self.map.pointer?.x.checked_sub(r.x)? as i64;
        let s = self.map.scene.as_ref()?;
        let col = |ts: i64| (ts - t0).div_euclid(per.max(1));
        s.all
            .iter()
            .filter(|c| c.agent.as_deref() == id)
            .filter(|c| (col(c.start)..=col(c.end.unwrap_or(self.now))).contains(&x))
            .max_by_key(|c| (c.failed.is_some(), c.start))
    }
}

// ── drawing ──────────────────────────────────────────────────────────────────────────────

pub(super) fn draw_map(f: &mut Frame, app: &mut App, body: Rect) {
    app.read_scene();
    let Some(s) = &app.map.scene else {
        return draw_empty(f, app, body);
    };
    let side = app.focus == Focus::Chat || app.map.panel.is_some();
    let (main, side) = match side {
        false => (body, Rect::default()),
        true if body.width < SPLIT_AT => (Rect::default(), body),
        true => {
            let w = (body.width * 42 / 100).clamp(44, 90);
            let [a, _, b] = Layout::horizontal([
                Constraint::Min(0),
                Constraint::Length(1),
                Constraint::Length(w),
            ])
            .areas(body);
            (a, b)
        }
    };
    if !main.is_empty() {
        // the live session: the timeline also names agents the moment shown does not know
        let now = app.sessions.iter().find(|x| x.id == s.sid);
        let whole = now.unwrap_or(&s.session).clone();
        let span = SPANS[app.map.zoom].0;
        if let Some(at) = app.map.at {
            if at > app.map.edge {
                app.map.edge = at + span / 5;
            } else if at < app.map.edge - span {
                app.map.edge = at + span * 4 / 5;
            }
            // nothing to see after now
            app.map.edge = app.map.edge.min(app.now.max(at));
        }
        let t1 = app.map.at.map_or(app.now, |_| app.map.edge);
        let mut shown: Vec<&Agent> = subs(&whole)
            .into_iter()
            .filter(|a| a.started <= t1 && a.ended.is_none_or(|e| e > t1 - span))
            .collect();
        let all = shown.len();
        shown.retain(|a| app.map.on_screen(a, app.now) || app.selected == Some(s.key(id_of(a))));
        // one height however many there are, so that the map stays where it is
        let fit = match app.map.tall {
            true => (main.height * 2 / 5).saturating_sub(2).max(1),
            false => (main.height / 9).clamp(1, 5),
        } as usize;
        let more = shown.len().saturating_sub(fit);
        // those at work and the newest are worth seeing, until you scroll or select another
        if more > 0 {
            let at = app.map.at.unwrap_or(app.now);
            shown.sort_by_key(|a| a.started <= at && a.ended.is_none_or(|e| e > at));
        }
        let mut top = app.map.lane_top.unwrap_or(more).min(more);
        if app.selected != app.map.lane_sel {
            app.map.lane_sel.clone_from(&app.selected);
            let mine = |a: &&Agent| app.selected == Some(s.key(id_of(a)));
            if let Some(i) = shown.iter().position(mine) {
                top = top.min(i).max((i + 1).saturating_sub(fit)).min(more);
            }
        }
        app.map.lane_top = (top < more).then_some(top);
        app.map.lane_more = more;
        let [bar, map, line, lanes] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
            Constraint::Length(fit as u16 + 2),
        ])
        .areas(main);
        app.hits.push((map, Hit::Map));
        draw_bar(f, app, bar);
        draw_nodes(f, app, map);
        if let Some(s) = &app.map.scene {
            let (l, key) = s.headline();
            let mut r = match top + fit {
                last if more > 0 => {
                    format!("  ↕ {} to {last} of {}", top + 1, shown.len())
                }
                _ => String::new(),
            };
            if !app.map.tall && all > shown.len().min(fit) {
                r += "  T for all";
            }
            let all = format!("  {}{r} ", s.tally());
            let width = line.width as usize;
            if l.width() + Span::raw(&all).width() <= width {
                r = all;
            }
            let room = width.saturating_sub(Span::raw(&r).width());
            let mut l = cut(l, room);
            l.push_span(" ".repeat(room.saturating_sub(l.width())));
            l.push_span(Span::styled(r, dim()));
            text(f, vec![l], line);
            if let Some(k) = key {
                app.hits.push((line, Hit::Agent(k)));
            }
        }
        draw_lanes(
            f,
            app,
            &whole.root,
            &shown[top..shown.len().min(top + fit)],
            t1 - span,
            lanes,
        );
    }
    if !side.is_empty() {
        match app.map.panel {
            Some(p) if app.focus == Focus::List => draw_panel(f, app, p, side),
            _ => draw_chat(f, app, side),
        }
    }
    // things move under a pointer that does not
    if let Some(p) = app.map.pointer {
        app.map.hover = app.hit_at(p).filter(|_| !app.map.still);
    }
    draw_card(f, app, body);
}

/// The map's own background, wherever nothing else was painted.
pub(super) fn backdrop(f: &mut Frame) {
    let (bg, fg) = (tone(BG), tone(TEXT));
    for c in &mut f.buffer_mut().content {
        if c.bg == Color::Reset {
            c.bg = bg;
        }
        if c.fg == Color::Reset {
            c.fg = fg;
        }
    }
}

fn draw_bar(f: &mut Frame, app: &mut App, area: Rect) {
    let cur = app.map_sid();
    let mut left: Vec<Span> = vec![];
    let mut hits = vec![];
    let mut x = area.x;
    for r in app.rows.iter().filter(|r| r.master) {
        let s = &app.sessions[r.session];
        let all = s.root.walk();
        let st = if all.iter().any(|a| a.status == Status::Waiting) {
            Status::Waiting
        } else if s.running_subagents() > 0 {
            Status::Running
        } else {
            s.root.status
        };
        let (g, _) = mark(st, app.now);
        let on = Some(&r.key) == cur.as_ref();
        let name = format!("{} ", r.name);
        let style = if on {
            bold(tone(TEXT)).add_modifier(Modifier::UNDERLINED)
        } else {
            dim()
        };
        let mark = format!(" {g} ");
        let w = (Span::raw(&mark).width() + Span::raw(&name).width()) as u16;
        left.push(Span::styled(mark, fg(tone(hue(st)))));
        left.push(Span::styled(name.trim_end().to_string(), style));
        left.push(Span::raw(" "));
        let r2 = Rect::new(x, area.y, w, 1).intersection(area);
        hits.push((r2, Hit::Session(r.key.clone())));
        x = x.saturating_add(w);
    }
    let right: Vec<(String, Style, Option<Hit>)> = match app.map.at {
        None => vec![("● live ".into(), fg(tone(GREEN)), None)],
        Some(t) => {
            let (play, speed) = if app.map.playing {
                (" ❚❚ pause ", format!(" {}x ", app.map.speed))
            } else {
                (" ▶ play ", String::new())
            };
            vec![
                (format!(" {} ", clock(t)), bold(tone(GOLD)), None),
                (speed, dim(), None),
                (play.into(), RAISED, Some(Hit::Play)),
                (" ".into(), dim(), None),
                (" ● back to live ".into(), RAISED, Some(Hit::Live)),
            ]
        }
    };
    let rw: usize = right.iter().map(|(s, ..)| Span::raw(s).width()).sum();
    let room = (area.width as usize).saturating_sub(rw);
    let mut l = cut(left.into(), room);
    l.push_span(" ".repeat(room.saturating_sub(l.width())));
    let mut x = area.x + room as u16;
    for (s, st, hit) in right {
        let w = Span::raw(&s).width() as u16;
        if let Some(h) = hit {
            hits.push((Rect::new(x, area.y, w, 1).intersection(area), h));
        }
        x = x.saturating_add(w);
        l.push_span(Span::styled(s, st));
    }
    text(f, vec![l], area);
    app.hits.extend(hits);
}

type P = (f64, f64);

fn toward(p: P, q: P, k: f64) -> P {
    (p.0 + (q.0 - p.0) * k, p.1 + (q.1 - p.1) * k)
}

fn stroke(ctx: &mut Context, p: P, q: P, c: Color) {
    ctx.draw(&Stroke {
        x1: p.0,
        y1: p.1,
        x2: q.0,
        y2: q.1,
        color: c,
    });
}

fn ring(ctx: &mut Context, p: P, radius: f64, color: Color) {
    ctx.draw(&Circle {
        x: p.0,
        y: p.1,
        radius,
        color,
    });
}

/// Part of a ring, clockwise from the top.
fn arc(ctx: &mut Context, p: P, r: f64, part: f64, c: Color) {
    let v: Vec<P> = (0..=(part.clamp(0., 1.) * 200.) as usize)
        .map(|i| (i as f64 / 200. * 2. * PI).sin_cos())
        .map(|(s, c)| (p.0 + r * s, p.1 + r * c))
        .collect();
    ctx.draw(&Points {
        coords: &v,
        color: c,
    });
}

fn disc(ctx: &mut Context, p: P, r: f64, dot: f64, c: Color) {
    let n = (r / dot).ceil() as i32;
    let mut v = vec![];
    for i in -n..=n {
        for j in -n..=n {
            let (x, y) = (i as f64 * dot, j as f64 * dot);
            if x * x + y * y <= r * r {
                v.push((p.0 + x, p.1 + y));
            }
        }
    }
    ctx.draw(&Points {
        coords: &v,
        color: c,
    });
}

fn draw_nodes(f: &mut Frame, app: &mut App, r: Rect) {
    let Some(s) = &app.map.scene else { return };
    if r.height < 9 || r.width < 30 {
        return;
    }
    let (w, h) = (r.width as f64, r.height as f64);
    let ax = w / (h * 2.);
    let (cell, row) = (2. * ax / w, 2. / h);
    let t = s.t;
    let live = app.map.at.is_none();
    let to = |angle: f64, k: f64| -> P { (ax * k * 0.98 * angle.cos(), k * angle.sin()) };
    let station_at = |i: usize| to(PI / 2. - i as f64 * PI / 4., 0.80);
    // neighbours in time are not neighbours on the map
    let (kids, hidden) = s.placed();
    let most = kids.iter().map(|k| k.1 + 1).max().unwrap_or(0);
    let few = most <= 8;
    let named = few || (most <= NAMED && r.width >= 100 && r.height >= 20);
    let agent_at = |slot: usize| match slot {
        0..8 => {
            let turn = [0, 3, 6, 1, 4, 7, 2, 5][slot] as f64;
            // a crowd takes the middle, and these move out between the tools
            to(
                PI / 2. - PI / 8. - turn * PI / 4.,
                if few { 0.47 } else { 0.8 },
            )
        }
        _ => {
            let (n, step) = if most <= NAMED { (16, 7) } else { (48, 11) };
            let i = (slot - 8) * step % n;
            let k = [0.4, 0.54][i % 2];
            to(PI / 2. - (i as f64 + 0.5) * 2. * PI / n as f64, k)
        }
    };
    let size = match (few, named) {
        (true, _) => 0.075,
        (_, true) => 0.04,
        _ => 0.03,
    };
    let mut nodes: Vec<(&Agent, P)> = vec![(&s.session.root, (0., 0.))];
    nodes.extend(kids.iter().map(|(a, p)| (*a, agent_at(*p))));
    let pos = |id: Option<&str>| nodes.iter().find(|(a, _)| id_of(a) == id).map(|n| n.1);

    // where the pointer can land
    let rect = |p: P, rad: f64, below: u16, half: f64| {
        let x0 = ((p.0 - rad.max(half) + ax) / cell).max(0.);
        let x1 = ((p.0 + rad.max(half) + ax) / cell).min(w);
        let y0 = ((1. - p.1 - rad) / row).max(0.);
        let y1 = ((1. - p.1 + rad) / row).ceil().min(h);
        let tall = (y1 - y0.floor()).max(0.) as u16 + below;
        Rect::new(r.x + x0 as u16, r.y + y0 as u16, (x1 - x0) as u16, tall).intersection(r)
    };
    let widest = match few {
        true => (r.width as usize / 6).clamp(10, 30),
        false => (r.width as usize / 10).clamp(10, 21),
    };
    let mut hits = vec![];
    for i in 0..STATIONS.len() {
        hits.push((rect(station_at(i), 0.105, 1, 8. * cell), Hit::Station(i)));
    }
    for (a, p) in &nodes {
        let rad = if id_of(a).is_none() {
            0.19
        } else {
            size + 0.02
        };
        let name = Span::raw(agent_name(a)).width().clamp(10, widest);
        let r = match named || id_of(a).is_none() {
            true => rect(*p, rad, 2, name as f64 / 2. * cell),
            false => rect(*p, size, 0, cell),
        };
        hits.push((r, Hit::Agent(s.key(id_of(a)))));
    }

    // what is pointed at stands out, the rest steps back
    let chosen = match (&app.map.hover, app.map.panel) {
        (Some(h @ (Hit::Agent(_) | Hit::Station(_))), _) => Some(h.clone()),
        (Some(Hit::Lane(id)), _) => Some(Hit::Agent(s.key(id.as_deref()))),
        (_, Some(p)) => Some(Hit::Station(p)),
        _ => app
            .selected
            .clone()
            .filter(|k| k.contains('/') && app.map.pointer.is_none())
            .map(Hit::Agent),
    };
    let lit = |id: Option<&str>, st: Option<usize>| match &chosen {
        Some(Hit::Agent(k)) => *k == s.key(id),
        Some(Hit::Station(i)) => st == Some(*i),
        _ => true,
    };
    let used = |id: Option<&str>, st: usize| {
        let mut v = s.calls.iter();
        v.any(|c| c.agent.as_deref() == id && c.station == Some(st))
    };
    let strong = |on: bool| if on { 1. } else { 0.22 };
    let agent_on = |id: Option<&str>| match &chosen {
        Some(Hit::Station(i)) => used(id, *i) || (*i == YOU && id.is_none()),
        _ => lit(id, None),
    };
    let station_on = |i: usize| match &chosen {
        Some(Hit::Agent(_)) => nodes
            .iter()
            .any(|(a, _)| lit(id_of(a), None) && used(id_of(a), i)),
        _ => lit(None, Some(i)),
    };

    let beat = (t.rem_euclid(900) as f64 / 900. * 2. * PI).sin() * 0.5 + 0.5;
    let waiting = |a: &Agent| a.status == Status::Waiting;
    let recent = s.recent();
    let running = |i: usize| {
        let mut v = s.calls.iter();
        v.any(|c| c.station == Some(i) && c.end.is_none())
    };
    let dot = row / 4.;
    let win = window_for(&s.session.root.totals, app.cfg.context_window);
    let full = s.session.root.totals.context as f64 / win.max(1) as f64;

    let paint = |ctx: &mut Context| {
        for i in 0..STATIONS.len() {
            let q = station_at(i);
            let c = faded(GREY, 0.28 * strong(chosen.is_none()));
            stroke(ctx, toward((0., 0.), q, 0.24), toward((0., 0.), q, 0.86), c);
        }
        ctx.layer();
        for (a, p) in nodes.iter().skip(1) {
            let k = if a.status.live() { 0.75 } else { 0.3 };
            let c = faded(hue(a.status), k * strong(agent_on(id_of(a))));
            stroke(
                ctx,
                toward((0., 0.), *p, 0.36),
                toward((0., 0.), *p, 0.82),
                c,
            );
        }
        ctx.layer();
        // who has been where, for what is pointed at
        if chosen.is_some() {
            for (a, p) in &nodes {
                for (i, hue) in HUES.iter().enumerate().skip(1) {
                    if lit(id_of(a), Some(i)) && used(id_of(a), i) {
                        let q = station_at(i);
                        let c = faded(*hue, 0.45);
                        stroke(ctx, toward(*p, q, 0.2), toward(*p, q, 0.86), c);
                    }
                }
            }
            ctx.layer();
        }
        // a call lights its line, then the line fades
        for c in &s.calls {
            let (Some(p), Some(i)) = (pos(c.agent.as_deref()), c.station) else {
                continue;
            };
            let age = c.end.map_or(0, |e| t - e) as f64 / 5_000.;
            let k = 0.8 * (1. - age) * strong(lit(c.agent.as_deref(), Some(i)));
            if k > 0.05 && i != YOU {
                let base = if c.failed.is_some() { RED } else { HUES[i] };
                let q = station_at(i);
                stroke(ctx, toward(p, q, 0.2), toward(p, q, 0.86), faded(base, k));
            }
        }
        for (_, p) in nodes.iter().filter(|(a, _)| waiting(a)) {
            let q = station_at(YOU);
            let c = faded(YELLOW, 0.3 + 0.7 * beat);
            stroke(ctx, toward(*p, q, 0.2), toward(*p, q, 0.86), c);
        }
        ctx.layer();
        for (i, base) in HUES.iter().enumerate() {
            let q = station_at(i);
            let bad = |c: &Call| c.station == Some(i) && c.failed.is_some();
            let bad = s
                .calls
                .iter()
                .any(|c| bad(c) && c.end.is_some_and(|e| t - e < 12_000));
            let hot = running(i) || (i == YOU && nodes.iter().any(|(a, _)| waiting(a)));
            let c = match (bad, hot && i == YOU) {
                (true, _) => RED,
                (_, true) => YELLOW,
                _ => *base,
            };
            let on = strong(station_on(i));
            if hot {
                disc(ctx, q, 0.055 + 0.02 * beat, dot, faded(c, on));
            }
            ring(ctx, q, 0.105, faded(c, if hot { on } else { 0.5 * on }));
            // how far along, going by earlier runs
            let mut v = s.calls.iter();
            let run = v.find(|c| c.station == Some(i) && c.end.is_none());
            if let Some((c, u)) = run.and_then(|c| Some((c, calls::usual(&s.calls, c)?))) {
                let part = c.worked(t) as f64 / u.max(1) as f64;
                arc(ctx, q, 0.14, part, faded(TEXT, 0.8 * on));
            }
        }
        for (i, (a, p)) in nodes.iter().enumerate() {
            let on = strong(agent_on(id_of(a)));
            let alive = a.status.live();
            let c = hue(a.status);
            let grown = ((t - a.started) as f64 / 500.).clamp(0.2, 1.);
            let rad = if i == 0 { 0.17 } else { size * grown };
            ring(ctx, *p, rad, faded(c, if alive { on } else { 0.6 * on }));
            if alive {
                ring(ctx, *p, rad + 0.02 + 0.025 * beat, faded(c, 0.35 * on));
            }
            if i > 0 {
                disc(
                    ctx,
                    *p,
                    rad * 0.55,
                    dot,
                    faded(c, if alive { 0.9 } else { 0.4 } * on),
                );
            } else if live && full > 0. {
                // how full its context is
                let k = match (full * 100.) as u64 {
                    0..=59 => GREY,
                    60..=84 => YELLOW,
                    _ => RED,
                };
                arc(ctx, *p, 0.135, full, faded(k, on));
            }
        }
        ctx.layer();
        // out when a call starts, back when it ends, a stream while it runs
        for c in &s.calls {
            let (Some(p), Some(i)) = (pos(c.agent.as_deref()), c.station) else {
                continue;
            };
            let q = station_at(i);
            let on = strong(lit(c.agent.as_deref(), Some(i)));
            let base = if c.failed.is_some() { RED } else { HUES[i] };
            let out = (t - c.start) as f64 / FLY;
            if out < 1. {
                disc(
                    ctx,
                    toward(p, q, 0.15 + 0.72 * out),
                    0.028,
                    dot,
                    faded(base, on),
                );
            } else if c.end.is_none() && i != YOU {
                for j in 0..3 {
                    let k = ((t - c.start) as f64 / 1_600. + j as f64 / 3.) % 1.;
                    let z = toward(p, q, 0.2 + 0.64 * k);
                    disc(ctx, z, 0.012, dot, faded(base, 0.9 * on));
                }
            }
            if let Some(back) = c.end.map(|e| (t - e) as f64 / FLY).filter(|b| *b < 1.) {
                let base = if c.failed.is_some() { RED } else { TEXT };
                disc(
                    ctx,
                    toward(q, p, 0.12 + 0.72 * back),
                    0.026,
                    dot,
                    faded(base, on),
                );
            }
        }
        for (a, p) in nodes.iter().skip(1) {
            let out = (t - a.started) as f64 / FLY;
            if out < 1. {
                disc(ctx, toward((0., 0.), *p, out), 0.03, dot, tone(GOLD));
            }
            if let Some(b) = a.ended.map(|e| (t - e) as f64 / 1_200.).filter(|b| *b < 1.) {
                disc(ctx, toward(*p, (0., 0.), b), 0.04, dot, tone(hue(a.status)));
            }
        }
        let new = s.events.iter().rev().skip_while(|e| e.ts > t);
        for e in new
            .take_while(|e| t - e.ts < 900)
            .filter(|e| e.agent_id.is_none())
        {
            let k = (t - e.ts) as f64 / 900.;
            let you = station_at(YOU);
            match e.event.as_str() {
                "UserPromptSubmit" => {
                    disc(ctx, toward(you, (0., 0.), k), 0.035, dot, tone(TEXT));
                }
                "Stop" => disc(ctx, toward((0., 0.), you, k), 0.035, dot, tone(GREEN)),
                _ => {}
            }
        }
        ctx.layer();
        let label = |ctx: &mut Context, x: f64, y: f64, l: Line<'static>| {
            let lw = l.width() as f64 * cell;
            ctx.print((x - lw / 2.).clamp(-ax, (ax - lw).max(-ax)), y.max(-1.), l);
        };
        for (i, name) in STATIONS.iter().enumerate() {
            let q = station_at(i);
            let on = strong(station_on(i));
            let n = s.calls.iter().filter(|c| c.station == Some(i)).count();
            let now = s
                .calls
                .iter()
                .filter(|c| c.station == Some(i) && c.end.is_none());
            let now: Vec<&Call> = now.collect();
            let k = if n > 0 || i == YOU { 1. } else { 0.4 };
            let mut v = vec![Span::styled(*name, bold(faded(HUES[i], k * on)))];
            if i == YOU {
                let idle =
                    s.session.root.status == Status::Idle && s.session.running_subagents() == 0;
                if nodes.iter().any(|(a, _)| waiting(a)) {
                    v = vec![Span::styled("Needs you", bold(tone(YELLOW)))];
                } else if idle {
                    v = vec![Span::styled("Your turn", bold(faded(GREEN, on)))];
                }
            } else if let Some(c) = now.first() {
                let s = format!(" {}", elapsed(t - c.start));
                v.push(Span::styled(s, fg(faded(GOLD, on))));
            } else if n > 0 {
                v.push(Span::styled(format!(" {n}"), fg(faded(GREY, on))));
            }
            if now.len() > 1 {
                v.push(Span::styled(
                    format!(" ×{}", now.len()),
                    bold(faded(GOLD, on)),
                ));
            }
            let bad = recent.iter();
            let bad = bad.filter(|c| c.station == Some(i) && c.failed.is_some());
            let bad = bad.count();
            if bad > 0 {
                v.push(Span::styled(format!(" ✖{bad}"), fg(faded(RED, on))));
            }
            label(ctx, q.0, q.1 - 0.105 - row, v.into());
        }
        for (i, (a, p)) in nodes.iter().enumerate() {
            let on = strong(agent_on(id_of(a)));
            let c = fg(faded(hue(a.status), on));
            let ink = if a.status.live() { TEXT } else { GREY };
            if i == 0 {
                let name = Span::styled(session_name(&s.session), bold(faded(TEXT, on)));
                label(ctx, 0., row * 0.4, cut(name.into(), 16));
                let l = cut(Line::styled(a.doing.clone(), c), widest + 10);
                label(ctx, 0., -0.17 - row * 1.1, l);
            } else if named {
                let y = p.1 - size - row;
                let name = Line::styled(agent_name(a), bold(faded(ink, on)));
                label(ctx, p.0, y, cut(name, widest));
                // in a crowd the colour says it for those that are done
                if few || (a.status.live() && r.height >= 32) {
                    let l = cut(Line::styled(a.doing.clone(), c), widest);
                    label(ctx, p.0, y - row, l);
                }
            }
        }
        if hidden > 0 {
            let l = Line::styled(format!("+{hidden} more agents"), fg(tone(GOLD)));
            ctx.print(-ax, -1. + row, l);
        }
    };
    let c = Canvas::default()
        .marker(Marker::Braille)
        .background_color(tone(BG))
        .x_bounds([-ax, ax])
        .y_bounds([-1., 1.])
        .paint(paint);
    f.render_widget(c, r);
    app.hits.extend(hits);
}

fn draw_lanes(f: &mut Frame, app: &mut App, root: &Agent, kids: &[&Agent], t0: i64, area: Rect) {
    let Some(s) = &app.map.scene else { return };
    let nw = (area.width as usize / 5).clamp(8, 26);
    let w = (area.width as usize).saturating_sub(nw + 3);
    if w < 8 || area.height < 2 {
        return;
    }
    let (span, name) = SPANS[app.map.zoom];
    let per = (span / w as i64).max(1);
    let track = Rect::new(area.x + nw as u16 + 2, area.y, w as u16, area.height);
    let col = |ts: i64| (ts - t0).div_euclid(per);
    let now = app.now;
    let shown = app.map.at.map(col);
    let mut hits = vec![];

    // the scale, with the time under the pointer
    let mut scale = vec![' '; w];
    let mut put = |at: i64, s: &str| {
        let at = (at.max(0) as usize).min(w.saturating_sub(s.chars().count()));
        for (i, c) in s.chars().enumerate().take(w) {
            scale[at + i] = c;
        }
    };
    let digits = if span < 600_000 { 8 } else { 5 };
    let tick = |ts: i64| clock(ts).chars().take(digits).collect::<String>();
    for i in 0..4 {
        put(i * w as i64 / 4, &tick(t0 + i * span / 4));
    }
    put(w as i64, if app.map.at.is_none() { "now" } else { "" });
    let over = |p: Position| area.contains(p) && p.x >= track.x && app.past().is_none();
    if let Some(p) = app.map.pointer.filter(|p| over(*p)) {
        put(
            (p.x - track.x) as i64,
            &format!("▾{}", clock(app.lane_time(p.x))),
        );
    }
    if let Some(at) = app.map.at {
        put(col(at), &format!("▾{}", clock(at)));
    }
    let title = match app.map.at {
        None => format!("last {name}"),
        Some(_) => name.to_string(),
    };
    let mut lines = vec![Line::from(vec![
        Span::styled(format!(" {title:<nw$.nw$} "), dim()),
        Span::styled(scale.into_iter().collect::<String>(), dim()),
    ])];
    hits.push((Rect::new(area.x, area.y, area.width, 1), Hit::Lane(None)));

    for (i, a) in std::iter::once(&root).chain(kids).enumerate() {
        let y = area.y + 1 + i as u16;
        if y >= area.bottom() {
            break;
        }
        let id = id_of(a);
        let mut cells: Vec<(char, C3, f64)> = vec![('·', GREY, 0.3); w];
        let mut fill = |from: i64, to: i64, ch: char, c: C3, k: f64| {
            let (a, b) = (col(from), col(to.min(now)));
            for x in a.max(0)..=b.min(w as i64 - 1) {
                cells[x as usize] = (ch, c, k);
            }
        };
        if id.is_none() {
            for (from, to) in &s.work {
                fill(*from, to.unwrap_or(now), '─', GOLD, 0.45);
            }
        } else {
            fill(a.started, a.ended.unwrap_or(now), '─', GOLD, 0.45);
        }
        let mine = || s.all.iter().filter(|c| c.agent.as_deref() == id);
        for c in mine().filter(|c| c.station != Some(YOU)) {
            let k = c.station.map_or(GOLD, |i| HUES[i]);
            fill(c.start, c.end.unwrap_or(now), '▇', k, 1.);
        }
        for c in mine() {
            if let Some((from, to)) = c.asked {
                fill(from, to.unwrap_or(now), '░', YELLOW, 1.);
            }
            if let (Some(_), Some(e)) = (&c.failed, c.end) {
                fill(e, e, '✖', RED, 1.);
            }
        }
        let name = if id.is_none() {
            project_of(s)
        } else {
            format!("└ {}", agent_name(a))
        };
        let lit = matches!(&app.map.hover, Some(Hit::Lane(h) ) if h.as_deref() == id)
            || app.map.hover == Some(Hit::Agent(s.key(id)));
        let ink = match (lit, a.status.live()) {
            (true, _) => bold(tone(TEXT)),
            (_, true) => fg(tone(TEXT)),
            _ => dim(),
        };
        let label = cut(Line::raw(name), nw).to_string();
        let pad = nw.saturating_sub(Span::raw(&label).width());
        let mut v = vec![Span::styled(format!(" {label}{} ", " ".repeat(pad)), ink)];
        // neighbours of one colour in one span: much less to draw
        let mut run: Option<(String, Color)> = None;
        for (x, (ch, c, k)) in cells.into_iter().enumerate() {
            // what comes after the moment shown is there, but faint
            let later = shown.is_some_and(|at| x as i64 > at);
            let c = faded(c, if later { k * 0.35 } else { k });
            match &mut run {
                Some((s, k)) if *k == c => s.push(ch),
                _ => {
                    if let Some((s, k)) = run.replace((ch.to_string(), c)) {
                        v.push(Span::styled(s, fg(k)));
                    }
                }
            }
        }
        v.extend(run.map(|(s, k)| Span::styled(s, fg(k))));
        lines.push(v.into());
        let r = Rect::new(area.x, y, area.width, 1);
        hits.push((r, Hit::Lane(id.map(String::from))));
    }
    text(f, lines, area);
    app.map.lane = (track, t0, per);
    app.hits.extend(hits);
}

fn project_of(s: &Scene) -> String {
    session_name(&s.session)
}

fn draw_panel(f: &mut Frame, app: &mut App, station: usize, area: Rect) {
    let Some(s) = &app.map.scene else { return };
    let w = area.width as usize;
    let list = s.entries(station, w.saturating_sub(2));
    let what = match station {
        YOU => "What you asked".to_string(),
        FILES => format!("Files  {}", plural(list.len(), "file")),
        i => format!("{}  {}", STATIONS[i], plural(list.len(), "call")),
    };
    let head = Line::styled(what, bold(tone(HUES[station])));
    let hint = Line::styled("click one to see that moment · esc ", dim());
    let mut lines = vec![ends(head, hint, w), Line::styled("─".repeat(w), fg(FAINT))];
    if list.is_empty() {
        lines.push(Line::styled("nothing yet", dim()));
    }
    let room = area.height.saturating_sub(2) as usize;
    let sizes: Vec<usize> = list.iter().map(|e| e.lines.len() + 1).collect();
    let cur = app.map.item.min(list.len().saturating_sub(1));
    let mut top = app.map.top.min(cur);
    while top < cur && sizes[top..=cur].iter().sum::<usize>() > room {
        top += 1;
    }
    let mut hits = vec![(area, Hit::Panel)];
    let mut y = area.y + 2;
    for (i, e) in list.into_iter().enumerate().skip(top) {
        if y >= area.bottom() {
            break;
        }
        let r = Rect::new(area.x, y, area.width, e.lines.len() as u16).intersection(area);
        let hover = app.map.hover == Some(Hit::Entry(i));
        for mut l in e.lines {
            let g = if i == cur { "▌" } else { " " };
            l.spans.insert(0, Span::styled(g, fg(tone(HUES[station]))));
            if hover {
                l.push_span(" ".repeat(w.saturating_sub(l.width())));
                l = l.patch_style(Style::new().bg(faded(GREY, 0.3)));
            }
            lines.push(l);
            y += 1;
        }
        lines.push(Line::raw(""));
        y += 1;
        hits.push((r, Hit::Entry(i)));
    }
    text(f, lines, area);
    app.map.item = cur;
    app.map.top = top;
    app.hits.extend(hits);
}

/// The card for what the pointer is on, or for the agent picked with the keys.
fn draw_card(f: &mut Frame, app: &App, area: Rect) {
    let Some(s) = &app.map.scene else { return };
    let talking = app.focus == Focus::Chat;
    let what = app.map.hover.clone().or_else(|| {
        let k = app.selected.clone()?;
        (k.contains('/') && !talking && app.map.pointer.is_none() && app.map.panel.is_none())
            .then_some(Hit::Agent(k))
    });
    let Some(what) = what else { return };
    if talking
        && app
            .open
            .as_ref()
            .is_some_and(|k| what == Hit::Agent(k.clone()))
    {
        return;
    }
    let (title, lines) = match &what {
        Hit::Agent(k) => {
            let mut all = s.session.root.walk().into_iter();
            let Some(a) = all.find(|a| s.key(id_of(a)) == *k) else {
                return;
            };
            let name = match id_of(a) {
                None => session_name(&s.session),
                Some(_) => agent_name(a),
            };
            (name, s.agent_card(a, app))
        }
        Hit::Station(i) => (STATIONS[*i].to_string(), s.station_card(*i)),
        Hit::Session(k) => {
            let Some((x, a)) = app.find(k) else { return };
            let mut l = vec![Line::from(vec![
                Span::styled(a.doing.clone(), fg(tone(hue(a.status)))),
                Span::styled(format!("  {}", elapsed(app.now - a.since)), dim()),
            ])];
            if x.running_subagents() > 0 {
                l.push(Line::raw(
                    plural(x.running_subagents(), "agent") + " at work",
                ));
            }
            l.push(Line::styled(x.cwd.clone(), dim()));
            (session_name(x), l)
        }
        Hit::Lane(id) => {
            let Some(c) = app.lane_call(id.as_deref()) else {
                return;
            };
            let mut l = vec![Line::from(vec![call_mark(c), Span::raw(c.text.clone())])];
            if !c.label.is_empty() && !c.text.contains(&c.label) {
                l.push(cut(Line::styled(c.label.clone(), dim()), 88));
            }
            if let Some(e) = &c.failed {
                l.push(cut(Line::styled(e.clone(), fg(tone(RED))), 88));
            }
            if let Some((a, b)) = c.asked {
                let s = elapsed(b.unwrap_or(app.now) - a);
                l.push(Line::styled(
                    format!("waited {s} for you"),
                    fg(tone(YELLOW)),
                ));
            }
            let s = format!("{} for {}", clock(c.start), elapsed(c.worked(app.now)));
            l.push(Line::styled(s, dim()));
            l.push(Line::styled("click to go back to it", fg(FAINT)));
            (c.station.map_or("Agents", |i| STATIONS[i]).to_string(), l)
        }
        _ => return,
    };
    let lines: Vec<Line> = lines
        .into_iter()
        .flat_map(|l| chat::wrap(l, 44.min(area.width.saturating_sub(4) as usize)))
        .collect();
    let place = |what: &Hit| app.hits.iter().rev().find(|(_, h)| h == what).map(|h| h.0);
    let near = place(&what).or_else(|| match &what {
        // it has left the map, but its line may still be there
        Hit::Agent(k) => place(&Hit::Lane(k.split_once('/').map(|(_, a)| a.into()))),
        _ => None,
    });
    let near = near.unwrap_or(Rect::new(area.x, area.y, 1, 1).intersection(area));
    // a line across the screen: stay with the pointer
    let near = match app.map.pointer {
        Some(p) if near.width > 60 || matches!(what, Hit::Lane(_)) => Rect::new(p.x, p.y, 1, 1),
        _ => near,
    };
    let widest = lines.iter().map(Line::width).max().unwrap_or(0);
    let w = (widest.max(title.chars().count() + 2) as u16 + 4).min(area.width);
    let h = (lines.len() as u16 + 2).min(area.height);
    // beside it, or else below or above; best without covering the main agent
    let put = |x: i32, y: i32| {
        let x = x.clamp(area.x as i32, (area.right() - w) as i32);
        let y = y.clamp(area.y as i32, (area.bottom() - h) as i32);
        Rect::new(x as u16, y as u16, w, h)
    };
    let (nx, ny) = (near.x as i32, near.y as i32);
    let (right, left) = (near.right() as i32 + 1, nx - w as i32 - 1);
    let (below, above) = (near.bottom() as i32, ny - h as i32);
    let all = match what {
        Hit::Lane(_) => [
            put(right, above),
            put(left, above),
            put(nx, above),
            put(nx, above),
        ],
        _ => [
            put(right, ny),
            put(left, ny),
            put(nx, below),
            put(nx, above),
        ],
    };
    let main = Hit::Agent(s.sid.clone());
    let main = app.hits.iter().find(|(_, h)| *h == main).map(|h| h.0);
    let main = main
        .filter(|_| what != Hit::Agent(s.sid.clone()))
        .unwrap_or_default();
    let clear = |r: &&Rect| !r.intersects(near) && !r.intersects(main);
    let r = *all
        .iter()
        .find(clear)
        .or(all.iter().find(|r| !r.intersects(near)))
        .unwrap_or(&all[0]);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(faded(GREY, 0.9)))
        .title(Line::styled(format!(" {title} "), bold(tone(TEXT))));
    let inner = block.inner(r);
    f.render_widget(Clear, r);
    f.render_widget(block, r);
    let inner = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(1),
        inner.height,
    );
    f.render_widget(Paragraph::new(lines), inner.intersection(r));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faint_colors_are_grey_without_truecolor() {
        assert_eq!(indexed((255, 0, 0)), 196);
        assert_eq!(indexed((255, 255, 255)), 255);
        assert_eq!(indexed((0, 0, 0)), 232);
        assert!(indexed((36, 39, 48)) >= 232, "not blue");
        assert_eq!(indexed(HUES[FILES]), 16 + 36 + 6 * 3 + 5);
    }
}
