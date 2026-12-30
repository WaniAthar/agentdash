//! Tool calls as things with a start, an end and an outcome, and what can be told from them:
//! where each one works, how long it usually takes, what came of each request.
use crate::activity;
use crate::db::Event;
use std::collections::HashSet;

/// The places on the map.
pub const STATIONS: [&str; 8] = [
    "You", "Web", "Files", "Search", "Tests", "Shell", "Git", "Tools",
];
pub const YOU: usize = 0;
pub const WEB: usize = 1;
pub const FILES: usize = 2;
pub const SEARCH: usize = 3;
pub const TESTS: usize = 4;
pub const SHELL: usize = 5;
pub const GIT: usize = 6;
pub const TOOLS: usize = 7;

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    id: String,
    pub agent: Option<String>,
    /// None: it goes to another agent (a launch, a message, a report).
    pub station: Option<usize>,
    pub tool: String,
    pub label: String,
    /// In plain words.
    pub text: String,
    pub start: i64,
    pub end: Option<i64>,
    /// Why it failed.
    pub failed: Option<String>,
    /// Ended without a result: interrupted, or its turn was over.
    pub cut: bool,
    /// It had to ask you: from when, until when.
    pub asked: Option<(i64, Option<i64>)>,
}

impl Call {
    /// Time spent on it, without the time it waited for you.
    pub fn worked(&self, now: i64) -> i64 {
        let end = self.end.unwrap_or(now);
        let yours = self.asked.map_or(0, |(a, b)| b.unwrap_or(end) - a);
        (end - self.start - yours).max(0)
    }
    fn finish(&mut self, ts: i64, took: Option<i64>) {
        self.end = Some(ts);
        if let Some((from, until @ None)) = &mut self.asked {
            *until = Some((ts - took.unwrap_or(0)).max(*from));
        }
    }
    fn cut(&mut self, ts: i64) {
        self.cut = true;
        self.finish(ts, None);
    }
}

pub fn station(tool: &str, label: Option<&str>) -> Option<usize> {
    Some(match tool {
        "Agent" | "Task" | "SendMessage" | "SubagentHandback" => return None,
        "AskUserQuestion" | "ExitPlanMode" => YOU,
        "Read" | "NotebookRead" => FILES,
        _ if edits(tool) => FILES,
        "Grep" | "Glob" => SEARCH,
        "WebFetch" | "WebSearch" => WEB,
        "Bash" | "PowerShell" | "Monitor" => match activity::tool(tool, label).verb.as_str() {
            "Running tests" => TESTS,
            "Using git" | "Using GitHub" => GIT,
            "Fetching data" | "Installing packages" => WEB,
            "Searching code" | "Finding files" => SEARCH,
            _ => SHELL,
        },
        _ => TOOLS,
    })
}

pub fn edits(tool: &str) -> bool {
    matches!(tool, "Edit" | "MultiEdit" | "Write" | "NotebookEdit")
}

/// A prompt typed by the user. Reports from background agents and messages from other agents
/// arrive as prompts too, even in the middle of a turn.
pub fn typed(e: &Event) -> bool {
    let text = e.extra["prompt"].as_str().unwrap_or("").trim_start();
    e.event == "UserPromptSubmit"
        && !e.extra["notifications"].is_array()
        && !text.starts_with("<agent-message")
}

/// Every tool call in the events of one session, oldest first.
pub fn calls(events: &[Event]) -> Vec<Call> {
    let mut out: Vec<Call> = vec![];
    // the few that are still running
    let mut open: Vec<usize> = vec![];
    let mut cwd = String::new();
    for e in events {
        if e.agent_type.as_deref() == Some("") {
            continue; // Claude Code's own helpers
        }
        if let Some(c) = e.cwd.as_ref().filter(|_| cwd.is_empty()) {
            cwd = format!("{c}/");
        }
        let agent = e.agent_id.as_deref();
        let tool = e.tool.as_deref().unwrap_or("");
        let label = || e.label.as_deref().unwrap_or("").replace(&cwd, "");
        let same = |c: &Call| c.agent.as_deref() == agent && c.tool == tool && c.label == label();
        match e.event.as_str() {
            "PreToolUse" => {
                let blocked = e.extra["blocked"].as_str().map(String::from);
                let station = station(tool, e.label.as_deref());
                let about = e.extra["about"].as_str();
                if blocked.is_none() {
                    open.push(out.len());
                }
                out.push(Call {
                    id: e.tool_use_id.clone().unwrap_or_default(),
                    agent: e.agent_id.clone(),
                    station,
                    tool: tool.into(),
                    text: about
                        .filter(|a| !a.is_empty())
                        .map_or_else(|| activity::tool(tool, Some(&label())).text(), String::from),
                    label: label(),
                    start: e.ts,
                    end: blocked.is_some().then_some(e.ts),
                    failed: blocked,
                    cut: false,
                    asked: (station == Some(YOU)).then_some((e.ts, None)),
                });
            }
            "PermissionRequest" => {
                let at = open.iter().rev().find(|i| same(&out[**i]));
                if let Some(&i) = at {
                    out[i].asked.get_or_insert((e.ts, None));
                }
            }
            "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
                let id = e.tool_use_id.as_deref().unwrap_or("");
                let at = open
                    .iter()
                    .position(|i| out[*i].id == id)
                    .or_else(|| open.iter().position(|i| id.is_empty() && same(&out[*i])));
                let Some(at) = at else { continue };
                let c = &mut out[open.remove(at)];
                c.finish(e.ts, e.extra["duration_ms"].as_i64());
                match e.event.as_str() {
                    "PermissionDenied" => c.failed = Some("denied".into()),
                    "PostToolUseFailure" if e.extra["interrupt"] == true => c.cut = true,
                    "PostToolUseFailure" => {
                        let why = e.extra["error"].as_str().unwrap_or("");
                        c.failed = Some(if why.is_empty() { "failed" } else { why }.into());
                    }
                    _ => {}
                }
            }
            "SessionEnd" => open.drain(..).for_each(|i| out[i].cut(e.ts)),
            "UserPromptSubmit" if !typed(e) => {}
            "Stop" | "StopFailure" | "SubagentStop" | "UserPromptSubmit" => open.retain(|&i| {
                let over = out[i].agent.as_deref() == agent;
                if over {
                    out[i].cut(e.ts);
                }
                !over
            }),
            _ => {}
        }
    }
    out
}

/// How long a call like this one takes: the median of earlier runs, if there are at least
/// two and it is long enough to be worth saying.
pub fn usual(all: &[Call], c: &Call) -> Option<i64> {
    let median = |same: &dyn Fn(&Call) -> bool| {
        let mut v: Vec<i64> = all
            .iter()
            .filter(|x| x.end.is_some_and(|e| e <= c.start) && !x.cut && same(x))
            .map(|x| x.worked(0))
            .collect();
        v.sort_unstable();
        let m = v.len() / 2;
        let mid = match v.len() {
            0 | 1 => return None,
            n if n % 2 == 1 => v[m],
            _ => (v[m - 1] + v[m]) / 2,
        };
        Some(mid).filter(|ms| *ms >= 2_000)
    };
    // two long commands that only start the same are not the same
    let whole = !c.label.is_empty() && !c.label.ends_with('…');
    let same = |x: &Call| x.tool == c.tool && x.label == c.label && (whole || x.text == c.text);
    median(&same).or_else(|| {
        // test commands vary a little every time
        (c.station == Some(TESTS)).then(|| median(&|x| x.station == Some(TESTS)))?
    })
}

/// One thing you asked for, and what came of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub prompt: String,
    pub start: i64,
    pub open: bool,
    /// Time it was being worked on.
    pub took: i64,
    /// Part of that spent in tools, and waiting for you.
    pub tools: i64,
    pub waited: i64,
    pub calls: usize,
    pub failed: usize,
    /// Files changed.
    pub files: usize,
    /// How the last test run went.
    pub tests: Option<bool>,
}

/// Length covered by possibly overlapping stretches.
fn covered(mut v: Vec<(i64, i64)>) -> i64 {
    v.sort_unstable();
    let (mut sum, mut upto) = (0, i64::MIN);
    for (a, b) in v {
        sum += (b - a.max(upto)).max(0);
        upto = upto.max(b);
    }
    sum
}

/// When the main agent was at work. A tool call is proof of it, whatever was said before:
/// a resumed session can go on without any other sign.
pub fn work(events: &[Event]) -> Vec<(i64, Option<i64>)> {
    let mut out: Vec<(i64, Option<i64>)> = vec![];
    for e in events.iter().filter(|e| e.agent_id.is_none()) {
        let open = out.last_mut().filter(|w| w.1.is_none());
        match (e.event.as_str(), open) {
            ("UserPromptSubmit" | "PreToolUse", None) => out.push((e.ts, None)),
            ("Stop" | "StopFailure" | "SessionEnd", Some(w)) => w.1 = Some(e.ts),
            _ => {}
        }
    }
    out
}

/// What you asked in one session, oldest first.
pub fn turns(events: &[Event], calls: &[Call], now: i64) -> Vec<Turn> {
    let work = work(events);
    let mut out: Vec<Turn> = events
        .iter()
        .filter(|e| e.agent_id.is_none() && typed(e))
        .map(|e| Turn {
            prompt: e.extra["prompt"].as_str().unwrap_or("").into(),
            start: e.ts,
            open: false,
            took: 0,
            tools: 0,
            waited: 0,
            calls: 0,
            failed: 0,
            files: 0,
            tests: None,
        })
        .collect();
    let next: Vec<i64> = out.iter().skip(1).map(|t| t.start).collect();
    for (i, t) in out.iter_mut().enumerate() {
        let until = next.get(i).copied().unwrap_or(i64::MAX);
        t.open = until == i64::MAX && work.last().is_some_and(|w| w.1.is_none());
        t.took = work
            .iter()
            .map(|(a, b)| b.unwrap_or(now).min(until) - (*a).max(t.start))
            .filter(|ms| *ms > 0)
            .sum();
        let mine = || calls.iter().filter(|c| (t.start..until).contains(&c.start));
        let asks = |c: &Call| c.asked.map(|(a, b)| (a, b.unwrap_or(c.end.unwrap_or(now))));
        let all = covered(mine().map(|c| (c.start, c.end.unwrap_or(now))).collect());
        t.waited = covered(mine().filter_map(asks).collect()).min(t.took);
        t.tools = (all - t.waited).clamp(0, t.took - t.waited);
        t.calls = mine().count();
        t.failed = mine().filter(|c| c.failed.is_some()).count();
        t.files = mine()
            .filter(|c| edits(&c.tool) && c.failed.is_none())
            .map(|c| c.label.as_str())
            .collect::<HashSet<_>>()
            .len();
        t.tests = mine()
            .filter(|c| c.station == Some(TESTS) && c.end.is_some() && !c.cut)
            .max_by_key(|c| c.end)
            .map(|c| c.failed.is_none());
    }
    out
}
