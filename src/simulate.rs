//! Fake sessions for demos and tests. Payload shapes follow tests/fixtures (Claude Code
//! 2.1.335): every Agent call is async_launched, completion via SubagentStop plus a
//! <task-notification> prompt, subagent tool events carry agent_id.
//!
//! Live mode pipes each event through the real `agentdash hook` process. Backdated history
//! (the killed and the ended session) and `--instant` use the same `hook::handle` in-process
//! so timestamps can be set.
use crate::{db, hook};
use anyhow::{bail, Result};
use chrono::{DateTime, SecondsFormat};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const DURATION_MS: i64 = 180_000;

pub const DEMO_CONFIG: &str = r#"# agentdash simulator config. PRICES BELOW ARE DEMO VALUES, NOT REAL PRICES.
stale_minutes = 15
context_window = 200000
[prices.opus]
input = 10.0
output = 40.0
cache_read = 1.0
cache_write = 10.0
[prices.sonnet]
input = 2.0
output = 10.0
cache_read = 0.2
cache_write = 2.0
"#;

enum Act {
    Hook(Value),
    Line(PathBuf, Value),
}

struct Step {
    at: i64,
    act: Act,
}

#[derive(Clone)]
struct S {
    sid: &'static str,
    cwd: &'static str,
    model: &'static str,
    tp: PathBuf,
}

struct Scn {
    steps: Vec<Step>,
    n: u32,
    /// Steps holding a `tool_use` block that the next tool call on that transcript fills in.
    blank: Vec<(PathBuf, usize)>,
}

fn ms(s: f64) -> i64 {
    (s * 1000.0) as i64
}

fn merge(mut a: Value, b: Value) -> Value {
    if let (Some(a), Value::Object(b)) = (a.as_object_mut(), b) {
        a.extend(b);
    }
    a
}

// Scenario helpers mirror hook payload fields one-to-one; a params struct would only add noise.
#[allow(clippy::too_many_arguments)]
impl Scn {
    fn next(&mut self, p: &str) -> String {
        self.n += 1;
        format!("{p}{:04}", self.n)
    }
    fn hook(&mut self, at: f64, v: Value) {
        self.steps.push(Step {
            at: ms(at),
            act: Act::Hook(v),
        });
    }
    fn base(s: &S, ev: &str, agent: Option<(&str, &str)>) -> Value {
        let mut v = json!({
            "session_id": s.sid, "transcript_path": s.tp, "cwd": s.cwd,
            "hook_event_name": ev, "permission_mode": "default",
        });
        if let Some((id, ty)) = agent {
            v["agent_id"] = json!(id);
            v["agent_type"] = json!(ty);
        }
        v
    }
    fn ev(&mut self, at: f64, s: &S, ev: &str, agent: Option<(&str, &str)>, extra: Value) {
        let v = merge(Self::base(s, ev, agent), extra);
        self.hook(at, v);
    }
    fn line(&mut self, at: f64, path: &Path, v: Value) {
        self.steps.push(Step {
            at: ms(at),
            act: Act::Line(path.to_path_buf(), v),
        });
    }
    fn prompt(&mut self, at: f64, s: &S, text: &str) {
        self.ev(at, s, "UserPromptSubmit", None, json!({ "prompt": text }));
        self.user(at, &s.tp, json!(text));
    }
    fn user(&mut self, at: f64, path: &Path, content: Value) {
        let v = json!({"type": "user", "message": {"role": "user", "content": content}});
        self.line(at, path, v);
    }
    /// The transcript side of a tool call.
    fn call(&mut self, path: &Path, id: &str, tool: &str, input: &Value) {
        if let Some(i) = self.blank.iter().position(|(p, _)| p == path) {
            let (_, step) = self.blank.remove(i);
            if let Act::Line(_, v) = &mut self.steps[step].act {
                v["message"]["content"][0] =
                    json!({"type": "tool_use", "id": id, "name": tool, "input": input});
            }
        }
    }
    fn result(&mut self, at: f64, path: &Path, id: &str, text: &str, err: bool) {
        let b = json!({"type": "tool_result", "tool_use_id": id, "content": text, "is_error": err});
        self.user(at, path, json!([b]));
    }
    /// PreToolUse, then PostToolUse (or PostToolUseFailure) after `dur` seconds (None = still running).
    fn tool(
        &mut self,
        at: f64,
        dur: Option<f64>,
        s: &S,
        agent: Option<(&str, &str)>,
        tool: &str,
        input: Value,
        fail: Option<&str>,
    ) {
        let id = self.next("toolu_sim");
        let common = json!({"tool_name": tool, "tool_input": input, "tool_use_id": id});
        self.ev(at, s, "PreToolUse", agent, common.clone());
        let path = agent.map_or_else(|| s.tp.clone(), |(a, _)| Self::sub_tp(s, a));
        self.call(&path, &id, tool, &common["tool_input"]);
        if let Some(d) = dur {
            let out = fail.map_or_else(|| sim_output(tool, &common["tool_input"]), String::from);
            self.result(at + d, &path, &id, &out, fail.is_some());
            match fail {
                None => self.ev(
                    at + d,
                    s,
                    "PostToolUse",
                    agent,
                    merge(common, json!({"tool_response": {}, "duration_ms": ms(d)})),
                ),
                Some(err) => self.ev(
                    at + d,
                    s,
                    "PostToolUseFailure",
                    agent,
                    merge(
                        common,
                        json!({"error": err, "is_interrupt": false, "duration_ms": ms(d)}),
                    ),
                ),
            }
        }
    }
    /// One API response written as one line per content block, identical usage (as the real
    /// transcripts do), so the reader's de-duplication is exercised.
    fn asst(
        &mut self,
        at: f64,
        path: &Path,
        model: &str,
        agent: Option<&str>,
        u: [u64; 4],
        blocks: &[&str],
    ) {
        let id = self.next("msg_sim");
        for b in blocks {
            let content = match *b {
                "tool_use" => {
                    self.blank.push((path.to_path_buf(), self.steps.len()));
                    json!([{"type": "tool_use", "id": self.next("toolu_tx"), "name": "Bash", "input": {}}])
                }
                "thinking" => json!([{"type": "thinking", "thinking": ""}]),
                text => json!([{"type": "text", "text": text}]),
            };
            let mut line = json!({
                "type": "assistant", "isSidechain": agent.is_some(),
                "message": {"id": id, "model": model, "role": "assistant", "content": content,
                    "usage": {"input_tokens": u[0], "output_tokens": u[1],
                              "cache_read_input_tokens": u[2], "cache_creation_input_tokens": u[3]}}
            });
            if let Some(a) = agent {
                line["agentId"] = json!(a);
            }
            self.steps.push(Step {
                at: ms(at),
                act: Act::Line(path.to_path_buf(), line),
            });
        }
    }
    fn spawn(&mut self, at: f64, s: &S, aid: &str, ty: &str, desc: &str, prompt: &str, bg: bool) {
        let id = self.next("toolu_sim");
        let input = json!({"description": desc, "prompt": prompt, "subagent_type": ty, "run_in_background": bg});
        self.ev(
            at,
            s,
            "PreToolUse",
            None,
            json!({"tool_name": "Agent", "tool_input": input, "tool_use_id": id}),
        );
        self.call(&s.tp, &id, "Agent", &input);
        self.result(at + 0.02, &s.tp, &id, "Agent launched", false);
        self.user(at, &Self::sub_tp(s, aid), json!(prompt));
        self.ev(at + 0.01, s, "SubagentStart", Some((aid, ty)), json!({}));
        self.ev(
            at + 0.02,
            s,
            "PostToolUse",
            None,
            json!({
                "tool_name": "Agent", "tool_input": input, "tool_use_id": id, "duration_ms": 8,
                "tool_response": {"isAsync": true, "status": "async_launched", "agentId": aid,
                    "description": desc, "resolvedModel": s.model, "canContinueAgent": true}
            }),
        );
    }
    fn sub_tp(s: &S, aid: &str) -> PathBuf {
        s.tp.with_file_name(s.sid)
            .join("subagents")
            .join(format!("agent-{aid}.jsonl"))
    }
    fn finish(
        &mut self,
        at: f64,
        s: &S,
        aid: &str,
        ty: &str,
        tokens: u64,
        tools: u64,
        dur: f64,
        status: &str,
    ) {
        self.ev(at, s, "SubagentStop", Some((aid, ty)), json!({
            "agent_transcript_path": Self::sub_tp(s, aid), "last_assistant_message": "(sim) done",
            "stop_hook_active": false, "background_tasks": []
        }));
        let tuid = format!("toolu_for_{aid}");
        self.ev(at + 0.5, s, "UserPromptSubmit", None, json!({"prompt": format!(
            "<task-notification>\n<task-id>{aid}</task-id>\n<tool-use-id>{tuid}</tool-use-id>\n<status>{status}</status>\n<summary>Agent finished</summary>\n<result>(sim)</result>\n<usage><subagent_tokens>{tokens}</subagent_tokens><tool_uses>{tools}</tool_uses><duration_ms>{}</duration_ms></usage>\n</task-notification>",
            ms(dur))}));
    }
}

fn sim_output(tool: &str, input: &Value) -> String {
    match tool {
        "Read" => "use crate::catalog::Batch;\n\npub fn merge(b: &Batch) -> Result<Report> {\n    let open = b.open_items()?;\n    match_all(open)\n}".into(),
        "Grep" => format!("src/import/batch.rs:41: {}\nsrc/import/mod.rs:12", input["pattern"].as_str().unwrap_or("")),
        "Glob" => "tests/merge_test.rs\ntests/batch_merge_test.rs".into(),
        "WebFetch" => "Table partitioning splits one large table into smaller physical pieces.".into(),
        _ => "Done".into(),
    }
}

fn sess(dir: &Path, sid: &'static str, cwd: &'static str, model: &'static str) -> S {
    let slug = cwd.replace('/', "-");
    S {
        sid,
        cwd,
        model,
        tp: dir.join("projects").join(slug).join(format!("{sid}.jsonl")),
    }
}

fn scenario(dir: &Path) -> Vec<Step> {
    let mut c = Scn {
        steps: vec![],
        n: 0,
        blank: vec![],
    };
    let a = sess(
        dir,
        "a3f1c9d2-5e7b-4c1a-9f0e-2b6d8c4e1a01",
        "/work/recipe-api",
        "claude-opus-5-5",
    );
    let b = sess(
        dir,
        "b7e2d4f6-1a3c-4e5b-8d7f-9c0a2e4b6d02",
        "/work/photo-gallery",
        "claude-sonnet-5-5",
    );
    let k = sess(
        dir,
        "c9d8e7f6-2b4d-4f6a-8c1e-3a5c7e9b1d03",
        "/work/weather-service",
        "claude-opus-5-5",
    );
    let d = sess(
        dir,
        "d1e2f3a4-6c8e-4a2c-9e4a-5c7e9a1c3e04",
        "/work/travel-notes",
        "claude-sonnet-5-5",
    );

    // ── D: finished cleanly 15 minutes ago ───────────────────────────────────────────────
    c.ev(
        -1500.0,
        &d,
        "SessionStart",
        None,
        json!({"source": "startup", "model": d.model}),
    );
    c.prompt(-1490.0, &d, "Summarise the packing checklist changes");
    c.asst(
        -1480.0,
        &d.tp,
        d.model,
        None,
        [3, 410, 12000, 8000],
        &["thinking", "tool_use"],
    );
    c.tool(
        -1480.0,
        Some(0.4),
        &d,
        None,
        "Read",
        json!({"file_path": "/work/travel-notes/CHECKLIST.md"}),
        None,
    );
    c.asst(
        -1400.0,
        &d.tp,
        d.model,
        None,
        [2, 900, 20000, 1500],
        &["The checklist now asks for a second address proof and drops the utility bill older than 3 months."],
    );
    c.ev(-1399.0, &d, "Stop", None, json!({"background_tasks": []}));
    c.ev(
        -900.0,
        &d,
        "SessionEnd",
        None,
        json!({"reason": "prompt_input_exit"}),
    );

    // ── K: terminal killed 25 minutes ago (no SessionEnd) ───────────────────────────────
    c.ev(
        -1700.0,
        &k,
        "SessionStart",
        None,
        json!({"source": "startup", "model": k.model}),
    );
    c.prompt(
        -1690.0,
        &k,
        "Why does the forecast cache miss at midnight UTC?",
    );
    c.asst(
        -1680.0,
        &k.tp,
        k.model,
        None,
        [4, 300, 15000, 22000],
        &["thinking", "tool_use"],
    );
    c.tool(
        -1680.0,
        Some(1.0),
        &k,
        None,
        "Grep",
        json!({"pattern": "fn refresh_rates"}),
        None,
    );
    c.tool(
        -1500.0,
        None,
        &k,
        None,
        "Bash",
        json!({"command": "cargo run --bin rates-probe"}),
        None,
    );

    // ── A: recipe-api, the busy one ───────────────────────────────────────────────────
    c.ev(
        0.0,
        &a,
        "SessionStart",
        None,
        json!({"source": "startup", "model": a.model}),
    );
    c.prompt(
        2.0,
        &a,
        "Refactor the recipe import job, add tests, and keep passwords out of the logs",
    );
    c.asst(
        4.0,
        &a.tp,
        a.model,
        None,
        [3, 220, 18000, 9000],
        &["thinking", "tool_use"],
    );
    c.tool(
        4.0,
        Some(0.6),
        &a,
        None,
        "Read",
        json!({"file_path": "/work/recipe-api/src/import/merge.rs"}),
        None,
    );
    c.asst(
        8.0,
        &a.tp,
        a.model,
        None,
        [2, 640, 27000, 1200],
        &["tool_use", "tool_use", "tool_use"],
    );
    let (a1, a2, a3, a4) = (
        "a1c0ffee5e771e01",
        "a2c0ffee5e771e02",
        "a3c0ffee5e771e03",
        "a4c0ffee5e771e04",
    );
    c.spawn(
        8.0,
        &a,
        a1,
        "Explore",
        "Map recipe data flow",
        "Trace how import batches move from upload to search. List the modules involved.",
        false,
    );
    c.spawn(
        8.2,
        &a,
        a2,
        "Explore",
        "Find recipe import tests",
        "Find all tests touching the import and note which are flaky.",
        false,
    );
    c.spawn(
        8.4,
        &a,
        a3,
        "general-purpose",
        "Draft migration plan",
        "Draft a migration plan for moving recipe imports to the new catalog tables.",
        false,
    );
    // a1: quick explorer
    let a1p = Scn::sub_tp(&a, a1);
    c.asst(
        9.0,
        &a1p,
        a.model,
        Some(a1),
        [2, 95, 0, 25099],
        &["tool_use"],
    );
    c.tool(
        9.0,
        Some(0.3),
        &a,
        Some((a1, "Explore")),
        "Grep",
        json!({"pattern": "fn merge_batch"}),
        None,
    );
    c.asst(
        12.0,
        &a1p,
        a.model,
        Some(a1),
        [2, 140, 25099, 3250],
        &["tool_use"],
    );
    c.tool(
        12.0,
        Some(0.2),
        &a,
        Some((a1, "Explore")),
        "Read",
        json!({"file_path": "/work/recipe-api/src/import/batch.rs"}),
        None,
    );
    c.asst(
        18.0,
        &a1p,
        a.model,
        Some(a1),
        [2, 380, 28349, 1900],
        &["Import batches move through **upload**, `batch.rs`, then `index.rs`. Three modules are involved:\n- `import::batch`\n- `import::merge`\n- `search::index`"],
    );
    c.finish(30.0, &a, a1, "Explore", 30631, 2, 22.0, "completed");
    // a2: explorer that ends up waiting for permission
    let a2p = Scn::sub_tp(&a, a2);
    c.asst(
        10.0,
        &a2p,
        a.model,
        Some(a2),
        [2, 80, 6002, 19097],
        &["tool_use"],
    );
    c.tool(
        10.0,
        Some(0.2),
        &a,
        Some((a2, "Explore")),
        "Glob",
        json!({"pattern": "**/*merge*_test.rs"}),
        None,
    );
    c.asst(
        14.0,
        &a2p,
        a.model,
        Some(a2),
        [2, 120, 25099, 4100],
        &["tool_use"],
    );
    c.tool(
        14.0,
        Some(0.4),
        &a,
        Some((a2, "Explore")),
        "Read",
        json!({"file_path": "/work/recipe-api/tests/merge_test.rs"}),
        None,
    );
    c.asst(
        165.0,
        &a2p,
        a.model,
        Some(a2),
        [2, 60, 29199, 800],
        &["tool_use"],
    );
    let cmd = json!({"command": "cargo test merge -- --nocapture"});
    c.tool(165.0, None, &a, Some((a2, "Explore")), "Bash", cmd, None);
    c.ev(
        165.1,
        &a,
        "PermissionRequest",
        Some((a2, "Explore")),
        json!({"tool_name": "Bash", "tool_input": {"command": "cargo test merge -- --nocapture"}}),
    );
    // a3: long-running general-purpose agent
    let a3p = Scn::sub_tp(&a, a3);
    for (i, t) in [11.0, 40.0, 75.0, 110.0, 150.0].iter().enumerate() {
        let i = i as u64;
        c.asst(
            *t,
            &a3p,
            a.model,
            Some(a3),
            [2, 300 + 90 * i, 30000 + 9000 * i, 2500],
            &["thinking", "tool_use"],
        );
    }
    c.tool(
        11.0,
        Some(0.3),
        &a,
        Some((a3, "general-purpose")),
        "Read",
        json!({"file_path": "/work/recipe-api/migrations/0042_catalog.sql"}),
        None,
    );
    c.tool(
        40.0,
        Some(0.5),
        &a,
        Some((a3, "general-purpose")),
        "Grep",
        json!({"pattern": "import_batches"}),
        None,
    );
    c.tool(
        75.0,
        Some(2.0),
        &a,
        Some((a3, "general-purpose")),
        "WebFetch",
        json!({"url": "https://www.postgresql.org/docs/current/ddl-partitioning.html"}),
        None,
    );
    c.tool(
        110.0,
        Some(0.3),
        &a,
        Some((a3, "general-purpose")),
        "Write",
        json!({"file_path": "/work/recipe-api/docs/migration-plan.md"}),
        None,
    );
    c.tool(
        150.0,
        None,
        &a,
        Some((a3, "general-purpose")),
        "Edit",
        json!({"file_path": "/work/recipe-api/docs/migration-plan.md"}),
        None,
    );
    // master continues; one background agent for the slow test suite
    c.asst(
        31.0,
        &a.tp,
        a.model,
        None,
        [2, 300, 28200, 4100],
        &[
            "The agents are looking around. Meanwhile I will run the full suite in the background.",
            "tool_use",
        ],
    );
    c.spawn(
        32.0,
        &a,
        a4,
        "general-purpose",
        "Run full test suite",
        "Run the whole workspace test suite and report failures only.",
        true,
    );
    let a4p = Scn::sub_tp(&a, a4);
    c.asst(
        34.0,
        &a4p,
        a.model,
        Some(a4),
        [2, 70, 0, 21000],
        &["tool_use"],
    );
    c.tool(
        35.0,
        None,
        &a,
        Some((a4, "general-purpose")),
        "Bash",
        json!({"command": "cargo test --workspace 2>&1 | tail -50"}),
        None,
    );
    c.asst(
        45.0,
        &a.tp,
        a.model,
        None,
        [2, 180, 32300, 900],
        &["tool_use"],
    );
    c.tool(
        46.0,
        Some(6.0),
        &a,
        None,
        "Bash",
        json!({"command": "cargo clippy --all-targets -- -D warnings"}),
        Some("Exit code 101\nerror: unused variable: `batch_id` --> src/import/merge.rs:88:9"),
    );
    c.asst(
        55.0,
        &a.tp,
        a.model,
        None,
        [2, 520, 33200, 1400],
        &["tool_use"],
    );
    c.tool(
        55.0,
        Some(0.8),
        &a,
        None,
        "Edit",
        json!({"file_path": "/work/recipe-api/src/import/merge.rs"}),
        None,
    );
    c.asst(59.0, &a.tp, a.model, None, [2, 260, 34600, 700], &["The retry path is fixed. Two agents are still working on the migration plan and the tests."]);
    c.ev(
        60.0,
        &a,
        "Stop",
        None,
        json!({"background_tasks": [{"id": a4, "type": "subagent", "status": "running"}]}),
    );
    c.ev(
        61.0,
        &a,
        "SubagentStop",
        Some(("a5aa0000internal", "")),
        json!({"last_assistant_message": "Run the tests?"}),
    );
    c.prompt(
        120.0,
        &a,
        "Also update the README section on import retries",
    );
    c.asst(
        122.0,
        &a.tp,
        a.model,
        None,
        [2, 150, 35300, 2600],
        &["tool_use"],
    );
    c.tool(
        122.0,
        Some(0.2),
        &a,
        None,
        "Read",
        json!({"file_path": "/work/recipe-api/README.md"}),
        None,
    );
    c.asst(
        176.0,
        &a.tp,
        a.model,
        None,
        [2, 880, 37900, 1800],
        &["tool_use"],
    );
    c.tool(
        176.0,
        None,
        &a,
        None,
        "Edit",
        json!({"file_path": "/work/recipe-api/README.md"}),
        None,
    );

    // ── B: photo-gallery: compaction, a subagent, then a permission wait ──────────
    c.ev(
        20.0,
        &b,
        "SessionStart",
        None,
        json!({"source": "resume", "model": b.model}),
    );
    c.prompt(22.0, &b, "Add an album filter to the photo gallery");
    c.asst(
        25.0,
        &b.tp,
        b.model,
        None,
        [6, 700, 150000, 12000],
        &["thinking", "tool_use"],
    );
    c.tool(
        25.0,
        Some(0.3),
        &b,
        None,
        "Grep",
        json!({"pattern": "AlbumStatus"}),
        None,
    );
    let b1 = "b1d15b07e0000001";
    c.spawn(
        40.0,
        &b,
        b1,
        "Explore",
        "Locate album API client",
        "Find where the album API client is defined and how it is mocked in tests.",
        false,
    );
    let b1p = Scn::sub_tp(&b, b1);
    c.asst(
        41.0,
        &b1p,
        b.model,
        Some(b1),
        [2, 90, 0, 18000],
        &["tool_use"],
    );
    c.tool(
        41.0,
        Some(0.2),
        &b,
        Some((b1, "Explore")),
        "Glob",
        json!({"pattern": "src/api/**/album*.ts"}),
        None,
    );
    c.asst(
        50.0,
        &b1p,
        b.model,
        Some(b1),
        [2, 210, 18000, 2600],
        &["The album API client lives in `src/api/albums/client.ts`. Tests mock it with `msw`."],
    );
    c.finish(55.0, &b, b1, "Explore", 20812, 1, 15.0, "completed");
    c.asst(
        80.0,
        &b.tp,
        b.model,
        None,
        [4, 400, 168000, 3000],
        &["tool_use"],
    );
    c.tool(
        80.0,
        Some(0.4),
        &b,
        None,
        "Read",
        json!({"file_path": "/work/photo-gallery/src/pages/Albums.tsx"}),
        None,
    );
    c.ev(
        90.0,
        &b,
        "PreCompact",
        None,
        json!({"trigger": "auto", "custom_instructions": null}),
    );
    c.steps.push(Step { at: ms(104.0), act: Act::Line(b.tp.clone(), json!({"type": "system", "subtype": "compact_boundary", "compactMetadata": {"trigger": "auto", "preTokens": 171000, "postTokens": 38000}})) });
    c.ev(104.0, &b, "PostCompact", None, json!({"trigger": "auto"}));
    c.ev(
        104.1,
        &b,
        "SessionStart",
        None,
        json!({"source": "compact", "model": b.model}),
    );
    c.asst(
        112.0,
        &b.tp,
        b.model,
        None,
        [3, 650, 30000, 9000],
        &["tool_use"],
    );
    c.tool(
        112.0,
        Some(0.2),
        &b,
        None,
        "Read",
        json!({"file_path": "/work/photo-gallery/src/components/Filters.tsx"}),
        None,
    );
    c.asst(
        130.0,
        &b.tp,
        b.model,
        None,
        [2, 1200, 39000, 2100],
        &["tool_use"],
    );
    let file = json!({"file_path": "/work/photo-gallery/src/components/AlbumFilter.tsx", "content": "export function AlbumFilter() {\n  return <Select options={STATUSES} />;\n}"});
    c.tool(130.0, None, &b, None, "Write", file, None);
    c.ev(130.1, &b, "PermissionRequest", None, json!({"tool_name": "Write", "tool_input": {"file_path": "/work/photo-gallery/src/components/AlbumFilter.tsx"}}));
    c.ev(136.0, &b, "Notification", None, json!({"notification_type": "permission_prompt", "message": "Claude needs your permission to use Write"}));

    c.steps.sort_by_key(|s| s.at);
    c.steps
}

fn iso(ts: i64) -> String {
    DateTime::from_timestamp_millis(ts)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn append(path: &Path, mut line: Value, ts: i64) -> Result<()> {
    if let Some(d) = path.parent() {
        fs::create_dir_all(d)?;
    }
    line["timestamp"] = json!(iso(ts));
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f, "{line}")?;
    Ok(())
}

/// Write the whole scenario at once, ending at `end_ts`. Used by tests and `--instant`.
pub fn populate(db_path: &Path, dir: &Path, end_ts: i64) -> Result<()> {
    let conn = db::open_rw(db_path)?;
    let start = end_ts - DURATION_MS;
    for s in scenario(dir) {
        let ts = start + s.at;
        match s.act {
            Act::Hook(v) => {
                hook::handle(&conn, &v, ts);
            }
            Act::Line(p, l) => append(&p, l, ts)?,
        }
    }
    Ok(())
}

/// Replay in (scaled) real time through the real hook binary.
pub fn live(db_path: &Path, dir: &Path, speed: f64) -> Result<()> {
    let exe = std::env::current_exe()?;
    let conn = db::open_rw(db_path)?;
    let start = hook::now_ms();
    for s in scenario(dir) {
        let ts = start + (s.at as f64 / speed) as i64;
        let wait = ts - hook::now_ms();
        if s.at >= 0 && wait > 0 {
            std::thread::sleep(std::time::Duration::from_millis(wait as u64));
        }
        match s.act {
            Act::Line(p, l) => append(&p, l, ts)?,
            Act::Hook(v) if s.at < 0 => {
                hook::handle(&conn, &v, ts);
            }
            Act::Hook(v) => {
                let mut child = Command::new(&exe)
                    .arg("hook")
                    .env("AGENTDASH_DB", db_path)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                if let Some(mut i) = child.stdin.take() {
                    i.write_all(v.to_string().as_bytes())?;
                }
                child.wait()?;
            }
        }
    }
    Ok(())
}

/// Fresh simulator area: `<dir>/sim.db`, `<dir>/projects/...`, `<dir>/config.toml`.
/// Only ever deletes inside `<data_dir>/sim` or a directory it created itself.
pub fn prepare(dir: Option<PathBuf>) -> Result<(PathBuf, PathBuf)> {
    let dir = match dir {
        Some(d) => {
            if d.exists() && fs::read_dir(&d)?.next().is_some() && !d.join("sim.db").exists() {
                bail!(
                    "{} is not empty and is not a previous simulator dir",
                    d.display()
                );
            }
            d
        }
        None => db::data_dir().join("sim"),
    };
    if dir.join("sim.db").exists() {
        fs::remove_dir_all(&dir)?;
    }
    db::ensure_private_dir(&dir)?;
    let cfg = dir.join("config.toml");
    fs::write(&cfg, DEMO_CONFIG)?;
    // The simulator never reads the user's real config (guards, prices).
    std::env::set_var("AGENTDASH_CONFIG", &cfg);
    Ok((dir.join("sim.db"), dir))
}
