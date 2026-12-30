//! docs/EDGE_CASES.md: B8 and F16.
use agentdash::db::{self, Event};

fn e(ts: i64, sid: &str, id: Option<&str>) -> Event {
    Event {
        ts,
        session_id: sid.into(),
        event: "PreToolUse".into(),
        tool_use_id: id.map(Into::into),
        ..Default::default()
    }
}

#[test]
fn load_skips_plugin_rows() {
    let d = tempfile::tempdir().unwrap();
    let c = db::open_rw(&d.path().join("e.db")).unwrap();
    db::insert(&c, &e(1, "old", Some("toolu_02"))).unwrap();
    db::insert(&c, &e(10, "real", Some("toolu_01"))).unwrap();
    db::insert(&c, &e(11, "real", Some("toolu_plugin_1"))).unwrap();
    db::insert(&c, &e(12, "real", None)).unwrap();
    // only plugin noise in the window: this session was not active
    let last = db::insert(&c, &e(13, "old", Some("toolu_plugin_2"))).unwrap();
    let (evs, max) = db::load(&c, 0, 5).unwrap();
    assert_eq!(evs.iter().map(|e| e.ts).collect::<Vec<_>>(), [10, 12]);
    assert_eq!(max, last, "the cursor moves past skipped rows");
    assert_eq!(db::load(&c, max, 5).unwrap(), (vec![], max));
}

/// A plugin can leave a hundred thousand rows a day. Reading what is new must not go through
/// them: the dashboard does that several times a second.
#[test]
fn news_is_cheap() {
    let d = tempfile::tempdir().unwrap();
    let c = db::open_rw(&d.path().join("e.db")).unwrap();
    c.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 60000)
         INSERT INTO events(ts, session_id, event, tool_use_id)
         SELECT 100 + i, 'noise', 'PreToolUse', 'toolu_plugin_' || i FROM n",
    )
    .unwrap();
    let mut last = db::load(&c, 0, 5).unwrap().1;
    let t = std::time::Instant::now();
    for i in 0..200 {
        db::insert(&c, &e(70_000 + i, "real", None)).unwrap();
        let (evs, max) = db::load(&c, last, 5).unwrap();
        assert_eq!(evs.len(), 1);
        last = max;
    }
    let took = t.elapsed();
    assert!(took.as_millis() < 1_000, "200 reads took {took:?}");
}

#[test]
fn old_schema_is_upgraded() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("e.db");
    let c = rusqlite::Connection::open(&p).unwrap();
    c.execute_batch(
        "CREATE TABLE events(id INTEGER PRIMARY KEY, ts INTEGER NOT NULL,
           session_id TEXT NOT NULL, event TEXT NOT NULL, agent_id TEXT, agent_type TEXT,
           tool TEXT, tool_use_id TEXT, label TEXT, cwd TEXT, transcript TEXT, extra TEXT);
         CREATE TABLE flags(session_id TEXT PRIMARY KEY, block_spawn INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE tails(path TEXT PRIMARY KEY, state TEXT NOT NULL);
         INSERT INTO events(ts,session_id,event) VALUES(1,'s','Stop');
         PRAGMA user_version = 1;",
    )
    .unwrap();
    drop(c);
    let c = db::open_rw(&p).unwrap();
    agentdash::inbox::send(&c, "s", None, "hi", 1).unwrap();
    assert_eq!(db::load(&c, 0, 0).unwrap().0.len(), 1, "old rows survive");
}
