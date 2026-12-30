//! SQLite storage. WAL + busy_timeout so many hook processes can write at once.
use anyhow::Result;
use rusqlite::config::DbConfig;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub fn data_dir() -> PathBuf {
    home().join(".claude").join("agentdash")
}

pub fn path() -> PathBuf {
    std::env::var_os("AGENTDASH_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir().join("events.db"))
}

pub fn ensure_private_dir(dir: &Path) -> Result<()> {
    if !dir.as_os_str().is_empty() && !dir.exists() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    Ok(())
}

/// Create `p` with 0600 if missing. SQLite gives -wal/-shm the same mode as the DB file.
pub fn ensure_private_file(p: &Path) -> Result<()> {
    if let Some(d) = p.parent() {
        ensure_private_dir(d)?;
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(p)?;
    Ok(())
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS events(
  id INTEGER PRIMARY KEY,
  ts INTEGER NOT NULL,
  session_id TEXT NOT NULL,
  event TEXT NOT NULL,
  agent_id TEXT,
  agent_type TEXT,
  tool TEXT,
  tool_use_id TEXT,
  label TEXT,
  cwd TEXT,
  transcript TEXT,
  extra TEXT
);
CREATE INDEX IF NOT EXISTS events_ts ON events(ts);
CREATE INDEX IF NOT EXISTS events_session ON events(session_id, id);
CREATE TABLE IF NOT EXISTS flags(session_id TEXT PRIMARY KEY, block_spawn INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS tails(path TEXT PRIMARY KEY, state TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS messages(
  id INTEGER PRIMARY KEY,
  ts INTEGER NOT NULL,
  session_id TEXT NOT NULL,
  agent_id TEXT,
  text TEXT NOT NULL,
  via_main INTEGER NOT NULL DEFAULT 0,
  delivered INTEGER
);
CREATE INDEX IF NOT EXISTS messages_session ON messages(session_id, id);
CREATE TABLE IF NOT EXISTS waiters(session_id TEXT PRIMARY KEY, pid INTEGER NOT NULL);
PRAGMA user_version = 2;
";

pub fn open_rw(p: &Path) -> Result<Connection> {
    if !p.exists() {
        ensure_private_file(p)?;
    }
    let c = Connection::open(p)?;
    // ponytail: SQLite's busy handler is the retry-with-backoff; 250 ms then the hook drops the event.
    c.busy_timeout(Duration::from_millis(250))?;
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v < 2 {
        c.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
        c.execute_batch(SCHEMA)?;
    }
    // journal_size_limit: give a WAL that once grew large back to the disk at the next checkpoint.
    c.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA journal_size_limit=16777216;")?;
    // Each hook process is the last connection when it exits; by default SQLite then
    // checkpoints, fsyncs and deletes the WAL on every single event (~15 ms on macOS).
    // Regular auto-checkpoints (every 1000 pages) still run inside commits.
    c.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    Ok(c)
}

pub fn open_ro(p: &Path) -> Result<Connection> {
    let c = Connection::open_with_flags(
        p,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    c.busy_timeout(Duration::from_millis(250))?;
    Ok(c)
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Event {
    pub id: i64,
    pub ts: i64,
    pub session_id: String,
    pub event: String,
    pub agent_id: Option<String>,
    /// Kept even when empty: `Some("")` marks Claude Code's internal agents.
    pub agent_type: Option<String>,
    pub tool: Option<String>,
    pub tool_use_id: Option<String>,
    pub label: Option<String>,
    pub cwd: Option<String>,
    pub transcript: Option<String>,
    pub extra: Value,
}

pub fn insert(c: &Connection, e: &Event) -> Result<i64> {
    let extra = match &e.extra {
        Value::Object(m) if m.is_empty() => None,
        Value::Null => None,
        v => Some(v.to_string()),
    };
    c.execute(
        "INSERT INTO events(ts,session_id,event,agent_id,agent_type,tool,tool_use_id,label,cwd,transcript,extra)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
        params![e.ts, e.session_id, e.event, e.agent_id, e.agent_type, e.tool, e.tool_use_id, e.label, e.cwd, e.transcript, extra],
    )?;
    Ok(c.last_insert_rowid())
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Event> {
    let extra: Option<String> = r.get(11)?;
    Ok(Event {
        id: r.get(0)?,
        ts: r.get(1)?,
        session_id: r.get(2)?,
        event: r.get(3)?,
        agent_id: r.get(4)?,
        agent_type: r.get(5)?,
        tool: r.get(6)?,
        tool_use_id: r.get(7)?,
        label: r.get(8)?,
        cwd: r.get(9)?,
        transcript: r.get(10)?,
        extra: extra
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| Value::Object(Default::default())),
    })
}

const COLS: &str =
    "id,ts,session_id,event,agent_id,agent_type,tool,tool_use_id,label,cwd,transcript,extra";

/// Plugins can call MCP tools from their own UI (status panels poll them every few seconds).
/// Those fire tool hooks too, but no agent asked for them.
pub const PLUGIN_CALL: &str = "toolu_plugin_";
const REAL: &str = "(tool_use_id IS NULL OR tool_use_id NOT LIKE 'toolu\\_plugin\\_%' ESCAPE '\\')";

/// Events with id > `after`, but only for sessions that have any event at or after `min_ts`
/// (so a session that started before the window still loads in full). Also returns the
/// highest id in the table: the cursor for the next call.
pub fn load(c: &Connection, after: i64, min_ts: i64) -> Result<(Vec<Event>, i64)> {
    let max: i64 = c.query_row("SELECT coalesce(max(id), 0) FROM events", [], |r| r.get(0))?;
    if max == after {
        return Ok((vec![], max));
    }
    // what is new speaks for its own session: only the first read has to look for the others
    let active = match after {
        0 => format!(
            "session_id IN (SELECT DISTINCT session_id FROM events WHERE ts >= ?2 AND {REAL})"
        ),
        _ => "ts >= ?2".into(),
    };
    let sql = format!(
        "SELECT {COLS} FROM events WHERE id > ?1 AND id <= ?3 AND {REAL} AND {active} ORDER BY id"
    );
    let mut st = c.prepare_cached(&sql)?;
    let v = st
        .query_map(params![after, min_ts, max], row)?
        .collect::<rusqlite::Result<_>>()?;
    Ok((v, max))
}

pub fn load_session(c: &Connection, sid: &str) -> Result<Vec<Event>> {
    let sql = format!("SELECT {COLS} FROM events WHERE session_id = ?1 AND {REAL} ORDER BY id");
    let mut st = c.prepare_cached(&sql)?;
    let v = st.query_map([sid], row)?.collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

/// Resolve a full or prefix session id.
pub fn find_session(c: &Connection, prefix: &str) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT session_id FROM events WHERE session_id LIKE ?1 || '%' ORDER BY id DESC LIMIT 1",
        [prefix],
        |r| r.get(0),
    )
    .optional()?)
}

pub fn prune(c: &Connection, before_ts: i64) -> Result<usize> {
    c.execute("DELETE FROM messages WHERE ts < ?1", [before_ts])?;
    Ok(c.execute("DELETE FROM events WHERE ts < ?1", [before_ts])?)
}

pub fn set_block(c: &Connection, sid: &str, on: bool) -> Result<()> {
    c.execute(
        "INSERT INTO flags(session_id, block_spawn) VALUES(?1, ?2)
         ON CONFLICT(session_id) DO UPDATE SET block_spawn = excluded.block_spawn",
        params![sid, on as i64],
    )?;
    Ok(())
}

pub fn blocked(c: &Connection, sid: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT block_spawn FROM flags WHERE session_id = ?1",
        [sid],
        |r| r.get::<_, i64>(0),
    )
    .optional()?
        == Some(1))
}

pub fn blocked_all(c: &Connection) -> Result<HashSet<String>> {
    let mut st = c.prepare_cached("SELECT session_id FROM flags WHERE block_spawn = 1")?;
    let v = st
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(v)
}

pub fn tail_get(c: &Connection, path: &str) -> Option<String> {
    c.query_row("SELECT state FROM tails WHERE path = ?1", [path], |r| {
        r.get(0)
    })
    .optional()
    .ok()
    .flatten()
}

pub fn tail_put(c: &Connection, path: &str, state: &str) -> Result<()> {
    c.execute(
        "INSERT INTO tails(path, state) VALUES(?1, ?2)
         ON CONFLICT(path) DO UPDATE SET state = excluded.state",
        params![path, state],
    )?;
    Ok(())
}
