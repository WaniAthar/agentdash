//! Render the dashboard on simulator data with TestBackend and snapshot it.
use agentdash::config::Config;
use agentdash::simulate::{populate, DEMO_CONFIG};
use agentdash::tui::{draw, App};
use ratatui::backend::TestBackend;
use ratatui::Terminal;

const NOW: i64 = 1_796_300_000_000; // fixed clock

fn app(w: u16, h: u16) -> (App, Terminal<TestBackend>, tempfile::TempDir) {
    std::env::set_var("TZ", "UTC");
    std::env::set_var("AGENTDASH_CONFIG", "/nonexistent/agentdash.toml");
    let d = tempfile::tempdir().unwrap();
    let dbp = d.path().join("sim.db");
    populate(&dbp, d.path(), NOW).unwrap();
    let cfg: Config = toml::from_str(DEMO_CONFIG).unwrap();
    let mut a = App::new(dbp, cfg);
    a.refresh(NOW);
    (a, Terminal::new(TestBackend::new(w, h)).unwrap(), d)
}

fn render(a: &mut App, t: &mut Terminal<TestBackend>) -> String {
    t.draw(|f| draw(f, a)).unwrap();
    format!("{}", t.backend())
}

#[test]
fn main_screen_wide() {
    let (mut a, mut t, _d) = app(180, 46);
    insta::assert_snapshot!("main_wide", render(&mut a, &mut t));
}

#[test]
fn main_screen_narrow_shows_all_sessions() {
    let (mut a, mut t, _d) = app(120, 42);
    a.show_all = true;
    a.refresh(NOW);
    insta::assert_snapshot!("main_narrow_all", render(&mut a, &mut t));
}

#[test]
fn detail_and_help_render() {
    let (mut a, mut t, _d) = app(150, 44);
    // select the finished explorer of recipe-api
    let i = a
        .rows
        .iter()
        .position(|r| r.agent.description == "Map recipe data flow")
        .unwrap();
    a.table.select(Some(i));
    a.selected = Some(a.rows[i].key.clone());
    a.detail = true;
    let out = render(&mut a, &mut t);
    for want in [
        "DETAIL",
        "tool_response.agentId",
        "reported",
        "final-turn context",
        "TIMELINE",
        "SubagentStop",
    ] {
        assert!(out.contains(want), "missing {want}:\n{out}");
    }
    let tmp = _d.path().to_string_lossy().to_string();
    insta::assert_snapshot!("detail_subagent", out.replace(&tmp, "<tmp>"));
    a.detail = false;
    a.help = true;
    assert!(render(&mut a, &mut t).contains("STATUS"));
}

#[test]
fn model_counts_match_scenario() {
    let (a, _t, _d) = app(100, 30);
    let names: Vec<String> = a
        .sessions
        .iter()
        .map(|s| format!("{}:{}", s.cwd, s.root.status.label()))
        .collect();
    assert_eq!(
        names,
        [
            "/work/recipe-api:running",
            "/work/photo-gallery:waiting",
            "/work/travel-notes:ended",
            "/work/weather-service:stale"
        ]
    );
    let pa = &a.sessions[0];
    assert_eq!(pa.running_subagents(), 3); // a2 waiting, a3 running, a4 background
    assert!(a.tok_today > 0 && a.spark.iter().any(|&x| x > 0));
}
