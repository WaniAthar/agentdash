//! Incremental transcript reader. The format is not a public API: every line is optional,
//! anything unparseable is skipped.
use crate::db;
use crate::state::{Phase, PhaseKind};
use chrono::DateTime;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Totals {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// input + cache_read + cache_write of the latest API response.
    pub context: u64,
    /// Largest context seen.
    pub peak: u64,
    pub model: String,
    pub tools: u64,
    pub turns: u64,
    pub compactions: u64,
}

impl Totals {
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_read + self.cache_write
    }
    pub fn add(&mut self, o: &Totals) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
        self.tools += o.tools;
        self.turns += o.turns;
        self.compactions += o.compactions;
        if self.model.is_empty() {
            self.model.clone_from(&o.model);
        }
    }
}

const RECENT: usize = 512;
const KEEP_MINUTES: i64 = 26 * 60;

pub fn millis(v: &Value) -> Option<i64> {
    rfc3339(v["timestamp"].as_str()?)
}

pub fn rfc3339(s: &str) -> Option<i64> {
    Some(DateTime::parse_from_rfc3339(s).ok()?.timestamp_millis())
}

/// Byte-offset tail of one transcript file plus its running totals.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Tail {
    pub offset: u64,
    pub ino: u64,
    /// Recently seen message ids with the usage already counted for them.
    pub recent: VecDeque<(String, [u64; 4])>,
    pub totals: Totals,
    /// Unix minute -> [input, output, cache_read, cache_write].
    pub minutes: BTreeMap<i64, [u64; 4]>,
    pub phase: Phase,
}

impl Tail {
    /// Read whatever was appended since last time. Handles truncation and replacement.
    /// Returns true if anything was consumed.
    pub fn poll(&mut self, path: &Path) -> bool {
        let Ok(meta) = fs::metadata(path) else {
            return false;
        };
        if meta.len() < self.offset || (self.ino != 0 && meta.ino() != self.ino) {
            *self = Tail::default();
        }
        self.ino = meta.ino();
        if meta.len() == self.offset {
            return false;
        }
        let Ok(mut f) = File::open(path) else {
            return false;
        };
        let mut buf = Vec::new();
        if f.seek(SeekFrom::Start(self.offset)).is_err() || f.read_to_end(&mut buf).is_err() {
            return false;
        }
        let n = self.feed(&buf);
        self.offset += n as u64;
        n > 0
    }

    /// Consume complete lines from `buf`; returns bytes consumed. A trailing partial line
    /// is left for the next call.
    pub fn feed(&mut self, buf: &[u8]) -> usize {
        let Some(end) = buf.iter().rposition(|&b| b == b'\n') else {
            return 0;
        };
        for line in buf[..end].split(|&b| b == b'\n') {
            if !line.is_empty() {
                self.line(line);
            }
        }
        if let Some(&last) = self.minutes.keys().next_back() {
            self.minutes = self.minutes.split_off(&(last - KEEP_MINUTES));
        }
        end + 1
    }

    fn line(&mut self, line: &[u8]) {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        self.phase(&v);
        match v["type"].as_str() {
            Some("assistant") => self.assistant(&v),
            Some("system") if v["subtype"] == "compact_boundary" => self.totals.compactions += 1,
            _ => {}
        }
    }

    fn phase(&mut self, v: &Value) {
        let c = &v["message"]["content"];
        let block = c.as_array().and_then(|b| b.last()).unwrap_or(&Value::Null);
        let kind = match (v["type"].as_str(), block["type"].as_str()) {
            (Some("assistant"), Some("thinking")) => PhaseKind::Thinking,
            (Some("assistant"), Some("text")) => PhaseKind::Text,
            (Some("assistant"), Some("tool_use")) => PhaseKind::Tool,
            (Some("user"), Some("tool_result")) => PhaseKind::Result,
            (Some("user"), b) => {
                let t = if b == Some("text") { &block["text"] } else { c };
                match t.as_str() {
                    Some(t) if t.starts_with("[Request interrupted") => PhaseKind::Interrupted,
                    _ => PhaseKind::Prompt,
                }
            }
            _ => return,
        };
        if let Some(ts) = millis(v) {
            self.phase = Phase { ts, kind };
        }
    }

    fn assistant(&mut self, v: &Value) {
        let m = &v["message"];
        if let Some(blocks) = m["content"].as_array() {
            self.totals.tools += blocks.iter().filter(|b| b["type"] == "tool_use").count() as u64;
        }
        if let Some(model) = m["model"].as_str() {
            if !model.is_empty() && !model.starts_with('<') {
                self.totals.model = model.to_string();
            }
        }
        let u = &m["usage"];
        if !u.is_object() {
            return;
        }
        let g = |k: &str| u[k].as_u64().unwrap_or(0);
        let now = [
            g("input_tokens"),
            g("output_tokens"),
            g("cache_read_input_tokens"),
            g("cache_creation_input_tokens"),
        ];
        let ctx = now[0] + now[2] + now[3];
        if ctx > 0 {
            self.totals.context = ctx;
            self.totals.peak = self.totals.peak.max(ctx);
        }
        // One API response is written as several lines with the same id. Count each id once;
        // if a later line reports larger numbers (streaming), add only the difference.
        let delta = match m["id"].as_str() {
            Some(id) => match self.recent.iter_mut().find(|(k, _)| k == id) {
                Some((_, seen)) => {
                    let mut d = [0u64; 4];
                    for i in 0..4 {
                        d[i] = now[i].saturating_sub(seen[i]);
                        seen[i] = seen[i].max(now[i]);
                    }
                    d
                }
                None => {
                    self.recent.push_back((id.to_string(), now));
                    if self.recent.len() > RECENT {
                        self.recent.pop_front();
                    }
                    self.totals.turns += 1;
                    now
                }
            },
            None => now,
        };
        self.totals.input += delta[0];
        self.totals.output += delta[1];
        self.totals.cache_read += delta[2];
        self.totals.cache_write += delta[3];
        if let Some(t) = v["timestamp"]
            .as_str()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        {
            let b = self
                .minutes
                .entry(t.timestamp().div_euclid(60))
                .or_default();
            for i in 0..4 {
                b[i] += delta[i];
            }
        }
    }
}

/// `<dir>/<session>.jsonl` -> `<dir>/<session>/subagents/agent-<id>.jsonl`
pub fn subagent_path(main: &str, session_id: &str, agent_id: &str) -> PathBuf {
    Path::new(main)
        .with_file_name(session_id)
        .join("subagents")
        .join(format!("agent-{agent_id}.jsonl"))
}

/// Main transcript plus every subagent transcript, tailed incrementally with offsets
/// persisted in the DB (used by the budget guard and the statusline).
pub fn session_totals(c: &Connection, main: &str, session_id: &str) -> Totals {
    let mut paths = vec![PathBuf::from(main)];
    if let Ok(rd) = fs::read_dir(Path::new(main).with_file_name(session_id).join("subagents")) {
        paths.extend(
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "jsonl")),
        );
    }
    let mut sum = Totals::default();
    for p in paths {
        let key = p.to_string_lossy().to_string();
        let mut t: Tail = db::tail_get(c, &key)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if t.poll(&p) {
            t.minutes.clear(); // not needed here; keeps the row small
            if let Ok(s) = serde_json::to_string(&t) {
                let _ = db::tail_put(c, &key, &s);
            }
        }
        sum.add(&t.totals);
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/transcript")
            .join(name)
    }

    #[test]
    fn fixture_subagent_matches_jq_sums() {
        let mut t = Tail::default();
        assert!(t.poll(&fixture("subagents/agent-a591ad2705d5e938e.jsonl")));
        let x = &t.totals;
        assert_eq!(
            (x.input, x.output, x.cache_read, x.cache_write),
            (4, 159, 25099, 28349)
        );
        assert_eq!(x.turns, 2);
        assert_eq!(x.tools, 1);
        assert_eq!(x.context, 28351); // what <task-notification> reports minus output
        assert_eq!(x.model, "claude-opus-5-5");
    }

    #[test]
    fn fixture_main_dedupes_and_counts_compaction() {
        let mut t = Tail::default();
        t.poll(&fixture("main.jsonl"));
        assert_eq!(t.totals.turns, 7); // 14 assistant lines, 7 distinct message ids
        assert_eq!(t.totals.tools, 6);
        assert_eq!(t.totals.compactions, 1);
        assert_eq!(t.totals.output, 203 + 639 + 102 + 100 + 87 + 84 + 234);
    }

    fn line(id: &str, out: u64) -> String {
        format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-12-03T10:00:00Z\",\"message\":{{\"id\":\"{id}\",\"model\":\"m\",\"content\":[{{\"type\":\"text\"}}],\"usage\":{{\"input_tokens\":1,\"output_tokens\":{out},\"cache_read_input_tokens\":10,\"cache_creation_input_tokens\":5}}}}}}\n"
        )
    }

    #[test]
    fn partial_lines_and_duplicates() {
        let mut t = Tail::default();
        let all = format!(
            "{}{}{}garbage\n{}",
            line("a", 3),
            line("a", 3),
            line("b", 7),
            line("a", 9)
        );
        let bytes = all.as_bytes();
        // feed in awkward chunks, like a writer mid-flush
        let mut off = 0;
        for cut in [5, 90, 200, 260, bytes.len()] {
            let cut = cut.min(bytes.len());
            if cut > off {
                off += t.feed(&bytes[off..cut]);
            }
        }
        assert_eq!(off, bytes.len());
        // a: 3 then a later line says 9 -> counts 9 total; b: 7
        assert_eq!(t.totals.output, 16);
        assert_eq!(t.totals.input, 2);
        assert_eq!(t.totals.turns, 2);
        assert_eq!(t.minutes.values().map(|b| b[1]).sum::<u64>(), 16);
    }

    #[test]
    fn truncation_and_rotation_reset() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.jsonl");
        fs::write(&p, line("a", 3) + &line("b", 4)).unwrap();
        let mut t = Tail::default();
        t.poll(&p);
        assert_eq!(t.totals.output, 7);
        // append partial line: not consumed yet
        let mut f = fs::OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"{\"type\":\"assist").unwrap();
        assert!(!t.poll(&p));
        // truncate -> start over
        fs::write(&p, line("c", 1)).unwrap();
        t.poll(&p);
        assert_eq!(t.totals.output, 1);
        // replace file (new inode), same size or larger
        let p2 = dir.path().join("t2.jsonl");
        fs::write(&p2, line("d", 2) + &line("e", 2)).unwrap();
        fs::rename(&p2, &p).unwrap();
        t.poll(&p);
        assert_eq!(t.totals.output, 4);
    }

    #[test]
    fn subagent_path_layout() {
        assert_eq!(
            subagent_path("/p/-x/s1.jsonl", "s1", "abc"),
            PathBuf::from("/p/-x/s1/subagents/agent-abc.jsonl")
        );
    }
}
