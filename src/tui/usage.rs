//! How much is left of the plan, where it went, and what to do about it.
use super::*;
use crate::calls;
use crate::chat::{ACCENT, BAD, DIM, FAINT, OK, WARN};
use crate::claude::{Limit, Pace};
use crate::state::window_for;
use ratatui::symbols;
use ratatui::widgets::{Axis, Chart, Dataset, GraphType, LegendPosition};

const MIN: i64 = 60_000;
/// Ask again this often.
const EVERY: i64 = 5 * MIN;

/// Where the tokens went, since some moment. Weighed by what they cost relative to each
/// other: a cached token counts a tenth, a written one five times.
#[derive(Default)]
pub struct Spend {
    key: (i64, i64, u64, bool),
    since: i64,
    total: f64,
    /// Session, all of it, the part of its subagents.
    sessions: Vec<(String, f64, f64)>,
    /// Session, when, what you asked, how much it used.
    asks: Vec<(String, i64, String, f64)>,
    /// Running total per minute.
    line: Vec<(i64, f64)>,
}

fn weight(t: [u64; 4]) -> f64 {
    t[0] as f64 + 5. * t[1] as f64 + 0.1 * t[2] as f64 + 1.25 * t[3] as f64
}

impl App {
    /// Answers from Claude Code that came in, and the next question if it is time.
    pub(super) fn read_news(&mut self) {
        while let Ok(n) = self.news.1.try_recv() {
            match n {
                News::Commands(cwd, list) => {
                    self.commands.insert(cwd, list);
                }
                // no answer this time: what we knew is still about right
                News::Limits(l) if l.list.is_empty() && self.limits.is_some() => {}
                News::Limits(l) => self.limits = Some(l),
            }
        }
        if self.now >= self.limits_next {
            self.ask_limits();
        }
    }

    pub(super) fn ask_limits(&mut self) {
        let Some(bin) = self.claude.clone() else {
            return;
        };
        self.limits_next = self.now + EVERY;
        let tx = self.news.0.clone();
        std::thread::spawn(move || {
            let _ = tx.send(News::Limits(claude::ask_limits(&bin)));
        });
    }

    /// The running 5 hours, if they are known.
    fn window(&self) -> Option<&Limit> {
        self.limits
            .as_ref()?
            .list
            .first()
            .filter(|l| l.end > self.now)
    }

    pub(super) fn read_spend(&mut self) {
        let minute = self.now.div_euclid(MIN);
        let tokens = self.tails.values().map(|t| t.totals.total()).sum();
        let since = match self.window() {
            _ if self.usage_day => self.now - 24 * 60 * MIN,
            Some(w) => w.start,
            None => self.now - 5 * 60 * MIN,
        };
        let key = (minute, since.div_euclid(MIN), tokens, self.usage_day);
        if key == self.spend.key {
            return;
        }
        let mut s = Spend {
            key,
            since,
            ..Spend::default()
        };
        let mut minutes: BTreeMap<i64, f64> = BTreeMap::new();
        for x in &self.sessions {
            let mut evs: Vec<Event> = self
                .events
                .iter()
                .filter(|e| e.session_id == x.id)
                .cloned()
                .collect();
            evs.sort_by_key(|e| (e.ts, e.id));
            let mut asks: Vec<(String, i64, String, f64)> =
                calls::turns(&evs, &calls::calls(&evs), self.now)
                    .into_iter()
                    .map(|t| (x.id.clone(), t.start, t.prompt, 0.))
                    .collect();
            let (mut all, mut kids) = (0., 0.);
            for a in x.root.walk() {
                let Some(t) = a.transcript.as_ref().and_then(|p| self.tails.get(p)) else {
                    continue;
                };
                for (&m, b) in t.minutes.range(since.div_euclid(MIN)..=minute) {
                    let w = weight(*b);
                    all += w;
                    if a.kind != Kind::Master {
                        kids += w;
                    }
                    *minutes.entry(m).or_default() += w;
                    // to the last thing you asked before the end of that minute
                    let i = asks.partition_point(|t| t.1 < (m + 1) * MIN);
                    if let Some(t) = i.checked_sub(1).map(|i| &mut asks[i]) {
                        t.3 += w;
                    }
                }
            }
            if all > 0. {
                s.total += all;
                s.sessions.push((x.id.clone(), all, kids));
                s.asks.extend(asks.into_iter().filter(|t| t.3 > 0.));
            }
        }
        s.sessions.sort_by(|a, b| b.1.total_cmp(&a.1));
        s.asks.sort_by(|a, b| b.3.total_cmp(&a.3));
        let mut sum = 0.;
        for (m, w) in minutes {
            sum += w;
            s.line.push((m * MIN, sum));
        }
        self.spend = s;
    }

    /// True if the key meant something here.
    pub(super) fn usage_key(&mut self, k: KeyEvent) -> bool {
        match k.code {
            KeyCode::Char('r') => {
                self.ask_limits();
                self.say("asking Claude Code again");
            }
            KeyCode::Char('t') => self.usage_day = !self.usage_day,
            KeyCode::Char('f') => {
                let fix = self.limits.as_ref().map_or("", |l| &l.fix).to_string();
                let sid = self.selected_session().or(self.sessions.first());
                let sid = sid.map(|s| s.id.clone());
                let (false, Some(sid)) = (fix.is_empty(), sid) else {
                    self.say("nothing to fix right now");
                    return true;
                };
                self.tab = Tab::Map;
                self.talk(sid.clone());
                let d = self.drafts.entry(sid).or_default();
                if d.text.is_empty() {
                    d.insert(&fix);
                }
                self.say("enter sends it, change it first if you like");
            }
            _ => return false,
        }
        true
    }
}

// ── drawing ──────────────────────────────────────────────────────────────────────────────

fn left_color(used: f64) -> Color {
    match used as u64 {
        0..=69 => OK,
        70..=89 => WARN,
        _ => BAD,
    }
}

/// `5h 82% left`, for the header.
pub(super) fn left(app: &App) -> Option<Span<'static>> {
    let l = app.window()?;
    let s = format!("5h {}% left   ", (100. - l.used).max(0.).round());
    Some(Span::styled(s, fg(left_color(l.used))))
}

fn bar(share: f64, width: usize, c: Color) -> Vec<Span<'static>> {
    let n = (share.clamp(0., 1.) * width as f64).round() as usize;
    vec![
        Span::styled("━".repeat(n), fg(c)),
        Span::styled("─".repeat(width - n), fg(FAINT)),
    ]
}

fn limit_lines(l: &Limit, now: i64, width: usize) -> [Line<'static>; 2] {
    let w = width.saturating_sub(62).clamp(10, 70);
    let c = left_color(l.used);
    let mut spans = vec![Span::raw(format!(" {:<18}", l.name))];
    spans.extend(bar(l.used / 100., w, c));
    let left = (100. - l.used).max(0.).round();
    spans.push(Span::styled(format!("  {left}% left"), bold(c)));
    let (at, more) = if l.end - now < 86_400_000 {
        (clock(l.end)[..5].to_string(), elapsed(l.end - now))
    } else {
        let d = Local.timestamp_millis_opt(l.end).single();
        let d = d.map_or(String::new(), |d| d.format("%a %H:%M").to_string());
        (d, format!("{}d", (l.end - now) / 86_400_000))
    };
    spans.push(Span::styled(
        format!("   starts over {at}, in {more}"),
        dim(),
    ));
    let pace = match l.pace(now) {
        None => Span::raw(""),
        Some(Pace::Fine(p)) => Span::styled(format!("at this pace about {p}% used by then"), dim()),
        Some(Pace::Out(t)) if t <= now => Span::styled("used up", bold(BAD)),
        Some(Pace::Out(t)) => Span::styled(
            format!(
                "at this pace it is used up in {}, {} too early",
                elapsed(t - now),
                elapsed(l.end - t)
            ),
            fg(WARN),
        ),
    };
    [
        cut(spans.into(), width),
        cut(vec![Span::raw(" ".repeat(19)), pace].into(), width),
    ]
}

pub(super) fn draw_usage(f: &mut Frame, app: &mut App, area: Rect) {
    app.read_spend();
    let w = area.width as usize;
    let mut top = vec![Line::raw("")];
    let list = app.limits.as_ref().map_or(&[][..], |l| &l.list);
    for l in list {
        top.extend(limit_lines(l, app.now, w));
    }
    if list.is_empty() {
        let why = match (&app.limits, &app.claude) {
            (None, Some(_)) => " Asking Claude Code how much of your plan is left",
            _ => " Plan limits are not known: they need a Claude subscription and a recent Claude Code",
        };
        let mut l = vec![Span::raw(" ")];
        for (what, n) in [
            ("Tokens, last hour", app.tok_hour),
            ("today", app.tok_today),
        ] {
            l.push(Span::styled(format!("{what} "), dim()));
            l.push(Span::styled(format!("{}   ", human(n)), bold(ACCENT)));
        }
        top.push(l.into());
        top.push(cut(Line::styled(why, dim()), w));
    }
    if let Some(c) = app.cost_today {
        top.push(Line::styled(
            format!(" Estimated cost today ${c:.2}"),
            dim(),
        ));
    }
    top.push(Line::raw(""));
    let [head, rest] =
        Layout::vertical([Constraint::Length(top.len() as u16), Constraint::Min(0)]).areas(area);
    text(f, top, head);
    let (a, b) = if rest.width >= 120 {
        let [a, _, b] = Layout::horizontal([
            Constraint::Percentage(42),
            Constraint::Length(2),
            Constraint::Min(0),
        ])
        .areas(rest);
        (a, b)
    } else {
        (Rect::default(), rest)
    };
    let tips = tips(app, if a.is_empty() { b.width } else { a.width } as usize);
    if a.is_empty() {
        let n = (tips.len() as u16).min(b.height / 3);
        let [b, t] = Layout::vertical([Constraint::Min(0), Constraint::Length(n)]).areas(b);
        draw_where(f, app, b);
        text(f, tips, t);
    } else {
        let n = (tips.len() as u16 + 1).min(a.height / 2);
        let [chart, _, t] = Layout::vertical([
            Constraint::Max(18),
            Constraint::Length(1),
            Constraint::Length(n),
        ])
        .areas(a);
        if app.window().is_some() {
            draw_burn(f, app, chart);
        } else {
            draw_flow(f, app, chart);
        }
        text(f, tips, t);
        draw_where(f, app, b);
    }
}

fn tips(app: &App, width: usize) -> Vec<Line<'static>> {
    let Some(l) = app.limits.as_ref().filter(|l| !l.tips.is_empty()) else {
        return vec![];
    };
    let mut out = vec![Line::from(vec![
        Span::styled(" What Claude Code says would help", bold(ACCENT)),
        Span::styled("  share of the last 24 hours", dim()),
    ])];
    for (n, what) in &l.tips {
        let l = vec![
            Span::styled(format!(" {n:>3}%  "), fg(WARN)),
            Span::raw(what.clone()),
        ];
        out.push(cut(l.into(), width));
    }
    if !l.fix.is_empty() {
        out.push(Line::styled(" f  let Claude fix these", dim()));
    }
    out
}

/// Sessions, then the requests that used the most. Both can be clicked.
fn draw_where(f: &mut Frame, app: &mut App, area: Rect) {
    let mut lines: Vec<(Line, Option<Hit>)> = vec![];
    let w = area.width as usize;
    let s = &app.spend;
    let span = match app.window() {
        _ if app.usage_day => "the last 24 hours".to_string(),
        Some(_) => format!("these 5 hours, since {}", &clock(s.since)[..5]),
        None => "the last 5 hours".into(),
    };
    let title = |t: &str, more: String| {
        Line::from(vec![
            Span::styled(format!(" {t}"), bold(ACCENT)),
            Span::styled(format!("  {more}"), dim()),
        ])
    };
    lines.push((title("Where it went", span), None));
    if s.total == 0. {
        lines.push((Line::styled(" Nothing used on this machine", dim()), None));
    }
    let bar_w = (w / 4).clamp(6, 24);
    let few = (area.height as usize / 3).max(2);
    for (sid, all, kids) in s.sessions.iter().take(few) {
        let Some(x) = app.sessions.iter().find(|x| x.id == *sid) else {
            continue;
        };
        let share = all / s.total;
        let name = cut(Line::raw(session_name(x)), 22).to_string();
        let mut l = vec![Span::styled(format!(" {name:<22} "), bold(scolor(sid)))];
        l.extend(bar(share, bar_w, scolor(sid)));
        l.push(Span::raw(format!(" {:>3.0}%", share * 100.)));
        if *kids > 0. {
            l.push(Span::styled(
                format!("  agents {:.0}%", kids / all * 100.),
                dim(),
            ));
        }
        let t = &x.root.totals;
        let full = t.context * 100 / window_for(t, app.cfg.context_window).max(1);
        let live = !matches!(x.root.status, Status::Ended | Status::Stale);
        if live && full > 0 {
            let c = if full < 60 { DIM } else { context_color(full) };
            let more = if full < 60 {
                ""
            } else {
                ", /compact or /clear"
            };
            l.push(Span::styled(format!("  context {full}% full{more}"), fg(c)));
        }
        lines.push((l.into(), Some(Hit::Session(sid.clone()))));
    }
    if !s.asks.is_empty() {
        lines.push((Line::raw(""), None));
        let more = "click one to see it happen".to_string();
        lines.push((title("What used the most", more), None));
    }
    for (sid, ts, what, n) in &s.asks {
        let l = vec![
            Span::raw(format!(" {:>3.0}%  ", n / s.total * 100.)),
            Span::styled(format!("{}  ", &clock(*ts)[..5]), dim()),
            Span::styled("▪ ", fg(scolor(sid))),
            Span::raw(what.lines().next().unwrap_or("").to_string()),
        ];
        lines.push((l.into(), Some(Hit::Moment(sid.clone(), *ts))));
    }
    for (i, (l, hit)) in lines.into_iter().take(area.height as usize).enumerate() {
        let r = row_of(area, i as u16);
        let under = hit.is_some() && app.map.pointer.is_some_and(|p| r.contains(p));
        let l = cut(l, w);
        f.render_widget(
            if under {
                l.style(crate::chat::RAISED)
            } else {
                l
            },
            r,
        );
        app.hits.extend(hit.map(|h| (r, h)));
    }
}

fn axis(labels: Vec<String>, bounds: [f64; 2]) -> Axis<'static> {
    let l = labels.into_iter().map(|l| Line::styled(l, fg(DIM)));
    Axis::default().bounds(bounds).style(fg(FAINT)).labels(l)
}

fn curve(data: &[(f64, f64)], c: Color) -> Dataset<'_> {
    Dataset::default()
        .marker(symbols::Marker::Braille)
        .graph_type(GraphType::Line)
        .style(fg(c))
        .data(data)
}

/// The 5 hours: used so far, and where that leads.
fn draw_burn(f: &mut Frame, app: &App, area: Rect) {
    let Some(l) = app.window() else { return };
    let x = |ts: i64| (ts - l.start) as f64 / MIN as f64;
    let (now, end) = (x(app.now), x(l.end));
    // Claude Code knows the total, this machine only its own share of the way there
    let mut so_far = vec![(0., 0.)];
    if !app.usage_day && app.spend.total > 0. {
        let k = l.used / app.spend.total;
        let line = app.spend.line.iter();
        so_far.extend(line.map(|(ts, sum)| (x(*ts).clamp(0., now), sum * k)));
    }
    so_far.push((now, l.used));
    let ahead = match l.pace(app.now) {
        Some(Pace::Fine(p)) => vec![(now, l.used), (end, p as f64)],
        Some(Pace::Out(t)) => vec![(now, l.used), (x(t).max(now), 100.)],
        None => vec![],
    };
    let c = match l.pace(app.now) {
        Some(Pace::Out(_)) => WARN,
        _ => DIM,
    };
    let t = |ts: i64| clock(ts)[..5].to_string();
    let chart = Chart::new(vec![curve(&ahead, c), curve(&so_far, ACCENT)])
        .block(ratatui::widgets::Block::new().title(Line::styled(
            " Used of these 5 hours, and where this pace leads",
            dim(),
        )))
        .x_axis(axis(
            vec![t(l.start), t((l.start + l.end) / 2), t(l.end)],
            [0., end],
        ))
        .y_axis(axis(
            vec!["0%".into(), "50%".into(), "100%".into()],
            [0., 100.],
        ));
    f.render_widget(chart, area);
}

/// Tokens per minute, one line per session.
fn draw_flow(f: &mut Frame, app: &App, area: Rect) {
    let title = Line::styled(" Tokens per minute, last hour", dim());
    let ymax = app.series.iter().flat_map(|(_, v)| v.iter().copied()).max();
    let Some(ymax) = ymax.filter(|m| *m > 0) else {
        let none = Line::styled(" No tokens in the last hour", dim());
        return text(f, vec![title, none], area);
    };
    let names: HashMap<&str, String> = app
        .sessions
        .iter()
        .map(|s| (s.id.as_str(), session_name(s)))
        .collect();
    let data: Vec<(&String, Vec<(f64, f64)>)> = app
        .series
        .iter()
        .take(PALETTE.len())
        .map(|(id, v)| {
            let pts = v.iter().enumerate();
            (id, pts.map(|(i, &y)| (i as f64 - 59.0, y as f64)).collect())
        })
        .collect();
    let sets: Vec<Dataset> = data
        .iter()
        .map(|(id, d)| {
            Dataset::default()
                .name(names.get(id.as_str()).cloned().unwrap_or_default())
                .marker(symbols::Marker::Braille)
                .graph_type(GraphType::Line)
                .style(fg(scolor(id)))
                .data(d)
        })
        .collect();
    let chart = Chart::new(sets)
        .block(ratatui::widgets::Block::new().title(title))
        .legend_position(Some(LegendPosition::TopLeft))
        .hidden_legend_constraints((Constraint::Percentage(60), Constraint::Percentage(60)))
        .x_axis(
            Axis::default()
                .bounds([-59.0, 0.0])
                .style(fg(FAINT))
                .labels(["60m ago", "30m", "now"]),
        )
        .y_axis(
            Axis::default()
                .bounds([0.0, ymax as f64 * 1.1])
                .style(fg(FAINT))
                .labels(["0".to_string(), human(ymax / 2), human(ymax)]),
        );
    f.render_widget(chart, area);
}
