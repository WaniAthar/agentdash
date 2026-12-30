//! A transcript file as a conversation. Read live from Claude Code's own file, redacted,
//! and never written anywhere. The format is not a public API: unknown lines are skipped.
use crate::activity;
use crate::hook::{tag, tool_label};
use crate::redact::{redact, safe};
use crate::transcript::millis;
use ratatui::prelude::*;
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Longer transcripts are shown from this many bytes before the end.
pub const MAX_READ: u64 = 8 * 1024 * 1024;
const MAX_TEXT: usize = 20_000;
const MAX_LINES: usize = 40;
const SHORT_LINES: usize = 3;

pub const DIM: Color = Color::Indexed(245);
pub const FAINT: Color = Color::Indexed(240);
pub const ACCENT: Color = Color::Indexed(111);
pub const SUB: Color = Color::Indexed(176);
pub const OK: Color = Color::Indexed(114);
pub const WARN: Color = Color::Indexed(221);
pub const BAD: Color = Color::Indexed(203);
/// Raised surface (your messages, the selected row): sets both colors, so it reads the
/// same on dark and light terminals.
pub const RAISED: Style = Style::new().bg(Color::Indexed(237)).fg(Color::Indexed(255));

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub name: String,
    pub label: String,
    /// The full command, when `label` is the agent's description of it.
    pub command: Vec<String>,
    /// `- old` / `+ new` lines of an edit.
    pub diff: Vec<String>,
    pub diff_total: usize,
    pub result: Option<Outcome>,
    /// The agent is over: a missing result will not come any more.
    pub abandoned: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub ok: bool,
    pub lines: Vec<String>,
    pub total: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    User(String),
    /// Typed in the dashboard: text, and where it is now.
    Sent(String, String),
    Thinking(String),
    Text(String),
    Tool(Tool),
    Note(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub ts: i64,
    pub item: Item,
}

#[derive(Debug, Default)]
pub struct Chat {
    pub entries: Vec<Entry>,
    /// The start of the file was too far back to load.
    pub skipped: bool,
    /// Paths under this directory are shown relative to it.
    pub cwd: String,
    /// Changes whenever `entries` does.
    pub rev: u64,
    offset: u64,
    ino: u64,
    open: HashMap<String, usize>,
}

impl Chat {
    pub fn new(cwd: String) -> Chat {
        Chat {
            cwd,
            ..Chat::default()
        }
    }

    /// Read what was appended since last time. True if the conversation changed.
    pub fn poll(&mut self, path: &Path) -> bool {
        let Ok(meta) = fs::metadata(path) else {
            return false;
        };
        if meta.len() < self.offset || (self.ino != 0 && meta.ino() != self.ino) {
            *self = Chat {
                cwd: std::mem::take(&mut self.cwd),
                rev: self.rev + 1,
                ..Chat::default()
            };
        }
        self.ino = meta.ino();
        if meta.len() == self.offset {
            return false;
        }
        let from = self.offset.max(meta.len().saturating_sub(MAX_READ));
        let mut buf = Vec::new();
        let read = File::open(path).and_then(|mut f| {
            f.seek(SeekFrom::Start(from))?;
            f.read_to_end(&mut buf)
        });
        if read.is_err() {
            return false;
        }
        let mut start = 0;
        if from > self.offset {
            // landed in the middle of a line
            let Some(nl) = buf.iter().position(|&b| b == b'\n') else {
                return false;
            };
            start = nl + 1;
            self.skipped = true;
        }
        let rev = self.rev;
        let n = self.feed(&buf[start..]);
        self.offset = from + (start + n) as u64;
        self.rev != rev
    }

    /// Consume complete lines; returns bytes consumed.
    pub fn feed(&mut self, buf: &[u8]) -> usize {
        let Some(end) = buf.iter().rposition(|&b| b == b'\n') else {
            return 0;
        };
        for line in buf[..end].split(|&b| b == b'\n') {
            if let Ok(v) = serde_json::from_slice::<Value>(line) {
                self.line(&v);
            }
        }
        end + 1
    }

    /// The agent is over: calls without a result are not running.
    pub fn settle(&mut self) {
        for e in &mut self.entries {
            if let Item::Tool(t) = &mut e.item {
                if t.result.is_none() && !t.abandoned {
                    t.abandoned = true;
                    self.rev += 1;
                }
            }
        }
    }

    fn push(&mut self, v: &Value, item: Item) {
        let ts = millis(v).unwrap_or_else(|| self.entries.last().map_or(0, |e| e.ts));
        self.entries.push(Entry { ts, item });
        self.rev += 1;
    }

    fn line(&mut self, v: &Value) {
        let c = &v["message"]["content"];
        match v["type"].as_str() {
            Some("assistant") => {
                for b in c.as_array().into_iter().flatten() {
                    self.assistant(v, b);
                }
            }
            Some("user") if v["isCompactSummary"] == true => {}
            Some("user") => {
                let hidden = v["isMeta"] == true;
                let from = &v["origin"];
                if from["kind"] == "peer" {
                    return self.peer(v, from, &flatten(c));
                }
                if let Some(t) = c.as_str() {
                    self.user(v, t, hidden);
                }
                for b in c.as_array().into_iter().flatten() {
                    match b["type"].as_str() {
                        Some("tool_result") => self.result(b),
                        Some("text") => self.user(v, b["text"].as_str().unwrap_or(""), hidden),
                        Some("image") if !hidden => self.push(v, Item::User("[image]".into())),
                        _ => {}
                    }
                }
            }
            Some("system") if v["subtype"] == "compact_boundary" => {
                self.push(v, Item::Note("Context compacted".into()));
            }
            // a command that ran in the terminal, and what it printed
            Some("system") if v["subtype"] == "local_command" => {
                self.user(v, v["content"].as_str().unwrap_or(""), false);
            }
            Some("system") if v["level"] == "warning" => {
                let t = safe(&clean(v["content"].as_str().unwrap_or("")), 200);
                self.push(v, Item::Note(t));
            }
            Some("attachment") if v["attachment"]["type"] == "queued_command" => {
                let a = &v["attachment"];
                let t = flatten(&a["prompt"]);
                if a["origin"]["kind"] == "peer" {
                    self.peer(v, &a["origin"], &t);
                } else {
                    // hidden: the parent's prompt, copied into its subagent's file
                    self.user(v, &t, a["isMeta"] == true);
                }
            }
            _ => {}
        }
    }

    /// Another agent speaking: a subagent's final report, or a message between sessions.
    fn peer(&mut self, v: &Value, from: &Value, raw: &str) {
        let (who, t) = match from["handbackReportText"].as_str() {
            Some(t) => ("Report from an agent", t),
            None => (
                "Message from another agent",
                from["body"].as_str().unwrap_or(raw),
            ),
        };
        let t = safe(&clean(t), 300);
        self.push(v, Item::Note(format!("{who}: {t}")));
    }

    fn user(&mut self, v: &Value, t: &str, hidden: bool) {
        let t = t.trim();
        if t.starts_with("<task-notification>") {
            let s = tag(t, "summary").or(tag(t, "status")).unwrap_or("update");
            if s == "Stop hook feedback" {
                return; // how our own messages wake it; the message itself is shown
            }
            return self.push(v, Item::Note(safe(&clean(s), 200)));
        }
        if hidden {
            return;
        }
        if t.starts_with("<local-command") {
            let out = tag(t, "local-command-stdout").or(tag(t, "local-command-stderr"));
            let out = long(out.unwrap_or("").trim_matches('\n'));
            if !out.trim().is_empty() {
                self.push(v, Item::Text(format!("```\n{out}\n```")));
            }
            return;
        }
        if t.starts_with("[Request interrupted") {
            return self.push(v, Item::Note("Interrupted".into()));
        }
        if let Some(cmd) = tag(t, "command-name") {
            let s = format!("{cmd} {}", tag(t, "command-args").unwrap_or(""));
            return self.push(v, Item::User(long(s.trim())));
        }
        let mut rest = t.to_string();
        while let Some(a) = rest.find("<system-reminder>") {
            let end = rest[a..].find("</system-reminder>");
            let b = end.map_or(rest.len(), |e| a + e + "</system-reminder>".len());
            rest.replace_range(a..b, "");
        }
        if !rest.trim().is_empty() {
            self.push(v, Item::User(long(rest.trim())));
        }
    }

    fn assistant(&mut self, v: &Value, b: &Value) {
        match b["type"].as_str() {
            Some("text") => {
                let t = long(b["text"].as_str().unwrap_or("").trim());
                if !t.is_empty() {
                    self.push(v, Item::Text(t));
                }
            }
            Some("thinking" | "redacted_thinking") => {
                let t = long(b["thinking"].as_str().unwrap_or("").trim());
                match self.entries.last_mut().map(|e| &mut e.item) {
                    Some(Item::Thinking(old)) => {
                        if !t.is_empty() {
                            *old = format!("{old}\n{t}").trim().to_string();
                            self.rev += 1;
                        }
                    }
                    _ => self.push(v, Item::Thinking(t)),
                }
            }
            Some("tool_use") => {
                let name = b["name"].as_str().unwrap_or("");
                let input = &b["input"];
                if name == "SubagentHandback" {
                    // a subagent's final report is the input of this call
                    let report = input
                        .as_object()
                        .into_iter()
                        .flat_map(|o| o.values().filter_map(Value::as_str))
                        .max_by_key(|s| s.len());
                    let report = Item::Text(long(report.unwrap_or("").trim()));
                    // often said once in plain text already
                    if self.entries.last().is_some_and(|e| e.item == report) {
                        return;
                    }
                    return self.push(v, report);
                }
                let (diff, diff_total) = diff(name, input);
                let about = input["description"].as_str().map(|d| safe(d, 200));
                let cmd = input["command"].as_str().filter(|_| about.is_some());
                let tool = Tool {
                    name: if name.starts_with("mcp__") {
                        activity::tool(name, None).text()
                    } else {
                        clean(name)
                    },
                    label: match about.filter(|_| cmd.is_some()) {
                        Some(a) => clean(&a),
                        None => self.rel(&clean(&call_label(name, input))),
                    },
                    command: cmd
                        .map(|c| long(c).lines().take(MAX_LINES).map(clip).collect())
                        .unwrap_or_default(),
                    diff,
                    diff_total,
                    result: None,
                    abandoned: false,
                };
                if let Some(id) = b["id"].as_str() {
                    self.open.insert(id.into(), self.entries.len());
                }
                self.push(v, Item::Tool(tool));
            }
            _ => {}
        }
    }

    fn rel(&self, s: &str) -> String {
        if self.cwd.is_empty() {
            s.into()
        } else {
            s.replace(&format!("{}/", self.cwd), "")
        }
    }

    fn result(&mut self, b: &Value) {
        let Some(i) = b["tool_use_id"]
            .as_str()
            .and_then(|id| self.open.remove(id))
        else {
            return;
        };
        let mut text = self.rel(&long(flatten(&b["content"]).trim_end()));
        if text.starts_with("Async agent launched successfully") {
            text = "Working in the background".into();
        }
        if let Some(Entry {
            item: Item::Tool(t),
            ..
        }) = self.entries.get_mut(i)
        {
            let lines: Vec<&str> = text.lines().collect();
            t.result = Some(Outcome {
                ok: b["is_error"] != true,
                total: lines.len(),
                lines: lines.iter().take(MAX_LINES).map(|l| clip(l)).collect(),
            });
            self.rev += 1;
        }
    }
}

/// String content, or the text of a list of content blocks.
fn flatten(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(a) => a
            .iter()
            .filter_map(|b| match b["type"].as_str() {
                Some("text") => b["text"].as_str().map(String::from),
                Some(other) => Some(format!("[{other}]")),
                None => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn call_label(name: &str, input: &Value) -> String {
    if let Some(cmd) = input["command"].as_str() {
        return safe(cmd, 300);
    }
    tool_label(name, input).unwrap_or_else(|| {
        let args = input.as_object().into_iter().flatten();
        let args: Vec<String> = args
            .filter_map(|(k, v)| match v {
                Value::String(s) => Some(format!("{k}: {}", clean(s))),
                Value::Number(n) => Some(format!("{k}: {n}")),
                _ => None,
            })
            .collect();
        safe(&args.join(", "), 160)
    })
}

fn diff(name: &str, input: &Value) -> (Vec<String>, usize) {
    let mut out = vec![];
    let mut add = |sign: char, v: &Value| {
        if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
            out.extend(long(s).lines().map(|l| format!("{sign} {}", clip(l))));
        }
    };
    match name {
        "Edit" => {
            add('-', &input["old_string"]);
            add('+', &input["new_string"]);
        }
        "MultiEdit" => {
            for e in input["edits"].as_array().into_iter().flatten() {
                add('-', &e["old_string"]);
                add('+', &e["new_string"]);
            }
        }
        "Write" => add('+', &input["content"]),
        _ => {}
    }
    let n = out.len();
    out.truncate(MAX_LINES);
    (out, n)
}

// ── text ─────────────────────────────────────────────────────────────────────────────────

fn clip(l: &str) -> String {
    if l.chars().count() > 400 {
        l.chars().take(399).chain(['…']).collect()
    } else {
        l.into()
    }
}

/// Cleaned, redacted, then cut: a cut must never leave half a secret that no rule matches.
fn long(s: &str) -> String {
    let mut s = clean(s);
    let over = |s: &str, n: usize| s.char_indices().nth(n).map(|(i, _)| i);
    if let Some(i) = over(&s, MAX_TEXT * 2) {
        s.truncate(i);
    }
    let mut s = redact(&s);
    if let Some(i) = over(&s, MAX_TEXT) {
        s.truncate(i);
        s.push('…');
    }
    s
}

/// Terminal escape sequences and control characters out, tabs to spaces, newlines kept.
fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            '\u{1b}' => match it.next() {
                Some('[') => while it.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                // title, hyperlink, clipboard: up to BEL or ESC \
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    while let Some(c) = it.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && it.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            // text direction overrides can disguise what a line says
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Word wrap that keeps styles and never exceeds `width` (except a wide character in 1 column).
pub fn wrap(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    if line.width() <= width {
        return vec![line];
    }
    let mut rows: Vec<Vec<(String, Style, usize)>> = vec![vec![]];
    let mut used = 0;
    let base = line.style;
    for g in line.styled_graphemes(Style::new()) {
        let w = Span::raw(g.symbol).width();
        if used + w > width && used > 0 {
            let cur = rows.last_mut().expect("never empty");
            if g.symbol == " " {
                rows.push(vec![]);
                used = 0;
                continue;
            }
            // break after the last space, or right here
            let carry = match cur.iter().rposition(|x| x.0 == " ") {
                Some(i) => {
                    let tail = cur.split_off(i + 1);
                    cur.pop();
                    tail
                }
                None => vec![],
            };
            used = carry.iter().map(|x| x.2).sum();
            rows.push(carry);
        }
        used += w;
        rows.last_mut()
            .expect("never empty")
            .push((g.symbol.to_string(), g.style, w));
    }
    rows.into_iter()
        .map(|r| {
            let mut spans: Vec<Span<'static>> = vec![];
            for (s, st, _) in r {
                match spans.last_mut() {
                    Some(l) if l.style == st => l.content.to_mut().push_str(&s),
                    _ => spans.push(Span::styled(s, st)),
                }
            }
            Line::from(spans).style(base)
        })
        .collect()
}

/// `**bold**` and `` `code` `` inside one line.
fn inline(s: &str, base: Style) -> Vec<Span<'static>> {
    let mut out = vec![];
    let mut rest = s;
    while let Some(i) = rest.find(['`', '*']) {
        let (mark, style) = if rest[i..].starts_with('`') {
            ("`", base.fg(ACCENT))
        } else if rest[i..].starts_with("**") {
            ("**", base.add_modifier(Modifier::BOLD))
        } else {
            out.push(Span::styled(rest[..=i].to_string(), base));
            rest = &rest[i + 1..];
            continue;
        };
        let body = &rest[i + mark.len()..];
        let Some(end) = body.find(mark).filter(|e| *e > 0) else {
            out.push(Span::styled(rest[..i + mark.len()].to_string(), base));
            rest = body;
            continue;
        };
        out.push(Span::styled(rest[..i].to_string(), base));
        out.push(Span::styled(body[..end].to_string(), style));
        rest = &body[end + mark.len()..];
    }
    out.push(Span::styled(rest.to_string(), base));
    out.retain(|s| !s.content.is_empty());
    out
}

/// The markdown agents actually write: headings, bullets, code, bold. Tables stay as typed.
fn markdown(s: &str) -> Vec<Line<'static>> {
    let mut code = false;
    let mut out = vec![];
    for l in s.lines() {
        let t = l.trim_start();
        let pad = " ".repeat(l.len() - t.len());
        if t.starts_with("```") {
            code = !code;
            continue;
        }
        if code {
            out.push(Line::from(vec![
                Span::styled("▏ ", Style::new().fg(FAINT)),
                Span::styled(l.to_string(), Style::new().fg(ACCENT)),
            ]));
            continue;
        }
        let head = t.trim_start_matches('#');
        if head.len() < t.len() && head.starts_with(' ') {
            let st = Style::new().add_modifier(Modifier::BOLD);
            out.push(Line::from(inline(head.trim(), st)));
            continue;
        }
        let bullet = t.strip_prefix("- ").or_else(|| t.strip_prefix("* "));
        let mut spans = vec![Span::raw(pad)];
        if bullet.is_some() {
            spans.push(Span::styled("• ", Style::new().fg(DIM)));
        }
        spans.extend(inline(bullet.unwrap_or(t), Style::new()));
        out.push(Line::from(spans));
    }
    out
}

/// Wrap `body` under a marker: the marker on the first row, blanks under it.
fn marked(
    out: &mut Vec<Line<'static>>,
    marker: Span<'static>,
    body: Vec<Line<'static>>,
    width: usize,
) {
    let m = marker.width();
    let mut marker = Some(marker);
    for l in body {
        for mut row in wrap(l, width.saturating_sub(m)) {
            let first = marker.take().unwrap_or_else(|| Span::raw(" ".repeat(m)));
            row.spans.insert(0, first);
            out.push(row);
        }
    }
}

fn tool_lines(out: &mut Vec<Line<'static>>, t: &Tool, width: usize, expanded: bool) {
    let dim = Style::new().fg(DIM);
    let (mark, color) = match &t.result {
        Some(r) if !r.ok => ("✖ ", BAD),
        Some(_) => ("✓ ", OK),
        None if t.abandoned => ("– ", DIM),
        None => ("● ", WARN),
    };
    let mut head = vec![
        Span::styled(t.name.clone(), Style::new().add_modifier(Modifier::BOLD)),
        Span::styled(format!(" {}", t.label), dim),
    ];
    match &t.result {
        None if t.abandoned => head.push(Span::styled("  no result", dim)),
        None => head.push(Span::styled("  running", Style::new().fg(WARN))),
        _ => {}
    }
    marked(
        out,
        Span::styled(mark, Style::new().fg(color)),
        vec![Line::from(head)],
        width,
    );
    let max = if expanded { MAX_LINES } else { SHORT_LINES };
    let mut body: Vec<Line> = vec![];
    let mut more = 0;
    if expanded {
        for (i, l) in t.command.iter().enumerate() {
            let l = format!("{} {l}", if i == 0 { '$' } else { ' ' });
            body.push(Line::styled(l, Style::new().fg(ACCENT)));
        }
    }
    for l in t.diff.iter().take(max) {
        let c = if l.starts_with('-') { BAD } else { OK };
        body.push(Line::styled(l.clone(), Style::new().fg(c)));
    }
    more += t.diff_total.saturating_sub(max);
    if let Some(r) = &t.result {
        // "file updated" under a visible diff says nothing
        if t.diff.is_empty() || !r.ok {
            let st = if r.ok { dim } else { Style::new().fg(BAD) };
            body.extend(
                r.lines
                    .iter()
                    .filter(|l| expanded || !l.trim().is_empty())
                    .take(max)
                    .map(|l| Line::styled(l.clone(), st)),
            );
            more += r.total.saturating_sub(max);
        }
    }
    if more > 0 {
        body.push(Line::styled(
            format!("+{more} lines"),
            Style::new().fg(FAINT),
        ));
    }
    // collapsed output is a preview: one row per line, no wrapping
    let room = width.saturating_sub(4);
    if !expanded {
        body = body
            .into_iter()
            .filter_map(|l| {
                let cut = l.width() > room;
                let mut l = wrap(l, room.saturating_sub(1)).into_iter().next()?;
                if cut {
                    l.push_span("…");
                }
                Some(l)
            })
            .collect();
    }
    marked(
        out,
        Span::styled("  ⎿ ", Style::new().fg(FAINT)),
        body,
        width,
    );
}

/// The whole conversation as terminal rows, each at most `width` wide.
pub fn render<'a>(
    entries: impl IntoIterator<Item = &'a Entry>,
    width: usize,
    expanded: bool,
) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = vec![];
    let mut steps = false;
    for e in entries {
        // what it did between two texts stays together; words get air
        let step = matches!(e.item, Item::Tool(_) | Item::Note(_) | Item::Thinking(_));
        if !out.is_empty() && !(steps && step) {
            out.push(Line::raw(""));
        }
        steps = step;
        match &e.item {
            Item::User(t) | Item::Sent(t, _) => {
                let from = out.len();
                let body = t.lines().map(|l| Line::raw(l.to_string())).collect();
                marked(&mut out, Span::raw(" ❯ "), body, width.saturating_sub(1));
                for l in &mut out[from..] {
                    let pad = width.saturating_sub(l.width());
                    l.push_span(" ".repeat(pad));
                    l.style = RAISED;
                }
                if let Item::Sent(_, state) = &e.item {
                    let l = Line::styled(format!("   {state}"), Style::new().fg(SUB));
                    out.extend(wrap(l, width));
                }
            }
            Item::Thinking(t) => {
                let st = Style::new().fg(DIM).add_modifier(Modifier::ITALIC);
                let mut body = vec![Line::styled("Thought", st)];
                if expanded {
                    body.extend(t.lines().map(|l| Line::styled(l.to_string(), st)));
                }
                marked(&mut out, Span::styled("✻ ", st), body, width);
            }
            Item::Text(t) => {
                let dot = Span::styled("● ", Style::new().fg(ACCENT));
                marked(&mut out, dot, markdown(t), width);
            }
            Item::Tool(t) => tool_lines(&mut out, t, width, expanded),
            Item::Note(t) => {
                let st = Style::new().fg(DIM);
                let l = Line::styled(t.clone(), st);
                marked(&mut out, Span::styled("◦ ", st), vec![l], width);
            }
        }
    }
    out
}
