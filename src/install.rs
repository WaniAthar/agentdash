//! settings.json merge / unmerge. Backs up first, idempotent, touches only agentdash entries.
use crate::config;
use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// Events agentdash listens to. Deliberately NOT registered:
/// WorktreeCreate/WorktreeRemove (a command hook there *replaces* worktree creation),
/// MessageDisplay (per streamed delta, no value), PostToolBatch (duplicates PostToolUse).
pub const EVENTS: &[&str] = &[
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "PermissionDenied",
    "Notification",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "StopFailure",
    "PreCompact",
    "PostCompact",
];

fn quote(p: &str) -> String {
    if p.contains([' ', '\'', '"', '$', '`', '\\']) {
        format!("'{}'", p.replace('\'', r"'\''"))
    } else {
        p.to_string()
    }
}

pub fn hook_command(bin: &str) -> String {
    format!("{} hook", quote(bin))
}

/// Runs beside the Stop hook in the background and wakes an idle session when a message
/// is sent from the dashboard. See `inbox::wait_main`.
pub fn wait_command(bin: &str) -> String {
    format!("{} wait", quote(bin))
}

pub fn statusline_command(bin: &str) -> String {
    format!("{} statusline", quote(bin))
}

fn is_ours(cmd: &str, sub: &str) -> bool {
    cmd.contains("agentdash") && cmd.trim_end().ends_with(sub)
}

fn our_hook(h: &Value) -> bool {
    h["command"]
        .as_str()
        .is_some_and(|c| is_ours(c, " hook") || is_ours(c, " wait"))
}

fn ours_in_group(g: &Value) -> bool {
    g["hooks"]
        .as_array()
        .is_some_and(|hs| hs.iter().any(our_hook))
}

/// Remove agentdash entries; drop events/groups left empty by that, nothing else.
pub fn unmerge(mut s: Value) -> Value {
    if let Some(hooks) = s.get_mut("hooks").and_then(Value::as_object_mut) {
        for groups in hooks.values_mut() {
            if let Some(arr) = groups.as_array_mut() {
                let before = arr.len();
                arr.retain_mut(|g| {
                    if !ours_in_group(g) {
                        return true;
                    }
                    if let Some(hs) = g.get_mut("hooks").and_then(Value::as_array_mut) {
                        hs.retain(|h| !our_hook(h));
                        return !hs.is_empty();
                    }
                    true
                });
                if before > 0 && arr.is_empty() {
                    *groups = Value::Null; // emptied by us: drop the event key below
                }
            }
        }
        hooks.retain(|_, g| !g.is_null());
        if hooks.is_empty() {
            s.as_object_mut().map(|o| o.remove("hooks"));
        }
    }
    if s["statusLine"]["command"]
        .as_str()
        .is_some_and(|c| is_ours(c, " statusline"))
    {
        s.as_object_mut().map(|o| o.remove("statusLine"));
    }
    s
}

/// Returns the merged settings and an optional warning.
pub fn merge(s: Value, bin: &str, statusline: bool) -> (Value, Option<String>) {
    let mut s = unmerge(s);
    if !s.is_object() {
        s = Value::Object(Map::new());
    }
    let o = s.as_object_mut().expect("object");
    let hooks = o
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    if !hooks.is_object() {
        *hooks = Value::Object(Map::new());
    }
    let hooks = hooks.as_object_mut().expect("object");
    for ev in EVENTS {
        let arr = hooks.entry(*ev).or_insert_with(|| json!([]));
        if !arr.is_array() {
            *arr = json!([]);
        }
        let mut ours = vec![json!({"type": "command", "command": hook_command(bin), "timeout": 5})];
        if *ev == "Stop" {
            ours.push(json!({
                "type": "command", "command": wait_command(bin), "asyncRewake": true, "timeout": 86400
            }));
        }
        arr.as_array_mut()
            .expect("array")
            .push(json!({ "hooks": ours }));
    }
    let mut warn = None;
    if statusline {
        if o.contains_key("statusLine") {
            warn = Some("statusLine already set by something else; left unchanged".to_string());
        } else {
            o.insert(
                "statusLine".into(),
                json!({"type": "command", "command": statusline_command(bin), "padding": 0}),
            );
        }
    }
    (s, warn)
}

pub fn settings_path(project: bool) -> PathBuf {
    if project {
        PathBuf::from(".claude").join("settings.json")
    } else {
        crate::db::home().join(".claude").join("settings.json")
    }
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default() + "\n"
}

/// Minimal line diff (LCS) for --dry-run.
pub fn diff(a: &str, b: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let mut dp = vec![vec![0u32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, String::new());
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            i += 1;
            j += 1;
        } else if j < b.len() && (i == a.len() || dp[i][j + 1] >= dp[i + 1][j]) {
            out += &format!("+ {}\n", b[j]);
            j += 1;
        } else {
            out += &format!("- {}\n", a[i]);
            i += 1;
        }
    }
    out
}

pub fn run(project: bool, dry_run: bool, uninstall: bool, statusline: bool) -> Result<()> {
    let path = settings_path(project);
    let bin = std::env::current_exe()
        .and_then(fs::canonicalize)
        .context("cannot resolve agentdash binary path")?;
    let bin = bin.to_string_lossy();
    let old_text = fs::read_to_string(&path).unwrap_or_else(|_| "{}\n".into());
    let old: Value = serde_json::from_str(&old_text)
        .with_context(|| format!("{} is not valid JSON; not touching it", path.display()))?;
    let (new, warn) = if uninstall {
        (unmerge(old.clone()), None)
    } else {
        merge(old.clone(), &bin, statusline)
    };
    if let Some(w) = warn {
        eprintln!("note: {w}");
    }
    let new_text = pretty(&new);
    if dry_run {
        println!("--- {}\n+++ {} (proposed)", path.display(), path.display());
        print!("{}", diff(&pretty(&old), &new_text));
        return Ok(());
    }
    if new == old {
        println!("{}: already up to date", path.display());
    } else {
        write_with_backup(&path, &new_text)?;
        println!(
            "{}: {}",
            path.display(),
            if uninstall {
                "agentdash hooks removed"
            } else {
                "agentdash hooks installed"
            }
        );
    }
    if !uninstall && config::write_default()? {
        println!("{}: created (all guards off)", config::path().display());
    }
    Ok(())
}

fn write_with_backup(path: &Path, text: &str) -> Result<()> {
    if path.exists() {
        let stamp = chrono::Local::now().format("%Y%m%d%H%M%S");
        let bak = path.with_file_name(format!("settings.json.bak-agentdash-{stamp}"));
        fs::copy(path, &bak)?;
        println!("backup: {}", bak.display());
    } else if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("json.agentdash-tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn existing() -> Value {
        serde_json::from_str(
            r#"{
              "model": "x",
              "hooks": {
                "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "~/my-guard.sh"}]}],
                "Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]
              },
              "theme": "dark"
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn merge_preserves_and_is_idempotent() {
        let (once, _) = merge(existing(), "/bin/agentdash", false);
        let (twice, _) = merge(once.clone(), "/bin/agentdash", false);
        assert_eq!(once, twice);
        let keys: Vec<_> = once.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["model", "hooks", "theme"]); // order kept
        let pre = once["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre[0]["hooks"][0]["command"], "~/my-guard.sh");
        assert_eq!(pre[1]["hooks"][0]["command"], "/bin/agentdash hook");
        assert_eq!(once["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert!(once["hooks"].get("WorktreeCreate").is_none());
        assert_eq!(once["hooks"].as_object().unwrap().len(), EVENTS.len());
    }

    #[test]
    fn reinstall_with_new_path_replaces() {
        let (a, _) = merge(existing(), "/old/agentdash", false);
        let (b, _) = merge(a, "/new path/agentdash", false);
        let s = b.to_string();
        assert!(!s.contains("/old/agentdash"));
        assert!(s.contains("'/new path/agentdash' hook"));
    }

    #[test]
    fn uninstall_removes_only_ours() {
        let (m, _) = merge(existing(), "/bin/agentdash", true);
        assert_eq!(m["statusLine"]["command"], "/bin/agentdash statusline");
        assert_eq!(unmerge(m), existing());
        // nothing of ours at all -> hooks key removed entirely
        let (m, _) = merge(json!({"a": 1}), "/bin/agentdash", false);
        assert_eq!(unmerge(m), json!({"a": 1}));
    }

    #[test]
    fn foreign_statusline_untouched() {
        let (m, w) = merge(
            json!({"statusLine": {"type": "command", "command": "mine"}}),
            "/b/agentdash",
            true,
        );
        assert_eq!(m["statusLine"]["command"], "mine");
        assert!(w.is_some());
    }

    #[test]
    fn diff_shows_changes() {
        let d = diff("a\nb\nc\n", "a\nx\nc\n");
        assert_eq!(d, "+ x\n- b\n");
    }
}
