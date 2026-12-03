//! Pure model: events + transcript totals -> sessions with an agent tree. No IO.
use crate::db::Event;
use crate::hook::is_spawn;
use crate::transcript::{subagent_path, Totals};
use serde::Serialize;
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
    pub doing: String,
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
}

fn doing(e: &Event) -> String {
    let tool = e.tool.as_deref().unwrap_or("?");
    let tool = match tool.strip_prefix("mcp__") {
        Some(rest) => rest.replacen("__", ":", 1),
        None => tool.to_string(),
    };
    match &e.label {
        Some(l) => format!("{tool} {l}"),
        None => tool,
    }
}

pub fn build(
    events: &[Event],
    now: i64,
    stale_ms: i64,
    totals: &HashMap<String, Totals>,
) -> Vec<Session> {
    let mut by: BTreeMap<&str, Vec<&Event>> = BTreeMap::new();
    for e in events {
        by.entry(e.session_id.as_str()).or_default().push(e);
    }
    let mut v: Vec<Session> = by
        .into_iter()
        .map(|(sid, evs)| session(sid, &evs, now, stale_ms, totals))
        .collect();
    let rank = |s: &Session| match s.root.status {
        st if st.live() => 0,
        Status::Idle => 1,
        _ => 2,
    };
    v.sort_by(|a, b| rank(a).cmp(&rank(b)).then(b.last.cmp(&a.last)));
    v
}

/// Running/waiting subagents in one session's events (used by the max-parallel guard).
pub fn running_subagents(events: &[Event], now: i64, stale_ms: i64) -> usize {
    build(events, now, stale_ms, &HashMap::new())
        .iter()
        .map(Session::running_subagents)
        .sum()
}

fn session(
    sid: &str,
    evs: &[&Event],
    now: i64,
    stale_ms: i64,
    totals: &HashMap<String, Totals>,
) -> Session {
    let mut master = Agent::new(sid, Kind::Master, evs[0].ts);
    master.agent_type = "main".into();
    let mut agents: Vec<Agent> = vec![];
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut launches: Vec<Launch> = vec![];
    let mut notes: Vec<Value> = vec![];
    let (mut cwd, mut model, mut last) = (String::new(), String::new(), 0i64);

    for e in evs {
        last = last.max(e.ts);
        if let Some(c) = &e.cwd {
            cwd.clone_from(c);
        }
        if master.transcript.is_none() {
            master.transcript.clone_from(&e.transcript);
        }
        let x = &e.extra;
        let ai = e.agent_id.as_ref().map(|id| {
            *index.entry(id.clone()).or_insert_with(|| {
                let internal = e.agent_type.as_deref() == Some("");
                let mut a = Agent::new(id, if internal { Kind::Internal } else { Kind::Sub }, e.ts);
                a.agent_type = e.agent_type.clone().unwrap_or_default();
                agents.push(a);
                agents.len() - 1
            })
        });
        let t = match ai {
            Some(i) => &mut agents[i],
            None => &mut master,
        };
        t.last = t.last.max(e.ts);
        if t.agent_type.is_empty() {
            if let Some(ty) = e.agent_type.as_deref().filter(|s| !s.is_empty()) {
                t.agent_type = ty.into();
                t.kind = Kind::Sub;
            }
        }
        let spawn = is_spawn(e.tool.as_deref());
        match e.event.as_str() {
            "SessionStart" => {
                t.status = Status::Idle;
                if let Some(m) = x["model"].as_str() {
                    model = m.into();
                }
            }
            "UserPromptSubmit" => {
                if let Some(ns) = x["notifications"].as_array() {
                    notes.extend(ns.iter().cloned());
                }
                master.status = Status::Running;
                master.doing.clear();
            }
            "PreToolUse" => {
                t.tools += 1;
                t.status = Status::Running;
                t.doing = doing(e);
                if spawn {
                    if x.get("blocked").is_some() {
                        t.blocked_spawns += 1;
                        t.doing = format!("⛔ spawn blocked: {}", e.label.as_deref().unwrap_or(""));
                    } else if let Some(id) = &e.tool_use_id {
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
                        });
                    }
                }
            }
            "PermissionRequest" => {
                t.status = Status::Waiting;
                t.doing = format!("approve? {}", doing(e));
            }
            "Notification" => {
                if matches!(
                    e.label.as_deref(),
                    Some(
                        "permission_prompt"
                            | "idle_prompt"
                            | "elicitation_dialog"
                            | "elicitation_url_dialog"
                            | "agent_needs_input"
                    )
                ) {
                    master.status = Status::Waiting;
                    if e.label.as_deref() == Some("idle_prompt") {
                        master.doing = "waiting for input".into();
                    }
                }
            }
            "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
                if t.status == Status::Waiting {
                    t.status = Status::Running;
                }
                t.doing.clear();
                let l = launches
                    .iter_mut()
                    .find(|l| Some(&l.tool_use_id) == e.tool_use_id.as_ref());
                if let (true, Some(l)) = (spawn, l) {
                    if e.event == "PostToolUse" {
                        if let Some(aid) = x["agent"].as_str() {
                            l.agent = Some(aid.to_string());
                            let i = *index.entry(aid.to_string()).or_insert_with(|| {
                                agents.push(Agent::new(aid, Kind::Sub, e.ts));
                                agents.len() - 1
                            });
                            let a = &mut agents[i];
                            if x["status"] == "completed" {
                                a.status = Status::Done;
                                a.ended = Some(e.ts);
                                a.reported.tokens = x["total_tokens"].as_u64();
                                a.reported.tool_uses = x["total_tool_uses"].as_u64();
                                a.reported.duration_ms = x["total_duration_ms"].as_u64();
                            }
                        }
                    } else {
                        l.failed = true;
                    }
                }
            }
            "SubagentStart" => {
                t.status = Status::Running;
                t.ended = None;
            }
            "SubagentStop" => {
                if t.status != Status::Failed {
                    t.status = Status::Done;
                }
                t.ended = Some(e.ts);
                t.doing.clear();
                if let Some(p) = x["agent_transcript"].as_str() {
                    t.transcript = Some(p.into());
                }
            }
            "Stop" => {
                master.status = Status::Idle;
                master.doing.clear();
            }
            "StopFailure" => {
                master.status = Status::Failed;
                master.doing = format!("API error: {}", e.label.as_deref().unwrap_or("unknown"));
            }
            "PreCompact" => {
                master.status = Status::Compacting;
                master.doing = "compacting context".into();
            }
            "PostCompact" => {
                master.status = Status::Idle;
                master.doing.clear();
            }
            "SessionEnd" => {
                master.status = Status::Ended;
                master.ended = Some(e.ts);
                master.doing.clear();
            }
            _ => {}
        }
    }

    for n in &notes {
        let id = n["task_id"].as_str().unwrap_or("");
        if let Some(&i) = index.get(id) {
            let a = &mut agents[i];
            a.reported.tokens = n["subagent_tokens"].as_u64().or(a.reported.tokens);
            a.reported.tool_uses = n["tool_uses"].as_u64().or(a.reported.tool_uses);
            a.reported.duration_ms = n["duration_ms"].as_u64().or(a.reported.duration_ms);
            a.reported.status = n["status"].as_str().map(String::from);
            if matches!(n["status"].as_str(), Some("failed" | "error" | "killed")) {
                a.status = Status::Failed;
            }
        }
    }

    // Link launches to agents. Exact (agentId from the Agent tool response) first; then, for
    // payloads without it, the oldest unlinked launch of the same type and parent.
    for l in &launches {
        if let Some(i) = l.agent.as_ref().and_then(|id| index.get(id)) {
            apply(&mut agents[*i], l, "tool_response.agentId");
        }
    }
    for a in agents.iter_mut() {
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
    for l in launches.iter().filter(|l| l.failed && l.agent.is_none()) {
        let mut a = Agent::new(&l.tool_use_id, Kind::Sub, l.ts);
        a.agent_type.clone_from(&l.subagent_type);
        a.status = Status::Failed;
        a.ended = Some(l.ts);
        apply(&mut a, l, "launch failed");
        agents.push(a);
    }

    for a in agents.iter_mut() {
        if a.transcript.is_none() {
            if let Some(main) = &master.transcript {
                a.transcript = Some(subagent_path(main, sid, &a.id).to_string_lossy().into());
            }
        }
    }

    let gone = master.status != Status::Ended && now - last > stale_ms;
    if gone {
        master.status = Status::Stale;
    }
    for a in agents.iter_mut() {
        if matches!(a.status, Status::Running | Status::Waiting) {
            if master.status == Status::Ended {
                a.status = Status::Ended;
            } else if gone {
                a.status = Status::Stale;
            }
        }
    }
    let fill = |a: &mut Agent| {
        if let Some(t) = a.transcript.as_ref().and_then(|p| totals.get(p)) {
            a.totals = t.clone();
        }
    };
    fill(&mut master);
    agents.iter_mut().for_each(fill);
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

    Session {
        id: sid.to_string(),
        cwd,
        model,
        last,
        root: master,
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
        let s = &build(&evs, 10, 1_000, &HashMap::new())[0];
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
        let s = &build(&evs, 10, 1_000, &HashMap::new())[0];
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
        let s = &build(&evs, 10, 1_000, &HashMap::new())[0];
        assert_eq!(s.root.status, Status::Idle);
        assert_eq!(s.model, "claude-opus-5-5");
        let p = s.root.children.iter().find(|a| a.id == "P").unwrap();
        assert_eq!(p.children[0].id, "C");
        assert_eq!(p.children[0].status, Status::Waiting);
        assert_eq!(sub(s, "I").kind, Kind::Internal);
        assert_eq!(s.running_subagents(), 2);
        // later: nothing for a long time -> stale, children stale too
        let s = &build(&evs, 5_000, 1_000, &HashMap::new())[0];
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
        let s = &build(&evs, 4, 1_000, &HashMap::new())[0];
        assert_eq!(s.root.blocked_spawns, 1);
        let f = sub(s, "T2");
        assert_eq!(
            (f.status, f.description.as_str()),
            (Status::Failed, "doomed")
        );
        assert_eq!(s.subagents().count(), 1);
    }
}
