//! `agentdash hook`: stdin JSON -> one normalized row. Exits 0, except the opt-in spawn guards,
//! which exit 2 with a reason on stderr. Prints nothing, except text for Claude: a short
//! introduction at session start, and messages typed in the dashboard.
use crate::db::{self, Event};
use crate::redact::{clip, safe};
use crate::{config, inbox, state, transcript};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::io::Read;

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Process entry point. Panics are swallowed: a dashboard must never break Claude Code.
pub fn main_entry() -> i32 {
    std::panic::set_hook(Box::new(|_| {}));
    std::panic::catch_unwind(run).unwrap_or(0)
}

fn run() -> i32 {
    let mut s = String::new();
    if std::io::stdin().read_to_string(&mut s).is_err() {
        return 0;
    }
    let Ok(v) = serde_json::from_str::<Value>(&s) else {
        return 0;
    };
    // before the DB is even opened: a polling plugin can send several of these a second
    if v["tool_use_id"]
        .as_str()
        .is_some_and(|id| id.starts_with(db::PLUGIN_CALL))
    {
        return 0;
    }
    let Ok(conn) = db::open_rw(&db::path()) else {
        return 0;
    };
    let now = now_ms();
    let code = handle(&conn, &v, now);
    if let Some(out) = deliver(&conn, &v, now) {
        println!("{out}");
    }
    code
}

/// Messages from the dashboard ride on the events that can carry text to this agent.
fn deliver(conn: &Connection, v: &Value, now: i64) -> Option<Value> {
    let event = v["hook_event_name"].as_str()?;
    let sid = v["session_id"].as_str()?;
    let say = |text: String| json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": text}});
    if event == "SessionStart" {
        return Some(say(inbox::introduction(sid)));
    }
    if !matches!(
        event,
        "PostToolUse"
            | "PostToolUseFailure"
            | "UserPromptSubmit"
            | "SubagentStart"
            | "SubagentStop"
            | "Stop"
    ) || v["agent_type"] == ""
        // the subagent is over: the main agent picks up what is left
        || v["tool_name"] == "SubagentHandback"
    {
        return None;
    }
    let agent = v["agent_id"].as_str().filter(|a| !a.is_empty());
    // SubagentStop is already recorded, so look past it by claiming as the agent itself
    inbox::claim(conn, sid, agent, now).ok()?.map(say)
}

pub fn is_spawn(tool: Option<&str>) -> bool {
    matches!(tool, Some("Agent" | "Task"))
}

/// Shared by the real hook and the simulator. Returns the process exit code.
pub fn handle(conn: &Connection, v: &Value, ts: i64) -> i32 {
    let no_prompts = std::env::var_os("AGENTDASH_NO_PROMPTS").is_some_and(|x| x == "1");
    let mut ev = normalize(v, ts, no_prompts);
    let mut code = 0;
    if ev.event == "PreToolUse" && is_spawn(ev.tool.as_deref()) {
        if let Some(reason) = guard(conn, v, &ev) {
            eprintln!("{reason}");
            ev.extra["blocked"] = json!(clip(&reason, 200));
            code = 2;
        }
    }
    let _ = db::insert(conn, &ev);
    if ev.event == "SessionStart" {
        let days = config::load().retention_days as i64;
        if days > 0 {
            let _ = db::prune(conn, ts - days * 86_400_000);
        }
    }
    code
}

fn guard(conn: &Connection, v: &Value, ev: &Event) -> Option<String> {
    let cfg = config::load();
    let g = &cfg.guards;
    let sid = &ev.session_id;
    if g.dashboard_control && db::blocked(conn, sid).unwrap_or(false) {
        return Some("agentdash: launching new subagents is paused for this session from the agentdash dashboard. Do not retry the Agent tool; continue the work yourself, or ask the user to resume spawning (key b in agentdash).".into());
    }
    if let Some(max) = g.max_parallel {
        let evs = db::load_session(conn, sid).unwrap_or_default();
        let n = state::running_subagents(&evs, ev.ts, cfg.stale_minutes as i64 * 60_000);
        if n >= max {
            return Some(format!("agentdash: {n} subagents are already running in this session (limit {max}, set in ~/.config/agentdash/config.toml). Wait for one to finish before launching another, or do this step yourself."));
        }
    }
    if let (Some(budget), Some(main)) = (g.budget_tokens, v["transcript_path"].as_str()) {
        let used = transcript::session_totals(conn, main, sid).total();
        if used >= budget {
            return Some(format!("agentdash: this session has used {used} tokens, over its budget of {budget} (set in ~/.config/agentdash/config.toml). New subagents are blocked; finish the task without launching subagents."));
        }
    }
    None
}

fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let h = rest.split(['/', '?', '#']).next().unwrap_or("");
    h.rsplit('@').next().unwrap_or("").to_string()
}

/// Short, redacted label for a tool call. Never the full input.
pub fn tool_label(tool: &str, i: &Value) -> Option<String> {
    let g = |k: &str| i[k].as_str();
    let s = match tool {
        "Bash" | "PowerShell" | "Monitor" => g("command").map(|c| safe(c, 80)),
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" | "NotebookRead" => {
            g("file_path").or(g("notebook_path")).map(|p| safe(p, 120))
        }
        "Grep" | "Glob" => g("pattern").map(|p| safe(p, 80)),
        "WebFetch" => g("url").map(host),
        "WebSearch" => g("query").map(|q| safe(q, 80)),
        "Agent" | "Task" => g("description").map(|d| safe(d, 80)),
        "Skill" => g("skill").or(g("command")).map(|s| safe(s, 60)),
        _ => None,
    };
    s.filter(|s| !s.is_empty())
}

pub fn tag<'a>(s: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}>");
    let start = s.find(&open)? + open.len();
    let end = s[start..].find(&format!("</{name}>"))? + start;
    Some(s[start..end].trim())
}

/// Parse `<task-notification>` blocks (background subagent reports arrive as prompts).
/// Only ids, status and numbers are kept.
pub fn task_notifications(prompt: &str) -> Vec<Value> {
    prompt
        .split("<task-notification>")
        .skip(1)
        .map(|c| {
            let num = |n: &str| tag(c, n).and_then(|x| x.parse::<u64>().ok());
            json!({
                "task_id": tag(c, "task-id"),
                "tool_use_id": tag(c, "tool-use-id"),
                "status": tag(c, "status"),
                "subagent_tokens": num("subagent_tokens"),
                "tool_uses": num("tool_uses"),
                "duration_ms": num("duration_ms"),
            })
        })
        .collect()
}

pub fn normalize(v: &Value, ts: i64, no_prompts: bool) -> Event {
    let s = |k: &str| v[k].as_str().filter(|x| !x.is_empty()).map(String::from);
    let event = s("hook_event_name").unwrap_or_else(|| "Unknown".into());
    let tool = s("tool_name");
    let input = &v["tool_input"];
    let mut x = Map::new();
    let mut label = None;
    let spawn = is_spawn(tool.as_deref());
    match event.as_str() {
        "PreToolUse" | "PostToolUse" | "PostToolUseFailure" | "PermissionRequest"
        | "PermissionDenied" => {
            label = tool.as_deref().and_then(|t| tool_label(t, input));
            if let Some(d) = v["duration_ms"].as_u64() {
                x.insert("duration_ms".into(), d.into());
            }
            // the agent's own words for a command: "Run the unit tests"
            if let (Some("Bash" | "PowerShell" | "Monitor"), Some(d)) =
                (tool.as_deref(), input["description"].as_str())
            {
                x.insert("about".into(), safe(d, 100).into());
            }
            if spawn && event == "PreToolUse" {
                x.insert(
                    "subagent_type".into(),
                    input["subagent_type"]
                        .as_str()
                        .unwrap_or("general-purpose")
                        .into(),
                );
                x.insert(
                    "description".into(),
                    safe(input["description"].as_str().unwrap_or(""), 120).into(),
                );
                x.insert(
                    "background".into(),
                    input["run_in_background"].as_bool().unwrap_or(false).into(),
                );
                if let Some(m) = input["model"].as_str() {
                    x.insert("model".into(), clip(m, 60).into());
                }
                if !no_prompts {
                    x.insert(
                        "prompt".into(),
                        safe(input["prompt"].as_str().unwrap_or(""), 300).into(),
                    );
                }
            }
            if spawn && event == "PostToolUse" {
                let r = &v["tool_response"];
                for (from, to) in [
                    ("agentId", "agent"),
                    ("status", "status"),
                    ("isAsync", "async"),
                    ("totalTokens", "total_tokens"),
                    ("totalDurationMs", "total_duration_ms"),
                    ("totalToolUseCount", "total_tool_uses"),
                    ("resolvedModel", "model"),
                ] {
                    let val = &r[from];
                    if val.is_string() || val.is_number() || val.is_boolean() {
                        x.insert(to.into(), val.clone());
                    }
                }
            }
            if event == "PostToolUseFailure" {
                x.insert(
                    "error".into(),
                    safe(v["error"].as_str().unwrap_or(""), 160).into(),
                );
                x.insert(
                    "interrupt".into(),
                    v["is_interrupt"].as_bool().unwrap_or(false).into(),
                );
            }
            if event == "PermissionDenied" {
                x.insert(
                    "reason".into(),
                    safe(v["reason"].as_str().unwrap_or(""), 160).into(),
                );
            }
        }
        "UserPromptSubmit" => {
            let p = v["prompt"].as_str().unwrap_or("");
            let notes = task_notifications(p);
            if !notes.is_empty() {
                x.insert("notifications".into(), Value::Array(notes));
            } else if !no_prompts {
                x.insert("prompt".into(), safe(p, 300).into());
            }
        }
        "SessionStart" => {
            label = s("source");
            if let Some(m) = s("model") {
                x.insert("model".into(), m.into());
            }
        }
        "SessionEnd" => label = s("reason"),
        "Notification" => {
            label = s("notification_type");
            x.insert(
                "message".into(),
                safe(v["message"].as_str().unwrap_or(""), 120).into(),
            );
        }
        "SubagentStop" => {
            if let Some(p) = s("agent_transcript_path") {
                x.insert("agent_transcript".into(), p.into());
            }
        }
        "Stop" => {
            let n = v["background_tasks"]
                .as_array()
                .map_or(0, |a| a.iter().filter(|t| t["status"] == "running").count());
            x.insert("background_running".into(), n.into());
        }
        "StopFailure" => label = s("error"),
        "PreCompact" | "PostCompact" => label = s("trigger"),
        _ => {}
    }
    Event {
        id: 0,
        ts,
        session_id: s("session_id").unwrap_or_else(|| "unknown".into()),
        event,
        agent_id: s("agent_id"),
        agent_type: v["agent_type"].as_str().map(String::from),
        tool,
        tool_use_id: s("tool_use_id"),
        label,
        cwd: s("cwd"),
        transcript: s("transcript_path"),
        extra: Value::Object(x),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_short_and_redacted() {
        let l = tool_label("Bash", &json!({"command": format!("curl -H 'Authorization: Bearer abcdefghijklmnopqrstu' {}", "x".repeat(200))})).unwrap();
        assert!(
            l.chars().count() <= 80 && !l.contains("abcdefghijklmnop"),
            "{l}"
        );
        assert_eq!(
            tool_label(
                "WebFetch",
                &json!({"url":"https://user:pw@docs.rs:443/x?y"})
            )
            .unwrap(),
            "docs.rs:443"
        );
        assert_eq!(
            tool_label("Read", &json!({"file_path":"/a/b.rs"})).unwrap(),
            "/a/b.rs"
        );
        assert_eq!(tool_label("mcp__x__y", &json!({"q":"secret"})), None);
    }

    #[test]
    fn notifications_parse() {
        let p = "<task-notification>\n<task-id>a1</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n<status>completed</status>\n<result>long text</result>\n<usage><subagent_tokens>28415</subagent_tokens><tool_uses>1</tool_uses><duration_ms>3504</duration_ms></usage>\n</task-notification>";
        let n = task_notifications(p);
        assert_eq!(n.len(), 1);
        assert_eq!(n[0]["subagent_tokens"], 28415);
        assert_eq!(n[0]["status"], "completed");
        assert!(!n[0].to_string().contains("long text"));
    }

    #[test]
    fn no_prompts_mode() {
        let v =
            json!({"hook_event_name":"UserPromptSubmit","session_id":"s","prompt":"hello there"});
        assert!(normalize(&v, 0, true).extra.get("prompt").is_none());
        assert_eq!(normalize(&v, 0, false).extra["prompt"], "hello there");
    }
}
