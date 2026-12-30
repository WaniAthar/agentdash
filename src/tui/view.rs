//! Everything that draws. No state changes except scroll positions and click targets.
use super::*;
use crate::chat::{ACCENT, BAD, DIM, FAINT, OK, RAISED, SUB, WARN};
use crate::state::window_for;
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};

// ── formatting ───────────────────────────────────────────────────────────────────────────

pub fn human(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.2}M", n as f64 / 1e6),
    }
}

pub(super) fn elapsed(ms: i64) -> String {
    let s = (ms / 1000).max(0);
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m{:02}s", s / 60, s % 60),
        3600..=86_399 => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
        _ => format!("{}d{}h", s / 86_400, (s % 86_400) / 3600),
    }
}

pub(super) fn clock(ts: i64) -> String {
    Local
        .timestamp_millis_opt(ts)
        .single()
        .map_or_else(|| "--:--:--".into(), |d| d.format("%H:%M:%S").to_string())
}

pub(super) fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

pub(super) fn project(cwd: &str) -> &str {
    cwd.rsplit('/').find(|s| !s.is_empty()).unwrap_or(cwd)
}

pub(super) fn session_name(s: &Session) -> String {
    match project(&s.cwd) {
        _ if !s.label.is_empty() => s.label.clone(),
        "" => short(&s.id),
        p => p.to_string(),
    }
}

pub(super) fn agent_name(a: &Agent) -> String {
    [&a.description, &a.agent_type, &a.id]
        .into_iter()
        .find(|s| !s.is_empty())
        .cloned()
        .unwrap_or_default()
}

pub(super) fn row_key(s: &Session, a: &Agent) -> String {
    if a.kind == Kind::Master {
        s.id.clone()
    } else {
        format!("{}/{}", s.id, a.id)
    }
}

pub(super) fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

pub(super) fn dim() -> Style {
    fg(DIM)
}

pub(super) fn bold(c: Color) -> Style {
    fg(c).add_modifier(Modifier::BOLD)
}

/// Glyph and color; the words next to it carry the meaning.
pub(super) fn mark(st: Status, now: i64) -> (&'static str, Color) {
    const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    match st {
        Status::Running => (SPIN[(now / 100).rem_euclid(10) as usize], OK),
        Status::Compacting => (SPIN[(now / 100).rem_euclid(10) as usize], SUB),
        Status::Waiting => ("⚠", WARN),
        Status::Idle => ("○", ACCENT),
        Status::Done => ("✓", OK),
        Status::Failed => ("✖", BAD),
        Status::Stopped => ("■", WARN),
        Status::Ended => ("■", DIM),
        Status::Stale => ("?", DIM),
    }
}

pub(super) fn matches_filter(s: &Session, f: &str) -> bool {
    let hay = |x: &str| x.to_lowercase().contains(f);
    hay(&s.id)
        || hay(&s.cwd)
        || hay(&s.model)
        || s.name.as_deref().is_some_and(hay)
        || s.root.walk().iter().any(|a| {
            hay(&a.agent_type)
                || hay(&a.description)
                || hay(a.status.label())
                || (a.status.live() && hay(&a.doing))
        })
}

pub(super) fn push_children(
    children: &[Agent],
    si: usize,
    sid: &str,
    indent: &str,
    cfg: &Config,
    rows: &mut Vec<Row>,
) {
    let vis: Vec<&Agent> = children
        .iter()
        .filter(|a| a.kind != Kind::Internal || cfg.show_internal)
        .collect();
    for (i, a) in vis.iter().enumerate() {
        let last = i + 1 == vis.len();
        let mut c = (*a).clone();
        c.children.clear();
        rows.push(Row {
            key: format!("{sid}/{}", a.id),
            session: si,
            name: agent_name(a),
            prefix: format!("{indent}{}", if last { "└ " } else { "├ " }),
            master: false,
            folded: 0,
            totals: a.totals.clone(),
            cost: cfg.cost(&a.totals),
            agent: c,
        });
        let next = format!("{indent}{}", if last { "  " } else { "│ " });
        push_children(&a.children, si, sid, &next, cfg, rows);
    }
}

pub(super) fn context_color(pct: u64) -> Color {
    match pct {
        0..=59 => DIM,
        60..=84 => WARN,
        _ => BAD,
    }
}

/// Left text cut with an ellipsis so that the right text always fits.
pub(super) fn ends(left: Line<'static>, right: Line<'static>, width: usize) -> Line<'static> {
    let rw = right.width();
    let room = if rw + 4 > width {
        width
    } else {
        width - rw - 1
    };
    let mut l = if left.width() > room {
        let style = left.style;
        let mut l = cut(left, room);
        l.style = style;
        l
    } else {
        left
    };
    if room < width {
        l.push_span(" ".repeat(width - rw - l.width()));
        l.spans.extend(right.spans);
    }
    l
}

/// One row of at most `width`, with an ellipsis if something was lost.
pub(super) fn cut(l: Line<'static>, width: usize) -> Line<'static> {
    if l.width() <= width {
        return l;
    }
    let mut used = 0;
    let mut out = Line::default().style(l.style);
    for s in &l.spans {
        let mut text = String::new();
        for g in s.styled_graphemes(Style::new()) {
            let w = Span::raw(g.symbol).width();
            if used + w + 1 > width {
                text.push_str(if width > 0 { "…" } else { "" });
                out.push_span(Span::styled(text, s.style));
                return out;
            }
            used += w;
            text.push_str(g.symbol);
        }
        out.push_span(Span::styled(text, s.style));
    }
    out
}

pub(super) fn text(f: &mut Frame, lines: Vec<Line<'static>>, area: Rect) {
    f.render_widget(Paragraph::new(lines), area.intersection(f.area()));
}

pub(super) fn row_of(area: Rect, i: u16) -> Rect {
    Rect::new(area.x, area.y.saturating_add(i), area.width, 1).intersection(area)
}

// ── drawing ──────────────────────────────────────────────────────────────────────────────

pub fn draw(f: &mut Frame, app: &mut App) {
    app.hits.clear();
    let waiting = app.waiting_agents().next().is_some();
    let [head, banner, body, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(u16::from(waiting)),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(f.area());
    draw_header(f, app, head);
    draw_banner(f, app, banner);
    match app.tab {
        _ if app.terminal_shown() => terminal::draw_terminal(f, app, body),
        Tab::Map => map::draw_map(f, app, body),
        Tab::List => {
            if body.width < SPLIT_AT {
                match app.focus {
                    Focus::List => draw_list(f, app, body),
                    Focus::Chat => draw_chat(f, app, body),
                }
            } else {
                let w = (body.width * 42 / 100).clamp(44, 76);
                let [list, rule, chat] = Layout::horizontal([
                    Constraint::Length(w),
                    Constraint::Length(2),
                    Constraint::Min(0),
                ])
                .areas(body);
                draw_list(f, app, list);
                let bar = vec![Line::styled("│", fg(FAINT)); rule.height as usize];
                text(f, bar, rule);
                draw_chat(f, app, chat);
            }
        }
        Tab::Stream => draw_stream(f, app, body),
        Tab::Usage => usage::draw_usage(f, app, body),
    }
    draw_footer(f, app, foot);
    if app.detail {
        draw_detail(f, app);
    }
    if app.help {
        draw_help(f);
    }
    if app.tab == Tab::Map {
        map::backdrop(f);
    }
}

/// Working, needs you, idle: counted over sessions and subagents.
pub(super) fn counts(app: &App) -> (usize, usize, usize) {
    let mut c = (0, 0, 0);
    for a in app.sessions.iter().flat_map(|s| s.root.walk()) {
        match a.status {
            _ if a.kind == Kind::Internal => {}
            Status::Running | Status::Compacting => c.0 += 1,
            Status::Waiting => c.1 += 1,
            Status::Idle => c.2 += 1,
            _ => {}
        }
    }
    c
}

pub(super) fn needs(n: usize) -> String {
    format!("{n} need{} you", if n == 1 { "s" } else { "" })
}

pub(super) fn draw_header(f: &mut Frame, app: &mut App, area: Rect) {
    let mut left = vec![Span::styled(" agentdash ", bold(ACCENT)), Span::raw(" ")];
    let mut x = area.x + 12;
    for (t, name) in [
        (Tab::Map, " 1 Map "),
        (Tab::List, " 2 List "),
        (Tab::Stream, " 3 Stream "),
        (Tab::Usage, " 4 Usage "),
    ] {
        let st = if app.tab == t {
            RAISED.add_modifier(Modifier::BOLD)
        } else {
            dim()
        };
        left.push(Span::styled(name, st));
        let r = Rect::new(x, area.y, name.len() as u16, 1).intersection(area);
        app.hits.push((r, Hit::Tab(t)));
        x += name.len() as u16;
    }
    let (work, wait, idle) = counts(app);
    let mut right = vec![];
    if area.width >= 110 {
        right.extend(usage::left(app));
    }
    if work > 0 {
        let (g, c) = mark(Status::Running, app.now);
        right.push(Span::styled(format!("{g} {work} working   "), fg(c)));
    }
    if wait > 0 {
        right.push(Span::styled(format!("⚠ {}   ", needs(wait)), bold(WARN)));
    }
    if idle > 0 {
        right.push(Span::styled(format!("○ {idle} idle   "), dim()));
    }
    right.push(if app.paused {
        Span::styled("paused ", bold(WARN))
    } else {
        Span::styled(format!("{} ", clock(app.now)), dim())
    });
    let l = ends(left.into(), right.into(), area.width as usize);
    text(f, vec![l], area);
}

pub(super) fn draw_banner(f: &mut Frame, app: &mut App, area: Rect) {
    let longest = app.waiting_agents().min_by_key(|(_, a)| a.since);
    let Some((key, a)) = longest else { return };
    let Some((s, _)) = app.find(&key) else { return };
    let who = if a.kind == Kind::Master {
        session_name(s)
    } else {
        format!("{} › {}", session_name(s), agent_name(a))
    };
    let st = Style::new().bg(WARN).fg(Color::Indexed(16));
    let left = Line::from(vec![
        Span::styled(format!(" ⚠ {who} "), st.add_modifier(Modifier::BOLD)),
        Span::styled(format!(" {}", a.doing), st),
    ]);
    let ago = elapsed(app.now - a.since);
    let right = Line::styled(format!("{ago} · n to jump "), st);
    let mut l = ends(left, right, area.width as usize);
    l.style = st;
    l.push_span(" ".repeat((area.width as usize).saturating_sub(l.width())));
    text(f, vec![l], area);
    app.hits.push((area, Hit::NextWaiting));
}

// ── the list ─────────────────────────────────────────────────────────────────────────────

pub(super) fn row_lines(app: &App, i: usize, width: usize) -> Vec<Line<'static>> {
    let r = &app.rows[i];
    let a = &r.agent;
    let s = &app.sessions[r.session];
    let on = Some(&r.key) == app.selected.as_ref();
    let color = scolor(&s.id);
    let bar = if on {
        Span::styled("▌", fg(ACCENT))
    } else {
        Span::raw(" ")
    };
    // the tree continues past the second line of a row
    let next: String = r.prefix.replace("├ ", "│ ").replace("└ ", "  ");
    let (g, gc) = mark(a.status, app.now);
    let over = a.ended.is_some() || a.status == Status::Stale;
    let took = elapsed(a.ended.unwrap_or(a.last) - a.started);
    let since = elapsed(app.now - a.since);
    let mut out = vec![];

    let mut head = vec![bar.clone(), Span::styled(r.prefix.clone(), fg(FAINT))];
    let right = if r.master {
        head.push(Span::styled(r.name.clone(), bold(color)));
        if let Some(n) = s
            .name
            .as_ref()
            .filter(|n| **n != r.name && s.label.is_empty())
        {
            head.push(Span::styled(format!("  {n}"), dim()));
        }
        if r.folded > 0 {
            head.push(Span::styled(format!("  ▸ {} agents", r.folded), fg(SUB)));
        }
        if app.blocked.contains(&s.id) {
            head.push(Span::styled("  ⊘ no new agents", fg(BAD)));
        }
        let win = window_for(&a.totals, app.cfg.context_window);
        let pct = (a.totals.context * 100).checked_div(win).unwrap_or(0);
        if over || pct == 0 {
            Line::default()
        } else {
            Line::styled(format!("context {pct}% "), fg(context_color(pct)))
        }
    } else {
        if over && a.status != Status::Failed {
            head.push(Span::styled(format!("{g} "), fg(gc)));
            head.push(Span::styled(r.name.clone(), dim()));
        } else {
            head.push(Span::raw(r.name.clone()));
        }
        if r.name != a.agent_type {
            head.push(Span::styled(format!("  {}", a.agent_type), fg(FAINT)));
        }
        if a.background {
            head.push(Span::styled("  background", fg(FAINT)));
        }
        let n = r.totals.total();
        let tok = if n > 0 { human(n) } else { String::new() };
        if over && a.status != Status::Failed {
            Line::styled(format!("{} in {took} ", a.doing.to_lowercase()), fg(FAINT))
        } else {
            Line::styled(format!("{tok} "), fg(FAINT))
        }
    };
    out.push(ends(head.into(), right, width));

    if r.master || !over || a.status == Status::Failed {
        let c = match a.status {
            Status::Waiting | Status::Failed => bold(gc),
            Status::Running | Status::Compacting => Style::new(),
            _ => dim(),
        };
        let l = vec![
            bar.clone(),
            Span::styled(next.clone(), fg(FAINT)),
            Span::styled(format!("{g} "), fg(gc)),
            Span::styled(a.doing.clone(), c),
        ];
        out.push(ends(
            l.into(),
            Line::styled(format!("{since} "), dim()),
            width,
        ));
    }
    for al in &a.alerts {
        let l = vec![
            bar.clone(),
            Span::styled(next.clone(), fg(FAINT)),
            Span::styled(format!("! {al}"), fg(WARN)),
        ];
        out.push(cut(l.into(), width));
    }
    if on {
        for l in &mut out {
            l.push_span(" ".repeat(width.saturating_sub(l.width())));
            l.style = RAISED;
        }
    }
    // air between sessions
    if app.rows.get(i + 1).is_some_and(|n| n.master) {
        out.push(Line::raw(""));
    }
    out
}

pub(super) fn draw_list(f: &mut Frame, app: &mut App, area: Rect) {
    if app.rows.is_empty() {
        return draw_empty(f, app, area);
    }
    let rows: Vec<Vec<Line>> = (0..app.rows.len())
        .map(|i| row_lines(app, i, area.width as usize))
        .collect();
    let h = area.height as usize;
    let mut top = app.list_top.min(rows.len() - 1);
    if !app.list_free {
        let sel = app.cursor().min(rows.len() - 1);
        top = top.min(sel);
        while top < sel && rows[top..=sel].iter().map(Vec::len).sum::<usize>() > h {
            top += 1;
        }
    }
    // no empty space at the bottom while something is hidden above
    while top > 0 && rows[top - 1..].iter().map(Vec::len).sum::<usize>() <= h {
        top -= 1;
    }
    app.list_top = top;
    let mut y = 0;
    let mut shown = top;
    for (i, lines) in rows.into_iter().enumerate().skip(top) {
        if y >= h {
            break;
        }
        let n = lines.len();
        let r = Rect::new(area.x, area.y + y as u16, area.width, n as u16).intersection(area);
        app.hits.push((r, Hit::Row(i)));
        text(f, lines, r);
        y += n;
        shown = i + 1;
    }
    let below = app.rows.len() - shown;
    if below > 0 && h > 3 {
        let l = Line::styled(format!(" ↓ {below} more "), fg(ACCENT)).right_aligned();
        text(f, vec![l], row_of(area, area.height - 1));
    }
}

pub(super) fn draw_empty(f: &mut Frame, app: &App, area: Rect) {
    let hidden = app.sessions.len();
    let lines: Vec<Line> = if !app.filter.is_empty() {
        vec![
            Line::styled(format!("No match for “{}”", app.filter), bold(ACCENT)),
            Line::styled("esc clears the filter", dim()),
        ]
    } else if hidden > 0 {
        vec![
            Line::styled("Nothing running", bold(ACCENT)),
            Line::styled(format!("{hidden} finished in the last 24 hours"), dim()),
            Line::styled("s shows them", dim()),
        ]
    } else {
        vec![
            Line::styled("No agents yet", bold(ACCENT)),
            Line::styled(
                "Start Claude Code in any folder and it shows up here.",
                dim(),
            ),
            Line::raw(""),
            Line::styled("First time?  agentdash install", dim()),
            Line::styled("Just looking?  agentdash simulate", dim()),
        ]
    };
    let top = area.height.saturating_sub(lines.len() as u16) / 3;
    let r = Rect::new(area.x, area.y + top, area.width, area.height - top);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: true })
            .alignment(Alignment::Center),
        r,
    );
}

// ── the chat ─────────────────────────────────────────────────────────────────────────────

pub(super) fn sent_state(m: &Msg, reach: Option<&Reach>) -> String {
    if let Some(t) = m.delivered {
        return format!("delivered {}", clock(t));
    }
    match reach {
        Some(Reach::NextStep) => "queued · arrives after its current step".into(),
        Some(Reach::Wakes) => "queued · waking it up".into(),
        Some(Reach::NextPrompt) => "queued · arrives with your next prompt in the terminal".into(),
        Some(Reach::ViaMain) => "queued · the main agent will pass it on".into(),
        Some(Reach::No(why)) => format!("not delivered: {why}"),
        None => "queued".into(),
    }
}

/// Transcript plus the messages sent from here, in order.
pub(super) fn chat_lines(app: &mut App, width: usize) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let reach = app.reach();
    let sent: Vec<Entry> = app
        .mine()
        .map(|m| Entry {
            ts: m.delivered.unwrap_or(i64::MAX),
            item: Item::Sent(m.text.clone(), sent_state(m, reach.as_ref())),
        })
        .collect();
    let mut h = DefaultHasher::new();
    app.open.hash(&mut h);
    // looking at the past: the conversation as it was
    let until = app.past().unwrap_or(i64::MAX);
    let known = app.chat.entries.iter().filter(|e| e.ts <= until).count();
    known.hash(&mut h);
    for e in &sent {
        if let Item::Sent(t, s) = &e.item {
            (t, s).hash(&mut h);
        }
    }
    let key = (app.chat.rev, width, app.expanded, h.finish() as usize);
    if key == app.lines_for {
        return;
    }
    let mut all: Vec<&Entry> = app.chat.entries.iter().collect();
    for e in &sent {
        let at = all.iter().rposition(|x| x.ts <= e.ts).map_or(0, |i| i + 1);
        all.insert(at, e);
    }
    all.retain(|e| e.ts <= until);
    let mut lines = chat::render(all, width, app.expanded);
    if app.chat.skipped {
        let l = Line::styled("Long conversation: only the latest part is loaded", dim());
        lines.splice(0..0, [l, Line::raw("")]);
    }
    app.lines = lines;
    app.lines_for = key;
}

/// Hard-wrapped draft and where the cursor is in it.
pub(super) fn compose(d: &Draft, width: usize) -> (Vec<String>, usize, usize) {
    let width = width.max(2);
    let mut rows = vec![String::new()];
    let (mut used, mut cy, mut cx) = (0, 0, 0);
    for (i, c) in d.text.chars().chain([' ']).enumerate() {
        let w = Span::raw(c.to_string()).width();
        if used + w > width {
            rows.push(String::new());
            used = 0;
        }
        if i == d.at {
            (cy, cx) = (rows.len() - 1, used);
        }
        if c == '\n' {
            rows.push(String::new());
            used = 0;
        } else if let Some(r) = rows.last_mut() {
            r.push(c);
            used += w;
        }
    }
    (rows, cy, cx)
}

pub(super) fn draw_chat(f: &mut Frame, app: &mut App, area: Rect) {
    app.hits.push((area, Hit::Chat));
    let Some((s, a)) = app.target() else {
        let l = Line::styled("Select an agent to see its conversation", dim());
        return text(f, vec![l.centered()], row_of(area, area.height / 3));
    };
    let (g, gc) = mark(a.status, app.now);
    let since = elapsed(app.now - a.since);
    let win = window_for(&a.totals, app.cfg.context_window);
    let pct = (a.totals.context * 100).checked_div(win).unwrap_or(0);
    let mut title = vec![Span::styled(session_name(s), bold(scolor(&s.id)))];
    if a.kind != Kind::Master {
        title.push(Span::styled(" › ", fg(FAINT)));
        title.push(Span::styled(agent_name(a), Style::new().bold()));
    }
    let mut info = vec![];
    let model = if a.totals.model.is_empty() {
        &s.model
    } else {
        &a.totals.model
    };
    if !model.is_empty() {
        info.push(model.trim_start_matches("claude-").to_string());
    }
    if pct > 0 {
        info.push(format!("context {pct}%"));
    }
    if a.totals.total() > 0 {
        info.push(format!("{} tokens", human(a.totals.total())));
    }
    let mut now = vec![
        Span::styled(format!("{g} "), fg(gc)),
        Span::styled(a.doing.clone(), fg(gc)),
        Span::styled(format!("  {since}"), dim()),
    ];
    if let Some(t) = app.past() {
        let s = format!("as it was at {} · messages arrive now", clock(t));
        now = vec![Span::styled(s, fg(WARN))];
    } else if let Some(al) = a.alerts.first() {
        now.push(Span::styled(format!("  ! {al}"), fg(WARN)));
    }
    let name = if a.kind == Kind::Master {
        session_name(s)
    } else {
        agent_name(a)
    };
    let nothing = match (&a.transcript, a.status) {
        (_, Status::Failed) if a.tool_use_id.as_ref() == Some(&a.id) => {
            "This agent could not be started.".to_string()
        }
        (Some(p), _) if !Path::new(p).exists() => {
            "No messages yet: Claude Code has not written its transcript.".into()
        }
        _ => "No messages yet.".into(),
    };
    let main = a.kind == Kind::Master;
    let reach = app.reach();
    let focus = app.focus == Focus::Chat;
    let key = app.open.clone().unwrap_or_default();
    let draft = app.drafts.get(&key).cloned().unwrap_or_default();

    let inner_w = area.width.saturating_sub(4) as usize;
    let (rows, cy, cx) = compose(&draft, inner_w);
    let box_h = (rows.len().clamp(1, 6) as u16 + 2).min(area.height.saturating_sub(3));
    let air = u16::from(area.height > 14);
    let [head, rule, body, _, status, input] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(air),
        Constraint::Length(1),
        Constraint::Length(box_h),
    ])
    .areas(area);
    let w = area.width as usize;
    let info = Line::styled(format!("{} ", info.join(" · ")), dim());
    text(f, vec![ends(title.into(), info, w)], head);
    text(f, vec![Line::styled("─".repeat(w), fg(FAINT))], rule);

    chat_lines(app, w.saturating_sub(1));
    app.view_h = body.height as usize;
    let end = app.lines.len().saturating_sub(app.view_h);
    if app.scroll.is_some_and(|s| s >= end) {
        app.scroll = None;
    }
    let from = app.scroll.unwrap_or(end);
    if app.lines.is_empty() {
        text(f, vec![Line::styled(nothing, dim())], body);
    } else {
        let view = app.lines.iter().skip(from).take(app.view_h);
        text(f, view.cloned().collect(), body);
    }
    let right = match app.scroll {
        None => Line::default(),
        Some(_) => {
            let new = app.lines.len().saturating_sub(app.seen);
            let n = if new > 0 {
                format!("{new} new lines · ")
            } else {
                String::new()
            };
            Line::styled(format!("↓ {n}End for latest "), fg(ACCENT))
        }
    };
    text(f, vec![ends(now.into(), right, w)], status);

    let edge = if focus { ACCENT } else { FAINT };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(edge));
    let r = block.inner(input);
    f.render_widget(block, input);
    let r = Rect::new(r.x + 1, r.y, r.width.saturating_sub(2), r.height).intersection(input);
    if draft.text.is_empty() {
        let hint = match &reach {
            Some(Reach::No(why)) => format!("Cannot message this agent: {why}"),
            Some(Reach::NextStep) => format!("Message {name} (arrives after its current step)"),
            Some(Reach::Wakes) => format!("Message {name} (starts a new turn)"),
            Some(Reach::NextPrompt) if main && app.typable.1 => {
                format!("Message {name} (starts a new turn)")
            }
            Some(Reach::NextPrompt) => {
                format!("Message {name} (arrives with your next prompt in the terminal)")
            }
            Some(Reach::ViaMain) => {
                format!("Message {name} (finished: goes through the main agent)")
            }
            None => String::new(),
        };
        let can = main && !matches!(reach, Some(Reach::No(_)));
        let hint = hint + if can { " · / for commands" } else { "" };
        text(f, vec![cut(Line::styled(hint, dim()), r.width as usize)], r);
    } else {
        let skip = (cy + 1).saturating_sub(r.height as usize);
        let lines = rows.into_iter().skip(skip).map(Line::raw).collect();
        text(f, lines, r);
        if focus && !r.is_empty() {
            let p = Position::new(r.x + cx as u16, r.y + (cy - skip) as u16);
            if r.contains(p) {
                f.set_cursor_position(p);
            }
        }
    }
    if focus && draft.text.is_empty() && !r.is_empty() {
        f.set_cursor_position(Position::new(r.x, r.y));
    }
    terminal::draw_menu(f, app, input, area.y);
}

// ── stream ───────────────────────────────────────────────────────────────────────────────

pub(super) fn log_kind_ok(kind: &str, e: &Event) -> bool {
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

pub(super) fn glyph(e: &Event) -> (&'static str, Style) {
    if e.extra.get("blocked").is_some() {
        return ("⊘", bold(BAD));
    }
    match e.event.as_str() {
        "PreToolUse" => ("▸", fg(ACCENT)),
        "PostToolUse" => ("✓", fg(OK)),
        "PostToolUseFailure" | "StopFailure" | "PermissionDenied" => ("✖", bold(BAD)),
        "PermissionRequest" | "Notification" => ("⚠", bold(WARN)),
        "SubagentStart" => ("⇢", fg(SUB)),
        "SubagentStop" => ("⇠", fg(SUB)),
        "PreCompact" | "PostCompact" => ("⟳", fg(SUB)),
        "SessionStart" => ("◆", fg(ACCENT)),
        "SessionEnd" => ("■", dim()),
        "UserPromptSubmit" => ("❯", bold(ACCENT)),
        "Stop" => ("○", fg(ACCENT)),
        _ => ("·", dim()),
    }
}

pub(super) fn event_text(e: &Event) -> String {
    if let Some(b) = e.extra["blocked"].as_str() {
        return format!("Agent launch blocked: {b}");
    }
    let doing = || {
        let name = e.tool.as_deref().unwrap_or("");
        crate::activity::tool(name, e.label.as_deref()).text()
    };
    let x = |k: &str| e.extra[k].as_str().unwrap_or("").to_string();
    match e.event.as_str() {
        "UserPromptSubmit" => match e.extra["notifications"].as_array() {
            Some(ns) => ns
                .iter()
                .map(|n| {
                    let id = short(n["task_id"].as_str().unwrap_or("?"));
                    format!("Agent {id} {}", n["status"].as_str().unwrap_or("?"))
                })
                .collect::<Vec<_>>()
                .join(", "),
            None if x("prompt").is_empty() => "Prompt".into(),
            None => x("prompt"),
        },
        "PostToolUse" => format!("Done: {}", doing()),
        "PostToolUseFailure" => format!("Failed: {}: {}", doing(), x("error")),
        "PermissionRequest" => format!("Needs your approval: {}", doing()),
        "PermissionDenied" => format!("Denied: {}", doing()),
        "Notification" => x("message"),
        "SubagentStart" => "Agent started".into(),
        "SubagentStop" => "Agent finished".into(),
        "Stop" => "Finished its turn".into(),
        "StopFailure" => format!("API error: {}", e.label.as_deref().unwrap_or("unknown")),
        "SessionStart" => format!("Session {}", e.label.as_deref().unwrap_or("start")),
        "SessionEnd" => "Session ended".into(),
        "PreCompact" => "Compacting its context".into(),
        "PostCompact" => "Context compacted".into(),
        _ => doing(),
    }
}

pub(super) fn draw_stream(f: &mut Frame, app: &App, area: Rect) {
    let kind = LOG_KINDS[app.log_kind];
    let only = app
        .log_session_only
        .then(|| app.selected_session().map(|s| s.id.as_str()))
        .flatten();
    let by: HashMap<&str, &Session> = app.sessions.iter().map(|s| (s.id.as_str(), s)).collect();
    let agents: HashMap<(&str, &str), String> = app
        .sessions
        .iter()
        .flat_map(|s| {
            s.subagents()
                .map(|a| ((s.id.as_str(), a.id.as_str()), agent_name(a)))
        })
        .collect();
    let fl = app.filter.to_lowercase();
    let w = area.width as usize;
    let scope = match only.and_then(|id| by.get(id)) {
        Some(s) => format!("{} only", session_name(s)),
        None => "every session".into(),
    };
    let head = Line::from(vec![
        Span::styled(format!(" {kind}"), bold(ACCENT)),
        Span::styled(format!("  {scope}"), dim()),
    ]);
    let room = area.height.saturating_sub(1) as usize;
    let mut lines: Vec<Line> = app
        .events
        .iter()
        .rev()
        .filter(|e| e.event != "PostToolUse" || kind != "all") // ✓ lines halve the signal
        .filter(|e| e.agent_type.as_deref() != Some("") || app.cfg.show_internal)
        .filter(|e| log_kind_ok(kind, e))
        .filter(|e| only.is_none_or(|id| e.session_id == id))
        .filter_map(|e| {
            let s = by.get(e.session_id.as_str())?;
            let who = match &e.agent_id {
                Some(a) => agents
                    .get(&(e.session_id.as_str(), a.as_str()))
                    .cloned()
                    .unwrap_or_default(),
                None => "main".into(),
            };
            let what = event_text(e).replace(&format!("{}/", s.cwd), "");
            let name = session_name(s);
            let hay = format!("{name} {who} {what}").to_lowercase();
            if !hay.contains(&fl) {
                return None;
            }
            let (g, gs) = glyph(e);
            let pad = |s: &str, n: usize| {
                let l = cut(Line::raw(s.to_string()), n);
                let gap = " ".repeat(n - l.width());
                format!("{l}{gap}  ")
            };
            let col = if w < 90 { 12 } else { 22 };
            Some(cut(
                Line::from(vec![
                    Span::styled(format!(" {}  ", clock(e.ts)), fg(FAINT)),
                    Span::styled(pad(&name, col), fg(scolor(&s.id))),
                    Span::styled(pad(&who, col), dim()),
                    Span::styled(format!("{g} "), gs),
                    Span::raw(what),
                ]),
                w,
            ))
        })
        .take(room)
        .collect();
    if lines.is_empty() {
        lines.push(Line::styled(" Nothing here yet", dim()));
    }
    lines.push(head);
    lines.reverse();
    text(f, lines, area);
}

// ── footer and popups ────────────────────────────────────────────────────────────────────

pub(super) fn draw_footer(f: &mut Frame, app: &App, area: Rect) {
    let w = area.width as usize;
    if app.editing {
        let l = Line::from(vec![
            Span::styled(" Filter ", bold(ACCENT)),
            Span::raw(app.filter.clone()),
            Span::styled("▏", fg(ACCENT)),
            Span::styled("  enter keep · esc clear", dim()),
        ]);
        return text(f, vec![cut(l, w)], area);
    }
    if let Some((msg, _)) = app.toast.as_ref().filter(|(_, at)| app.now - at < 6_000) {
        let l = Line::styled(format!(" {msg}"), bold(WARN));
        return text(f, vec![cut(l, w)], area);
    }
    let keys: &[(&str, &str)] = match (app.tab, app.focus) {
        _ if app.terminal_shown() => {
            &[("type", "goes to Claude Code"), ("^q", "back to agentdash")]
        }
        (Tab::Map, Focus::List) if app.map.panel.is_some() => &[
            ("↑↓", "choose"),
            ("enter", "see that moment"),
            ("t", "next tool"),
            ("esc", "close"),
            ("l", "live"),
        ],
        (Tab::Map, Focus::List) => &[
            ("click", "anything"),
            ("↑↓", "agents"),
            ("enter", "talk"),
            ("t", "tools"),
            ("tab", "next session"),
            ("r", "replay"),
            ("←→", "back in time"),
            ("z", "zoom"),
            ("a g", "its terminal"),
            ("?", "help"),
            ("q", "quit"),
        ],
        (Tab::Map | Tab::List, Focus::Chat) => &[
            ("enter", "send"),
            ("/", "commands"),
            ("^t", "its terminal"),
            ("esc", "back"),
            ("↑↓ pgup pgdn", "scroll"),
            ("^o", "full output"),
            ("tab", "next agent"),
            ("^x", "take back"),
            ("alt-enter", "new line"),
        ],
        (Tab::List, Focus::List) => &[
            ("↑↓", "select"),
            ("enter", "open chat"),
            ("←→", "fold"),
            ("n", "next waiting"),
            ("/", "filter"),
            ("s", "finished"),
            ("i", "details"),
            ("?", "help"),
            ("q", "quit"),
        ],
        (Tab::Stream, _) => &[
            ("f", "kind"),
            ("t", "this session only"),
            ("/", "filter"),
            ("1", "map"),
            ("q", "quit"),
        ],
        (Tab::Usage, _) => &[
            ("click", "a session or a request"),
            ("t", "5 hours / 24 hours"),
            ("f", "let Claude fix it"),
            ("r", "ask again"),
            ("1", "map"),
            ("q", "quit"),
        ],
    };
    let mut spans = vec![];
    if !app.filter.is_empty() {
        spans.push(Span::styled(format!(" filter: {} ", app.filter), RAISED));
    }
    for (k, d) in keys {
        spans.push(Span::styled(format!(" {k}"), bold(ACCENT)));
        spans.push(Span::styled(format!(" {d}  "), dim()));
    }
    text(f, vec![cut(spans.into(), w)], area);
}

pub(super) fn popup(f: &mut Frame, title: &str, lines: Vec<Line<'static>>, max_w: u16) {
    let all = f.area();
    let w = max_w.min(all.width);
    let wrapped: Vec<Line> = lines
        .into_iter()
        .flat_map(|l| chat::wrap(l, w.saturating_sub(4) as usize))
        .collect();
    let h = (wrapped.len() as u16).saturating_add(2).min(all.height);
    let r = Rect::new((all.width - w) / 2, (all.height - h) / 2, w, h);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(fg(ACCENT))
        .title(Line::styled(format!(" {title} "), bold(ACCENT)))
        .title(Line::styled(" esc close ", dim()).right_aligned());
    let inner = block.inner(r);
    f.render_widget(Clear, r);
    f.render_widget(block, r);
    let inner = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );
    text(f, wrapped, inner.intersection(r));
}

pub(super) fn kv(k: &str, v: impl Into<String>) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{k:>14}  "), dim()),
        Span::raw(v.into()),
    ])
}

pub(super) fn draw_detail(f: &mut Frame, app: &App) {
    let Some(r) = app.selected_row() else {
        return;
    };
    let s = &app.sessions[r.session];
    let a = &r.agent;
    let t = &r.totals;
    let (g, gc) = mark(a.status, app.now);
    let or_none = |s: &Option<String>| s.clone().unwrap_or_else(|| "none".into());
    let mut l = vec![
        Line::styled(r.name.clone(), Style::new().bold()),
        Line::from(vec![
            Span::styled(format!("{g} {}", a.doing), fg(gc)),
            Span::styled(format!("  {}", elapsed(app.now - a.since)), dim()),
        ]),
        Line::raw(""),
        kv(
            "tokens",
            format!(
                "{} total: {} in, {} out, {} cache read, {} cache write",
                human(t.total()),
                human(t.input),
                human(t.output),
                human(t.cache_read),
                human(t.cache_write)
            ),
        ),
        kv(
            "work",
            format!(
                "{} API turns, {} tool calls, {} compactions",
                t.turns, t.tools, t.compactions
            ),
        ),
        kv(
            "cost",
            r.cost.map_or_else(
                || "no prices in config.toml".into(),
                |c| format!("${c:.4} estimated"),
            ),
        ),
    ];
    let win = window_for(&a.totals, app.cfg.context_window).max(1);
    l.push(kv(
        "context",
        format!(
            "{} of {} ({}%)",
            human(a.totals.context),
            human(win),
            a.totals.context * 100 / win
        ),
    ));
    if let Some(n) = a.reported.tokens.filter(|_| !r.master) {
        l.push(kv(
            "reported",
            format!("{} (final context, not the total)", human(n)),
        ));
    }
    let model = if t.model.is_empty() {
        &s.model
    } else {
        &t.model
    };
    l.push(kv("model", model.clone()));
    l.push(kv("folder", s.cwd.clone()));
    l.push(kv("session", s.id.clone()));
    l.push(kv("resume", format!("claude --resume {}", s.id)));
    if !r.master {
        l.push(kv("agent id", a.id.clone()));
        l.push(kv("launched by", or_none(&a.tool_use_id)));
        l.push(kv(
            "linked by",
            if a.linked_by.is_empty() {
                "no Agent call seen"
            } else {
                a.linked_by
            },
        ));
    }
    l.push(kv("transcript", or_none(&a.transcript)));
    if let Some(p) = &a.prompt {
        l.push(kv("prompt", p.clone()));
    }
    for al in &a.alerts {
        l.push(Line::styled(format!("{:>14}  {al}", "!"), fg(WARN)));
    }
    popup(f, "Details", l, 110);
}

pub(super) fn draw_help(f: &mut Frame) {
    let h = |t: &'static str| Line::styled(t, bold(ACCENT));
    let mut l = vec![h("On the map")];
    let keys = |l: &mut Vec<Line<'static>>, ks: &[(&str, &str)]| {
        l.extend(ks.iter().map(|(k, d)| kv(k, *d)));
    };
    keys(
        &mut l,
        &[
            (
                "point",
                "what it is, who uses it, how long it usually takes",
            ),
            (
                "click",
                "an agent to talk, a tool for its calls, You for your requests",
            ),
            (
                "timeline",
                "click or drag to go back in time, wheel to zoom, wheel over the names to scroll",
            ),
            ("tab", "next session"),
            ("t", "through the tools, ↑↓ enter to see a moment"),
            ("r R", "replay your last request, or the whole session"),
            ("space ← →", "pause or play, step through time"),
            ("+ - z Z", "replay speed, timeline length"),
            ("T", "more or fewer agents on the timeline"),
            ("l", "back to live"),
            ("a g", "answer in its terminal here, or go there (in Rex)"),
        ],
    );
    l.push(Line::raw(""));
    l.push(h("Everywhere"));
    keys(
        &mut l,
        &[
            ("1 2 3 4", "map, list, stream, usage"),
            ("↑ ↓", "move"),
            ("enter / click", "open the conversation"),
            ("n", "jump to the next agent waiting for you"),
            ("/", "filter by project, agent, status or activity"),
            ("← →", "in the list: fold, unfold; g G first, last"),
            ("s", "show or hide finished sessions"),
            ("i", "exact tokens, ids, paths, resume command"),
            ("p", "pause"),
            ("e", "export the session to ~/.claude/agentdash/exports"),
            ("b", "stop / allow new agents for the session"),
        ],
    );
    l.push(Line::raw(""));
    l.push(h("In a conversation"));
    keys(
        &mut l,
        &[
            ("type, enter", "send a message to that agent"),
            (
                "/  ^t",
                "Claude Code's commands; its terminal, here (in Rex)",
            ),
            ("alt-enter ^j", "new line"),
            ("^x", "take back a message that is still queued"),
            ("tab ^n ^p", "next / previous agent"),
            ("^o", "full tool output and thinking"),
            ("pgup pgdn end", "scroll, back to the latest"),
            ("esc", "back"),
        ],
    );
    l.push(Line::raw(""));
    l.push(h("What the marks mean"));
    for (st, d) in [
        (Status::Running, "working"),
        (
            Status::Waiting,
            "needs you: a permission, a question, a plan",
        ),
        (Status::Idle, "its turn is over, it is your turn"),
        (Status::Done, "finished"),
        (Status::Failed, "failed, or could not start"),
        (Status::Stopped, "stopped by you"),
        (Status::Stale, "no signal: the process is gone or silent"),
    ] {
        let (g, c) = mark(st, 0);
        l.push(Line::from(vec![
            Span::styled(format!("{g:>14}  "), fg(c)),
            Span::raw(d),
        ]));
    }
    l.push(Line::raw(""));
    l.push(Line::styled(
        "To select text with the mouse, hold option (macOS) or shift while dragging.",
        dim(),
    ));
    popup(f, "Help", l, 78);
}
