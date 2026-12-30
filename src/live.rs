//! Hints from files Claude Code keeps itself. Undocumented, so all of it is optional:
//! anything missing or odd is ignored and the hooks alone decide.
use crate::inbox::process_alive;
use crate::state::Proc;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

fn json(p: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(p).ok()?).ok()
}

/// `~/.claude/sessions/<pid>.json`: which sessions have a process, and is it busy?
pub fn sessions(dir: &Path) -> HashMap<String, Proc> {
    let mut out: HashMap<String, Proc> = HashMap::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Some(v) = json(&p) else { continue };
        let (Some(sid), Some(pid)) = (v["sessionId"].as_str(), v["pid"].as_u64()) else {
            continue;
        };
        let proc = Proc {
            alive: process_alive(pid),
            busy: match v["status"].as_str() {
                Some("busy") => Some(true),
                Some("idle") => Some(false),
                _ => None,
            },
            since: v["statusUpdatedAt"].as_i64().unwrap_or(0),
            cwd: v["cwd"].as_str().unwrap_or("").to_string(),
            name: v["name"].as_str().map(|n| crate::redact::safe(n, 40)),
        };
        // a crashed run can leave its file behind next to the resumed one
        if proc.alive || !out.contains_key(sid) {
            out.insert(sid.to_string(), proc);
        }
    }
    out
}

/// `<registry>/../projects/*/<session>.jsonl`
pub fn transcript(registry: &Path, sid: &str) -> Option<PathBuf> {
    fs::read_dir(registry.with_file_name("projects"))
        .ok()?
        .flatten()
        .map(|d| d.path().join(format!("{sid}.jsonl")))
        .find(|p| p.exists())
}

/// `subagents/agent-<id>.meta.json` -> the Agent call that launched it.
pub fn launched_by(transcript: &Path) -> Option<String> {
    json(&transcript.with_extension("meta.json"))?["toolUseId"]
        .as_str()
        .map(String::from)
}

/// `REX_BLOCK=block:<uuid>` in a process listing with its environment.
fn rex_block(ps: &str) -> Option<String> {
    let v = ps
        .split_whitespace()
        .find_map(|w| w.strip_prefix("REX_BLOCK="))?;
    let id = v.strip_prefix("block:")?;
    (id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')).then(|| v.into())
}

/// The Rex pane a session runs in: Rex puts its id into the environment of what it starts.
pub fn rex_pane(registry: &Path, sid: &str) -> Option<String> {
    let pid = fs::read_dir(registry).ok()?.flatten().find_map(|e| {
        let v = json(&e.path())?;
        let pid = v["pid"].as_u64().filter(|p| process_alive(*p))?;
        (v["sessionId"] == sid).then_some(pid)
    })?;
    let ps = std::process::Command::new("ps")
        .args(["eww", "-o", "command=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    rex_block(&String::from_utf8_lossy(&ps.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rex_block_is_strict() {
        let id = "block:01a29c50-0191-75a5-af08-040a35b34269";
        let ps = format!("claude --resume A=1 REX_BLOCK={id} HOME=/x");
        assert_eq!(rex_block(&ps).as_deref(), Some(id));
        for bad in [
            "",
            "REX_BLOCK=",
            "REX_BLOCK=block:",
            "REX_BLOCK=-x",
            "NOT_REX_BLOCK=block:1",
        ] {
            assert_eq!(rex_block(bad), None, "{bad}");
        }
        assert_eq!(rex_pane(Path::new("/nonexistent"), "s"), None);
    }

    #[test]
    fn registry_and_links_tolerate_anything() {
        assert!(sessions(Path::new("/nonexistent")).is_empty());
        let d = tempfile::tempdir().unwrap();
        let w = |n: &str, s: String| fs::write(d.path().join(n), s).unwrap();
        let me = std::process::id();
        w("1.json", format!("{{\"pid\":{me},\"sessionId\":\"a\",\"status\":\"idle\",\"statusUpdatedAt\":5,\"name\":\"n\"}}"));
        w(
            "2.json",
            "{\"pid\":999999999,\"sessionId\":\"a\",\"status\":\"busy\"}".into(),
        );
        w(
            "3.json",
            "{\"pid\":999999999,\"sessionId\":\"dead\",\"status\":\"odd\"}".into(),
        );
        w("4.json", "half a fi".into());
        w("5.key", "{\"pid\":1,\"sessionId\":\"key\"}".into());
        let s = sessions(d.path());
        assert_eq!(s.len(), 2);
        assert!(s["a"].alive && s["a"].busy == Some(false) && s["a"].since == 5);
        assert!(!s["dead"].alive && s["dead"].busy.is_none());

        let t = d.path().join("agent-x.jsonl");
        assert_eq!(launched_by(&t), None);
        w("agent-x.meta.json", "{\"toolUseId\":\"toolu_1\"}".into());
        assert_eq!(launched_by(&t).as_deref(), Some("toolu_1"));
    }
}
