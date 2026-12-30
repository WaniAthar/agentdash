//! Pure model: events + transcript totals -> sessions with an agent tree. No IO.
use crate::activity;
use crate::db::Event;
use crate::hook::is_spawn;
use crate::transcript::{subagent_path, Totals};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Idle,
    Waiting,
    Compacting,
    Done,
    Failed,
    /// Killed or interrupted by the user.
    Stopped,
    Ended,
    Stale,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Idle => "idle",
            Status::Waiting => "waiting",
            Status::Compacting => "compacting",
            Status::Done => "done",
            Status::Failed => "failed",
            Status::Stopped => "stopped",
            Status::Ended => "ended",
            Status::Stale => "stale",
        }
    }
    pub fn live(self) -> bool {
        matches!(self, Status::Running | Status::Waiting | Status::Compacting)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Master,
    Sub,
    Internal,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Reported {
    /// From `<task-notification>`: the final-turn context size, not cumulative spend.
    pub tokens: Option<u64>,
    pub tool_uses: Option<u64>,
    pub duration_ms: Option<u64>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Agent {
    pub id: String,
    pub kind: Kind,
    pub agent_type: String,
    pub description: String,
    pub prompt: Option<String>,
    pub status: Status,
    /// What it is doing right now, in plain words.
    pub doing: String,
    /// Since when.
    pub since: i64,
    /// Tool calls running at this moment.
    pub in_flight: usize,
    /// Things worth a look: repeated failures, context nearly full, a very long step.
    pub alerts: Vec<String>,
    /// Tool calls seen by hooks.
    pub tools: u64,
    pub started: i64,
    pub last: i64,
    pub ended: Option<i64>,
    pub tool_use_id: Option<String>,
    pub parent: Option<String>,
    pub transcript: Option<String>,
    pub background: bool,
    pub linked_by: &'static str,
    pub reported: Reported,
    pub totals: Totals,
    pub blocked_spawns: u32,
    pub children: Vec<Agent>,
}

impl Agent {
    fn new(id: &str, kind: Kind, ts: i64) -> Agent {
        Agent {
            id: id.to_string(),
            kind,
            agent_type: String::new(),
            description: String::new(),
            prompt: None,
            status: Status::Running,
            doing: String::new(),
            since: ts,
            in_flight: 0,
            alerts: vec![],
            tools: 0,
            started: ts,
            last: ts,
            ended: None,
            tool_use_id: None,
            parent: None,
            transcript: None,
            background: false,
            linked_by: "",
            reported: Reported::default(),
            totals: Totals::default(),
            blocked_spawns: 0,
            children: vec![],
        }
    }

    /// Self and every descendant, depth first.
    pub fn walk(&self) -> Vec<&Agent> {
        let mut v = vec![self];
        for c in &self.children {
            v.extend(c.walk());
        }
        v
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Session {
    pub id: String,
    pub name: Option<String>,
    /// What to call it when its folder is not enough. Empty otherwise.
    pub label: String,
    pub cwd: String,
    pub model: String,
    pub last: i64,
    pub root: Agent,
}

impl Session {
    pub fn subagents(&self) -> impl Iterator<Item = &Agent> {
        self.root.walk().into_iter().skip(1)
    }
    pub fn running_subagents(&self) -> usize {
        self.subagents()
            .filter(|a| a.kind == Kind::Sub && a.status.live())
            .count()
    }
    /// Whole session: master transcript plus all subagent transcripts.
    pub fn totals(&self) -> Totals {
        let mut t = Totals::default();
        for a in self.root.walk() {
            t.add(&a.totals);
        }
        t.context = self.root.totals.context;
        t.model.clone_from(&self.root.totals.model);
        t
    }
}

struct Launch {
    tool_use_id: String,
    parent: Option<String>,
    subagent_type: String,
    description: String,
    prompt: Option<String>,
    background: bool,
    ts: i64,
    agent: Option<String>,
    failed: bool,
    /// Its turn is over, so if no agent ever showed up, none will.
    over: bool,
}

/// What the last transcript line was: fills the gap between two hook events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum PhaseKind {
    #[default]
    None,
    Prompt,
    Thinking,
    Text,
    Tool,
    Result,
    Interrupted,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Phase {
    pub ts: i64,
    pub kind: PhaseKind,
}

/// A session's process, from Claude Code's own registry.
#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub alive: bool,
    pub busy: Option<bool>,
    /// When `busy` last changed.
    pub since: i64,
    pub name: Option<String>,
    pub cwd: String,
}

/// Everything known beyond the hook events. All optional.
#[derive(Debug, Clone, Default)]
pub struct Ext {
    /// Transcript path -> token totals.
    pub totals: HashMap<String, Totals>,
    /// Transcript path -> last line.
    pub phases: HashMap<String, Phase>,
    /// Session id -> process.
    pub live: HashMap<String, Proc>,
    /// Agent id -> tool_use_id of the call that launched it.
    pub links: HashMap<String, String>,
    /// Context window for the "context nearly full" alert (0 = off).
    pub window: u64,
}

/// ponytail: a session that has held more than the configured window must be on a 1M
/// model. Below that we cannot tell; set `context_window` in config.toml if it matters.
pub fn window_for(t: &Totals, configured: u64) -> u64 {
    if t.peak > configured {
        configured.max(1_000_000)
    } else {
        configured
    }
}

struct Call {
    id: String,
    tool: String,
    label: Option<String>,
    about: Option<String>,
    ts: i64,
}

impl Call {
    fn new(e: &Event) -> Call {
        Call {
            id: e.tool_use_id.clone().unwrap_or_default(),
            tool: e.tool.clone().unwrap_or_default(),
            label: e.label.clone(),
            about: e.extra["about"].as_str().map(String::from),
            ts: e.ts,
        }
    }
    fn same(&self, e: &Event) -> bool {
        Some(self.tool.as_str()) == e.tool.as_deref() && self.label == e.label
    }
    /// What it does, in the agent's words if it gave any.
    fn text(&self) -> String {
        let d = activity::tool(&self.tool, self.label.as_deref());
        match self.about.as_deref().filter(|a| !a.is_empty()) {
            Some(a) => format!("{}: {a}", d.verb),
            None => d.text(),
        }
    }
    /// What it really is: for anything you are asked to approve.
    fn exact(&self) -> String {
        activity::tool(&self.tool, self.label.as_deref()).text()
    }
}

/// An agent plus what is only needed while folding its events.
struct Work {
    a: Agent,
    calls: Vec<Call>,
    /// Open questions to the user: permission prompts, AskUserQuestion, plans.
    asks: Vec<Call>,
    /// Last event that started work (prompt or tool call).
    started: i64,
    before_compact: Option<Status>,
    /// Same call failing over and over.
    failing: (String, u32),
}

impl Work {
    fn new(a: Agent) -> Work {
        Work {
            started: a.started,
            a,
            calls: vec![],
            asks: vec![],
            before_compact: None,
            failing: Default::default(),
        }
    }
    fn set(&mut self, st: Status, ts: i64) {
        self.a.status = st;
        self.a.since = ts;
        self.a.doing.clear();
        if st != Status::Running {
            self.calls.clear();
            self.asks.clear();
        }
        self.a.ended = matches!(
            st,
            Status::Done | Status::Failed | Status::Stopped | Status::Ended
        )
        .then_some(ts);
    }
    fn live(&self) -> bool {
        self.a.status.live()
    }

    /// Final wording, once every hint has been applied.
    fn describe(&mut self, cwd: &str, phase: Option<&Phase>, now: i64) {
        let a = &mut self.a;
        a.in_flight = self.calls.len();
        if a.status == Status::Running && !self.asks.is_empty() {
            a.status = Status::Waiting;
        }
        let text = match a.status {
            Status::Running => {
                if let Some(c) = self.calls.last() {
                    a.since = c.ts;
                    let more = self.calls.len() - 1;
                    let more = if more > 0 {
                        format!(" +{more}")
                    } else {
                        String::new()
                    };
                    c.text() + &more
                } else if phase.is_some_and(|p| p.kind == PhaseKind::Text && p.ts >= a.since) {
                    "Writing a reply".into()
                } else {
                    "Thinking".into()
                }
            }
            Status::Waiting => {
                let q = &self.asks[0];
                a.since = q.ts;
                match q.tool.as_str() {
                    "AskUserQuestion" | "ExitPlanMode" => q.text(),
                    "" => q.label.clone().unwrap_or_default(),
                    _ => format!("Needs your approval: {}", q.exact()),
                }
            }
            Status::Compacting => "Compacting its context".into(),
            Status::Idle => "Your turn".into(),
            Status::Done => "Finished".into(),
            Status::Failed => "Failed".into(),
            Status::Stopped => "Stopped".into(),
            Status::Ended => "Ended".into(),
            Status::Stale => "No signal".into(),
        };
        if a.doing.is_empty() {
            a.doing = text.replace(&format!("{cwd}/"), "");
        }
        if self.failing.1 >= 3 && !matches!(a.status, Status::Ended | Status::Stale) {
            let (what, n) = &self.failing;
            let what = what.replace(&format!("{cwd}/"), "");
            a.alerts.push(format!("failed {n} times in a row: {what}"));
        }
        let mins = (now - a.since) / 60_000;
        if a.status == Status::Running && !self.calls.is_empty() && mins >= 10 {
            a.alerts.push(format!("same step for {mins}m"));
        }
        if a.blocked_spawns > 0 && a.status.live() {
            a.alerts
                .push(format!("{} agent launches blocked", a.blocked_spawns));
        }
    }
}

pub fn build(events: &[Event], now: i64, stale_ms: i64, x: &Ext) -> Vec<Session> {
    let mut by: BTreeMap<&str, Vec<&Event>> = BTreeMap::new();
    for e in events {
        by.entry(e.session_id.as_str()).or_default().push(e);
    }
    let mut v: Vec<Session> = by
        .into_iter()
        .map(|(sid, evs)| session(sid, &evs, now, stale_ms, x))
        .collect();
    // Open sessions keep their place (oldest first) so rows never swap under the pointer;
    // finished ones sink, most recent first.
    v.sort_by_key(|s| {
        if matches!(s.root.status, Status::Ended | Status::Stale) {
            (1, -s.last)
        } else {
            (0, s.root.started)
        }
    });
    v
}

/// Running/waiting subagents in one session's events (used by the max-parallel guard).
pub fn running_subagents(events: &[Event], now: i64, stale_ms: i64) -> usize {
    build(events, now, stale_ms, &Ext::default())
        .iter()
        .map(Session::running_subagents)
        .sum()
}

fn session(sid: &str, evs: &[&Event], now: i64, stale_ms: i64, ext: &Ext) -> Session {
    let mut master = Work::new(Agent::new(sid, Kind::Master, evs[0].ts));
    master.a.agent_type = "main".into();
    let mut agents: Vec<Work> = vec![];
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut launches: Vec<Launch> = vec![];
    let (mut cwd, mut model, mut last) = (String::new(), String::new(), 0i64);

    for e in evs {
        last = last.max(e.ts);
        if let Some(c) = &e.cwd {
            cwd.clone_from(c);
        }
        if master.a.transcript.is_none() {
            master.a.transcript.clone_from(&e.transcript);
        }
        let x = &e.extra;
        let ai = e.agent_id.as_ref().map(|id| {
            *index.entry(id.clone()).or_insert_with(|| {
                let internal = e.agent_type.as_deref() == Some("");
                let kind = if internal { Kind::Internal } else { Kind::Sub };
                let mut a = Agent::new(id, kind, e.ts);
                a.agent_type = e.agent_type.clone().unwrap_or_default();
                agents.push(Work::new(a));
                agents.len() - 1
            })
        });
        let t = match ai {
            Some(i) => &mut agents[i],
            None => &mut master,
        };
        t.a.last = t.a.last.max(e.ts);
        if t.a.agent_type.is_empty() {
            if let Some(ty) = e.agent_type.as_deref().filter(|s| !s.is_empty()) {
                t.a.agent_type = ty.into();
                t.a.kind = Kind::Sub;
            }
        }
        let spawn = is_spawn(e.tool.as_deref());
        match e.event.as_str() {
            "SessionStart" => {
                if let Some(m) = x["model"].as_str() {
                    model = m.into();
                }
                // "compact" fires in the middle of a running session
                if e.label.as_deref() != Some("compact") {
                    t.set(Status::Idle, e.ts);
                }
            }
            "UserPromptSubmit" => {
                if let Some(ns) = x["notifications"].as_array() {
                    for n in ns {
                        let i = n["task_id"].as_str().and_then(|id| index.get(id));
                        if let Some(&i) = i {
                            notify(&mut agents[i], n, e.ts);
                        }
                    }
                } else if crate::calls::typed(e) {
                    master.calls.clear();
                    master.asks.clear();
                    launches.iter_mut().for_each(|l| l.over = true);
                }
                master.set(Status::Running, e.ts);
                master.started = e.ts;
            }
            "PreToolUse" => {
                t.a.tools += 1;
                t.started = e.ts;
                t.set(Status::Running, e.ts);
                if spawn && x.get("blocked").is_some() {
                    t.a.blocked_spawns += 1;
                    continue;
                }
                t.calls.push(Call::new(e));
                if matches!(e.tool.as_deref(), Some("AskUserQuestion" | "ExitPlanMode")) {
                    t.asks.push(Call::new(e));
                }
                if let (true, Some(id)) = (spawn, &e.tool_use_id) {
                    launches.push(Launch {
                        tool_use_id: id.clone(),
                        parent: e.agent_id.clone(),
                        subagent_type: x["subagent_type"].as_str().unwrap_or("").into(),
                        description: x["description"].as_str().unwrap_or("").into(),
                        prompt: x["prompt"].as_str().map(String::from),
                        background: x["background"].as_bool().unwrap_or(false),
                        ts: e.ts,
                        agent: None,
                        failed: false,
                        over: false,
                    });
                }
            }
            "PermissionRequest" => {
                t.a.status = Status::Running; // becomes Waiting while an ask is open
                if !t.asks.iter().any(|q| q.same(e)) {
                    t.asks.push(Call::new(e));
                }
            }
            // idle_prompt is only a reminder that it is your turn
            "Notification" => {
                let says = match e.label.as_deref() {
                    Some("permission_prompt") => "Needs your approval",
                    Some("elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input") => {
                        "Asking you for input"
                    }
                    _ => continue,
                };
                if master.asks.is_empty() && agents.iter().all(|w| w.asks.is_empty()) {
                    master.a.status = Status::Running;
                    master.asks.push(Call {
                        id: String::new(),
                        tool: String::new(),
                        label: Some(says.into()),
                        about: None,
                        ts: e.ts,
                    });
                }
            }
            "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
                t.a.since = e.ts;
                let ended = t
                    .calls
                    .iter()
                    .position(|c| Some(&c.id) == e.tool_use_id.as_ref())
                    .or_else(|| t.calls.iter().position(|c| c.same(e)));
                if let Some(i) = ended {
                    t.calls.remove(i);
                }
                t.asks.retain(|q| !q.same(e) && !q.tool.is_empty());
                if e.event == "PostToolUse" {
                    t.failing = Default::default();
                    // its last act: SubagentStop does not always follow
                    if e.tool.as_deref() == Some("SubagentHandback") {
                        t.set(Status::Done, e.ts);
                    }
                } else if e.event == "PostToolUseFailure" && x["interrupt"] != true {
                    let what = e.label.clone().or(e.tool.clone()).unwrap_or_default();
                    if t.failing.0 != what {
                        t.failing = (what, 0);
                    }
                    t.failing.1 += 1;
                }
                let l = launches
                    .iter_mut()
                    .find(|l| Some(&l.tool_use_id) == e.tool_use_id.as_ref());
                if let (true, Some(l)) = (spawn, l) {
                    if e.event != "PostToolUse" {
                        l.failed = true;
                    } else if let Some(aid) = x["agent"].as_str() {
                        l.agent = Some(aid.to_string());
                        let i = *index.entry(aid.to_string()).or_insert_with(|| {
                            agents.push(Work::new(Agent::new(aid, Kind::Sub, e.ts)));
                            agents.len() - 1
                        });
                        if x["status"] == "completed" {
                            let w = &mut agents[i];
                            w.set(Status::Done, e.ts);
                            w.a.reported.tokens = x["total_tokens"].as_u64();
                            w.a.reported.tool_uses = x["total_tool_uses"].as_u64();
                            w.a.reported.duration_ms = x["total_duration_ms"].as_u64();
                        }
                    } else {
                        l.over = true;
                    }
                }
            }
            "SubagentStart" => {
                t.started = e.ts;
                t.set(Status::Running, e.ts);
            }
            "SubagentStop" => {
                if !matches!(t.a.status, Status::Failed | Status::Stopped) {
                    t.set(Status::Done, e.ts);
                }
                if let Some(p) = x["agent_transcript"].as_str() {
                    t.a.transcript = Some(p.into());
                }
            }
            "Stop" => {
                master.set(Status::Idle, e.ts);
                launches.iter_mut().for_each(|l| l.over = true);
            }
            "StopFailure" => {
                master.set(Status::Failed, e.ts);
                master.a.doing = format!("API error: {}", e.label.as_deref().unwrap_or("unknown"));
            }
            "PreCompact" => {
                master.before_compact = Some(master.a.status);
                master.set(Status::Compacting, e.ts);
            }
            "PostCompact" => {
                let st = master.before_compact.take().unwrap_or(Status::Idle);
                master.set(st, e.ts);
            }
            "SessionEnd" => master.set(Status::Ended, e.ts),
            _ => {}
        }
    }

    // Link launches to agents. Exact first (meta.json, or agentId from the Agent tool
    // response); then the oldest unlinked launch of the same type.
    for w in agents.iter_mut() {
        let a = &mut w.a;
        let by_meta = ext.links.get(&a.id);
        if let Some(l) = launches
            .iter_mut()
            .find(|l| l.agent.as_ref() == Some(&a.id))
        {
            apply(a, l, "tool_response.agentId");
        } else if let Some(l) = launches
            .iter_mut()
            .find(|l| Some(&l.tool_use_id) == by_meta)
        {
            l.agent = Some(a.id.clone());
            apply(a, l, "meta.json");
        }
    }
    for w in agents.iter_mut() {
        let a = &mut w.a;
        if a.kind != Kind::Sub || a.tool_use_id.is_some() {
            continue;
        }
        let pick = launches.iter_mut().find(|l| {
            l.agent.is_none() && !l.failed && l.subagent_type == a.agent_type && l.ts <= a.started
        });
        if let Some(l) = pick {
            l.agent = Some(a.id.clone());
            apply(a, l, "order+type (no agentId)");
        }
    }
    // Launches without an agent: refused, or not started yet.
    for l in launches.iter().filter(|l| l.agent.is_none()) {
        if !l.failed && l.over {
            continue;
        }
        let mut w = Work::new(Agent::new(&l.tool_use_id, Kind::Sub, l.ts));
        w.a.agent_type.clone_from(&l.subagent_type);
        if l.failed {
            w.set(Status::Failed, l.ts);
            w.a.doing = "Could not start".into();
            apply(&mut w.a, l, "launch failed");
        } else {
            w.a.doing = "Starting".into();
            apply(&mut w.a, l, "not started yet");
        }
        agents.push(w);
    }

    for w in agents.iter_mut() {
        if w.a.transcript.is_none() && w.a.tool_use_id.as_ref() != Some(&w.a.id) {
            if let Some(main) = &master.a.transcript {
                let p = subagent_path(main, sid, &w.a.id);
                w.a.transcript = Some(p.to_string_lossy().into());
            }
        }
    }
    let phase = |a: &Agent| a.transcript.as_ref().and_then(|p| ext.phases.get(p));

    // Esc fires no hook: the transcript is the only witness.
    let cut = |w: &Work| {
        phase(&w.a)
            .filter(|p| p.kind == PhaseKind::Interrupted && p.ts >= w.started && w.live())
            .map(|p| p.ts)
    };
    if let Some(ts) = cut(&master) {
        master.set(Status::Idle, ts);
        master.a.doing = "Interrupted, your turn".into();
        for w in agents.iter_mut() {
            if w.live() && !w.a.background && w.a.last <= ts {
                w.set(Status::Stopped, ts);
            }
        }
    }
    for w in agents.iter_mut() {
        if let Some(ts) = cut(w) {
            w.set(Status::Stopped, ts);
        }
    }

    let proc = ext.live.get(sid);
    if let Some(p) = proc.filter(|p| p.alive) {
        let newer = p.since > master.a.last;
        match (p.busy, master.a.status) {
            (Some(false), Status::Running) if newer && master.asks.is_empty() => {
                master.set(Status::Idle, p.since);
            }
            // approved in the terminal; the tool has not finished yet
            (Some(true), Status::Running) => master.asks.retain(|q| q.ts > p.since),
            // woken without a prompt (a dashboard message, a background task)
            (Some(true), Status::Idle) if newer => master.set(Status::Running, p.since),
            _ => {}
        }
    }

    let ended = master.a.status == Status::Ended;
    let gone = !ended
        && match proc {
            Some(p) => !p.alive,
            None => now - last > stale_ms,
        };
    if gone {
        master.set(Status::Stale, last);
    }
    for w in agents.iter_mut().filter(|w| w.live()) {
        let quiet = w.calls.is_empty() && now - w.a.last > stale_ms;
        if ended {
            w.set(Status::Ended, last);
        } else if gone || quiet {
            let t = w.a.last;
            w.set(Status::Stale, t);
        }
    }

    for w in agents.iter_mut().chain([&mut master]) {
        let p = phase(&w.a).copied();
        w.describe(&cwd, p.as_ref(), now);
        if let Some(t) = w.a.transcript.as_ref().and_then(|p| ext.totals.get(p)) {
            w.a.totals = t.clone();
            let win = window_for(t, ext.window);
            let pct = (t.context * 100).checked_div(win).unwrap_or(0);
            let open = !matches!(w.a.status, Status::Ended | Status::Stale) && w.a.ended.is_none();
            if pct >= 85 && open {
                w.a.alerts.push(format!("context {pct}% full"));
            }
        }
    }
    let mut master = master.a;
    let mut agents: Vec<Agent> = agents.into_iter().map(|w| w.a).collect();
    if model.is_empty() {
        model.clone_from(&master.totals.model);
    }
    if master.totals.model.is_empty() {
        master.totals.model.clone_from(&model);
    }

    agents.sort_by_key(|a| a.started);
    let known: Vec<String> = agents.iter().map(|a| a.id.clone()).collect();
    for a in agents.iter_mut() {
        if a.parent.as_ref().is_some_and(|p| !known.contains(p)) {
            a.parent = None;
        }
    }
    master.children = take_children(None, &mut agents);
    master.children.append(&mut agents); // anything left (cycles): flat under master

    let mut s = Session {
        label: String::new(),
        id: sid.to_string(),
        name: proc.and_then(|p| p.name.clone()),
        cwd,
        model,
        last,
        root: master,
    };
    let n = s.running_subagents();
    if s.root.status == Status::Idle && n > 0 {
        s.root.doing = format!("Waiting for {n} agent{}", if n == 1 { "" } else { "s" });
    }
    s
}

/// A `<task-notification>`: how a background agent ended, and what it used.
fn notify(w: &mut Work, n: &Value, ts: i64) {
    let r = &mut w.a.reported;
    r.tokens = n["subagent_tokens"].as_u64().or(r.tokens);
    r.tool_uses = n["tool_uses"].as_u64().or(r.tool_uses);
    r.duration_ms = n["duration_ms"].as_u64().or(r.duration_ms);
    r.status = n["status"].as_str().map(String::from);
    let ended = w.a.ended.unwrap_or(ts);
    match n["status"].as_str() {
        Some("failed" | "error") => w.set(Status::Failed, ended),
        Some("killed" | "stopped" | "cancelled") => w.set(Status::Stopped, ended),
        Some("completed") if w.live() => w.set(Status::Done, ended),
        _ => {}
    }
}

fn apply(a: &mut Agent, l: &Launch, how: &'static str) {
    a.tool_use_id = Some(l.tool_use_id.clone());
    a.description.clone_from(&l.description);
    a.prompt.clone_from(&l.prompt);
    a.background = l.background;
    a.parent.clone_from(&l.parent);
    a.linked_by = how;
    if a.agent_type.is_empty() {
        a.agent_type.clone_from(&l.subagent_type);
    }
}

fn take_children(pid: Option<&str>, pool: &mut Vec<Agent>) -> Vec<Agent> {
    let (mine, rest): (Vec<Agent>, Vec<Agent>) =
        pool.drain(..).partition(|a| a.parent.as_deref() == pid);
    *pool = rest;
    mine.into_iter()
        .map(|mut a| {
            let id = a.id.clone();
            a.children = take_children(Some(&id), pool);
            a
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(
        ts: i64,
        event: &str,
        agent: Option<(&str, &str)>,
        tool: Option<&str>,
        tuid: Option<&str>,
        extra: Value,
    ) -> Event {
        Event {
            ts,
            session_id: "s".into(),
            event: event.into(),
            agent_id: agent.map(|a| a.0.into()),
            agent_type: agent.map(|a| a.1.into()),
            tool: tool.map(Into::into),
            tool_use_id: tuid.map(Into::into),
            transcript: Some("/p/s.jsonl".into()),
            extra,
            ..Default::default()
        }
    }

    fn spawn(ts: i64, tuid: &str, ty: &str, desc: &str) -> Event {
        ev(
            ts,
            "PreToolUse",
            None,
            Some("Agent"),
            Some(tuid),
            json!({"subagent_type": ty, "description": desc}),
        )
    }

    fn sub<'a>(s: &'a Session, id: &str) -> &'a Agent {
        s.subagents().find(|a| a.id == id).unwrap()
    }

    #[test]
    fn exact_link_beats_order_when_starts_arrive_out_of_order() {
        let evs = vec![
            spawn(1, "T1", "Explore", "first"),
            spawn(2, "T2", "Explore", "second"),
            // starts arrive in reverse order before the tool responses
            ev(
                3,
                "SubagentStart",
                Some(("B", "Explore")),
                None,
                None,
                json!({}),
            ),
            ev(
                4,
                "SubagentStart",
                Some(("A", "Explore")),
                None,
                None,
                json!({}),
            ),
            ev(
                5,
                "PostToolUse",
                None,
                Some("Agent"),
                Some("T1"),
                json!({"agent":"A","status":"async_launched"}),
            ),
            ev(
                6,
                "PostToolUse",
                None,
                Some("Agent"),
                Some("T2"),
                json!({"agent":"B","status":"async_launched"}),
            ),
        ];
        let s = &build(&evs, 10, 1_000, &Ext::default())[0];
        assert_eq!(sub(s, "A").description, "first");
        assert_eq!(sub(s, "B").description, "second");
        assert_eq!(sub(s, "A").linked_by, "tool_response.agentId");
    }

    #[test]
    fn ambiguous_parallel_without_agent_id_falls_back_to_order_and_says_so() {
        let evs = vec![
            spawn(1, "T1", "Explore", "first"),
            spawn(2, "T2", "Plan", "plan it"),
            spawn(3, "T3", "Explore", "third"),
            ev(
                4,
                "SubagentStart",
                Some(("X", "Explore")),
                None,
                None,
                json!({}),
            ),
            ev(
                5,
                "SubagentStart",
                Some(("Y", "Explore")),
                None,
                None,
                json!({}),
            ),
            ev(
                6,
                "SubagentStart",
                Some(("Z", "Plan")),
                None,
                None,
                json!({}),
            ),
        ];
        let s = &build(&evs, 10, 1_000, &Ext::default())[0];
        assert_eq!(sub(s, "X").description, "first");
        assert_eq!(sub(s, "Y").description, "third");
        assert_eq!(sub(s, "Z").description, "plan it");
        assert_eq!(sub(s, "Y").linked_by, "order+type (no agentId)");
    }

    #[test]
    fn statuses_and_tree() {
        let evs = vec![
            ev(
                0,
                "SessionStart",
                None,
                None,
                None,
                json!({"model":"claude-opus-5-5"}),
            ),
            ev(1, "UserPromptSubmit", None, None, None, json!({})),
            spawn(2, "T1", "general-purpose", "outer"),
            ev(
                3,
                "PostToolUse",
                None,
                Some("Agent"),
                Some("T1"),
                json!({"agent":"P"}),
            ),
            ev(
                4,
                "SubagentStart",
                Some(("P", "general-purpose")),
                None,
                None,
                json!({}),
            ),
            // nested spawn from inside P
            ev(
                5,
                "PreToolUse",
                Some(("P", "general-purpose")),
                Some("Agent"),
                Some("T2"),
                json!({"subagent_type":"Explore","description":"inner"}),
            ),
            ev(
                6,
                "PostToolUse",
                Some(("P", "general-purpose")),
                Some("Agent"),
                Some("T2"),
                json!({"agent":"C"}),
            ),
            ev(
                7,
                "SubagentStart",
                Some(("C", "Explore")),
                None,
                None,
                json!({}),
            ),
            ev(
                8,
                "PermissionRequest",
                Some(("C", "Explore")),
                Some("Bash"),
                None,
                json!({}),
            ),
            ev(9, "Stop", None, None, None, json!({})),
            ev(9, "SubagentStop", Some(("I", "")), None, None, json!({})),
        ];
        let s = &build(&evs, 10, 1_000, &Ext::default())[0];
        assert_eq!(s.root.status, Status::Idle);
        assert_eq!(s.model, "claude-opus-5-5");
        let p = s.root.children.iter().find(|a| a.id == "P").unwrap();
        assert_eq!(p.children[0].id, "C");
        assert_eq!(p.children[0].status, Status::Waiting);
        assert_eq!(sub(s, "I").kind, Kind::Internal);
        assert_eq!(s.running_subagents(), 2);
        // later: nothing for a long time -> stale, children stale too
        let s = &build(&evs, 5_000, 1_000, &Ext::default())[0];
        assert_eq!(s.root.status, Status::Stale);
        assert_eq!(sub(s, "C").status, Status::Stale);
    }

    #[test]
    fn blocked_spawn_does_not_create_agent_and_failed_launch_shows() {
        let evs = vec![
            ev(
                1,
                "PreToolUse",
                None,
                Some("Agent"),
                Some("T1"),
                json!({"subagent_type":"Explore","blocked":"budget"}),
            ),
            spawn(2, "T2", "Explore", "doomed"),
            ev(
                3,
                "PostToolUseFailure",
                None,
                Some("Agent"),
                Some("T2"),
                json!({"error":"x"}),
            ),
        ];
        let s = &build(&evs, 4, 1_000, &Ext::default())[0];
        assert_eq!(s.root.blocked_spawns, 1);
        let f = sub(s, "T2");
        assert_eq!(
            (f.status, f.description.as_str()),
            (Status::Failed, "doomed")
        );
        assert_eq!(s.subagents().count(), 1);
    }
}
