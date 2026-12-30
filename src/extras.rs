//! statusline, export, doctor.
use crate::config;
use crate::db::{self, Event};
use crate::hook::now_ms;
use crate::install::{self, EVENTS};
use crate::live;
use crate::state::{self, Ext, Session};
use crate::transcript::{self, Tail, Totals};
use crate::tui::human;
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

pub const TESTED_VERSION: &str = "2.1.358";

pub fn export_value(s: &Session, events: &[Event]) -> Value {
    json!({
        "exported_at": chrono::Local::now().to_rfc3339(),
        "note": "labels are redacted and clipped; full tool inputs/outputs are never stored",
        "session": s,
        "session_totals": s.totals(),
        "events": events,
    })
}

/// One line for Claude Code's statusLine. Never fails visibly.
pub fn statusline() -> i32 {
    let mut s = String::new();
    let _ = std::io::stdin().read_to_string(&mut s);
    let v: Value = serde_json::from_str(&s).unwrap_or(Value::Null);
    std::panic::set_hook(Box::new(|_| {}));
    let line = std::panic::catch_unwind(|| status_text(&v))
        .ok()
        .flatten()
        .unwrap_or_else(|| "◢ agentdash".into());
    println!("{line}");
    0
}

fn status_text(v: &Value) -> Option<String> {
    let sid = v["session_id"].as_str()?;
    let c = db::open_rw(&db::path()).ok()?;
    let cfg = config::load();
    let evs = db::load_session(&c, sid).ok()?;
    let running = state::running_subagents(&evs, now_ms(), cfg.stale_minutes as i64 * 60_000);
    let tok = v["transcript_path"]
        .as_str()
        .map(|p| transcript::session_totals(&c, p, sid).total())
        .unwrap_or(0);
    let ctx = v["context_window"]["used_percentage"]
        .as_f64()
        .map_or_else(|| "–".into(), |p| format!("{p:.0}%"));
    let blocked = if db::blocked(&c, sid).unwrap_or(false) {
        " │ ⊘ spawns blocked"
    } else {
        ""
    };
    Some(format!(
        "\x1b[36m◢ agents\x1b[0m {running} running │ session {} tok │ ctx {ctx}{blocked}",
        human(tok)
    ))
}

pub fn export(prefix: &str) -> Result<()> {
    let c = db::open_ro(&db::path())?;
    let sid =
        db::find_session(&c, prefix)?.ok_or_else(|| anyhow!("no session matching {prefix}"))?;
    let evs = db::load_session(&c, &sid)?;
    let cfg = config::load();
    let first = state::build(
        &evs,
        now_ms(),
        cfg.stale_minutes as i64 * 60_000,
        &Ext::default(),
    );
    let mut totals: HashMap<String, Totals> = HashMap::new();
    for a in first.iter().flat_map(|s| s.root.walk()) {
        if let Some(p) = &a.transcript {
            let mut t = Tail::default();
            t.poll(Path::new(p));
            totals.insert(p.clone(), t.totals);
        }
    }
    let x = Ext {
        totals,
        live: live::sessions(&db::home().join(".claude").join("sessions")),
        window: cfg.context_window,
        ..Default::default()
    };
    let s = state::build(&evs, now_ms(), cfg.stale_minutes as i64 * 60_000, &x)
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("empty session"))?;
    println!("{}", serde_json::to_string_pretty(&export_value(&s, &evs))?);
    Ok(())
}

struct Report(u32);
impl Report {
    fn ok(&mut self, good: bool, msg: impl AsRef<str>) {
        println!(
            "  {} {}",
            if good {
                "\x1b[32m✔\x1b[0m"
            } else {
                "\x1b[31m✖\x1b[0m"
            },
            msg.as_ref()
        );
        if !good {
            self.0 += 1;
        }
    }
    fn warn(&self, msg: impl AsRef<str>) {
        println!("  \x1b[33m⚠\x1b[0m {}", msg.as_ref());
    }
}

fn mode(p: &Path) -> Option<u32> {
    std::fs::metadata(p)
        .ok()
        .map(|m| m.permissions().mode() & 0o777)
}

/// Spawn `agentdash hook` n times with a sample payload against a throwaway DB.
pub fn hook_latency(n: usize, payload: &Value) -> Result<Vec<f64>> {
    let exe = std::env::current_exe()?;
    let dir = std::env::temp_dir().join(format!("agentdash-bench-{}", std::process::id()));
    db::ensure_private_dir(&dir)?;
    let dbp = dir.join("bench.db");
    let body = payload.to_string();
    let mut times = vec![];
    for i in 0..n + 3 {
        let t = Instant::now();
        let mut ch = Command::new(&exe)
            .arg("hook")
            .env("AGENTDASH_DB", &dbp)
            .env("AGENTDASH_CONFIG", dir.join("none.toml"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        ch.stdin.take().map(|mut s| s.write_all(body.as_bytes()));
        ch.wait()?;
        if i >= 3 {
            times.push(t.elapsed().as_secs_f64() * 1000.0); // first 3 warm the DB + page cache
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    times.sort_by(|a, b| a.total_cmp(b));
    Ok(times)
}

pub fn pct(sorted: &[f64], p: f64) -> f64 {
    sorted[((sorted.len() as f64 - 1.0) * p).round() as usize]
}

pub fn doctor() -> Result<i32> {
    let mut r = Report(0);
    println!("\x1b[36m◢◤ agentdash doctor\x1b[0m");

    println!("claude code");
    match Command::new("claude").arg("--version").output() {
        Ok(o) => {
            let v = String::from_utf8_lossy(&o.stdout);
            let ver = v.split_whitespace().next().unwrap_or("?").to_string();
            if ver == TESTED_VERSION {
                r.ok(
                    true,
                    format!("version {ver} (the version agentdash was verified on)"),
                );
            } else {
                r.warn(format!("version {ver}; agentdash was verified against {TESTED_VERSION}. Payload fields may differ: see docs/EDGE_CASES.md"));
            }
        }
        Err(_) => r.warn("`claude` not on PATH; cannot check version"),
    }

    println!("hooks");
    let exe = std::env::current_exe()?.canonicalize()?;
    let want = install::hook_command(&exe.to_string_lossy());
    for (name, path) in [
        ("user", install::settings_path(false)),
        ("project", install::settings_path(true)),
    ] {
        let Ok(text) = std::fs::read_to_string(&path) else {
            if name == "user" {
                r.ok(false, format!("{} not readable", path.display()));
            }
            continue;
        };
        let s: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => {
                r.ok(false, format!("{} is not valid JSON: {e}", path.display()));
                continue;
            }
        };
        let cmds = |ev: &str, sub: &str| -> Vec<String> {
            s["hooks"][ev]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|g| g["hooks"].as_array().into_iter().flatten())
                .filter_map(|h| h["command"].as_str().map(String::from))
                .filter(|c| c.contains("agentdash") && c.ends_with(sub))
                .collect()
        };
        let missing: Vec<&str> = EVENTS
            .iter()
            .copied()
            .filter(|e| cmds(e, " hook").is_empty())
            .collect();
        let any = missing.len() < EVENTS.len();
        if !any {
            if name == "user" {
                r.ok(
                    false,
                    format!(
                        "{}: agentdash not installed (run `agentdash install`)",
                        path.display()
                    ),
                );
            }
            continue;
        }
        r.ok(
            missing.is_empty(),
            format!(
                "{} ({name}): {}/{} events registered{}",
                path.display(),
                EVENTS.len() - missing.len(),
                EVENTS.len(),
                if missing.is_empty() {
                    String::new()
                } else {
                    format!(", missing {missing:?}")
                }
            ),
        );
        if cmds("Stop", " wait").is_empty() {
            r.warn("messages cannot wake idle sessions yet: re-run `agentdash install`");
        }
        let stale: Vec<String> = EVENTS
            .iter()
            .flat_map(|e| cmds(e, " hook"))
            .filter(|c| c != &want)
            .collect();
        r.ok(
            stale.is_empty(),
            if stale.is_empty() {
                format!("hook command points at this binary ({})", exe.display())
            } else {
                format!(
                    "hook command differs from this binary: {} (re-run `agentdash install`)",
                    stale[0]
                )
            },
        );
        if s["hooks"]
            .get("WorktreeCreate")
            .is_some_and(|w| w.to_string().contains("agentdash"))
        {
            r.ok(false, "agentdash registered on WorktreeCreate: that replaces worktree creation; remove it");
        }
    }

    println!("config");
    let cp = config::path();
    match config::load_checked() {
        Ok(c) => {
            r.ok(
                true,
                format!(
                    "{} {}",
                    cp.display(),
                    if cp.exists() {
                        "parses"
                    } else {
                        "(absent: defaults, all guards off)"
                    }
                ),
            );
            if let Some(m) = mode(&cp) {
                r.ok(m & 0o077 == 0, format!("config permissions {m:o}"));
            }
            let g = &c.guards;
            println!("    guards: budget={:?} max_parallel={:?} dashboard_control={} · prices for {} model keys", g.budget_tokens, g.max_parallel, g.dashboard_control, c.prices.len());
        }
        Err(e) => r.ok(
            false,
            format!(
                "{}: {e} (hook falls back to defaults: guards off)",
                cp.display()
            ),
        ),
    }

    println!("database");
    let dp = db::path();
    if dp.exists() {
        r.ok(
            mode(&dp).is_some_and(|m| m & 0o077 == 0),
            format!("{} permissions {:o}", dp.display(), mode(&dp).unwrap_or(0)),
        );
        if let Some(d) = dp.parent() {
            r.ok(
                mode(d).is_some_and(|m| m & 0o077 == 0),
                format!("{} permissions {:o}", d.display(), mode(d).unwrap_or(0)),
            );
        }
        match db::open_rw(&dp) {
            Ok(c) => {
                let jm: String = c.query_row("PRAGMA journal_mode", [], |x| x.get(0))?;
                let (n, last): (i64, Option<i64>) =
                    c.query_row("SELECT count(*), max(ts) FROM events", [], |x| {
                        Ok((x.get(0)?, x.get(1)?))
                    })?;
                r.ok(jm == "wal", format!("journal_mode={jm}, {n} events"));
                match last {
                    Some(t) => println!("    last event {}s ago", (now_ms() - t) / 1000),
                    None => r.warn("no events yet: start a Claude Code session after installing"),
                }
            }
            Err(e) => r.ok(false, format!("cannot open: {e}")),
        }
    } else {
        r.warn(format!(
            "{} does not exist yet (created by the first hook call)",
            dp.display()
        ));
    }

    println!("hook latency (spawn + parse + insert, 40 runs, throwaway DB)");
    let sample = json!({"session_id":"doctor","transcript_path":"/nonexistent.jsonl","cwd":"/tmp","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"cargo test"},"tool_use_id":"toolu_doctor"});
    let t = hook_latency(40, &sample)?;
    let (p50, p95) = (pct(&t, 0.5), pct(&t, 0.95));
    let msg = format!(
        "p50 {p50:.1} ms · p95 {p95:.1} ms · max {:.1} ms",
        t[t.len() - 1]
    );
    // Baseline: what any process costs to spawn here (endpoint security adds to every exec).
    let mut floor = vec![];
    for _ in 0..20 {
        let s = Instant::now();
        let _ = Command::new("/usr/bin/true").status();
        floor.push(s.elapsed().as_secs_f64() * 1000.0);
    }
    floor.sort_by(|a, b| a.total_cmp(b));
    let (f50, f95) = (pct(&floor, 0.5), pct(&floor, 0.95));
    let msg = format!("{msg}   (spawn floor of /usr/bin/true: p50 {f50:.1} · p95 {f95:.1} ms)");
    if p95 < 10.0 {
        r.ok(true, msg)
    } else if p95 - f95 < 10.0 {
        r.ok(
            true,
            format!("{msg}; hook work above the spawn floor is under 10 ms"),
        )
    } else {
        r.warn(format!("{msg} (target p95 < 10 ms)"))
    }

    println!();
    if r.0 == 0 {
        println!("\x1b[32mall checks passed\x1b[0m");
    } else {
        println!("\x1b[31m{} problem(s)\x1b[0m", r.0);
    }
    Ok(if r.0 == 0 { 0 } else { 1 })
}
