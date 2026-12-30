//! Commands and the real terminal, against a stand-in for `rex` (docs/EDGE_CASES.md, J).
mod common;
use common::*;
use ratatui::crossterm::event::KeyCode;
use serde_json::json;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command};

const BLOCK: &str = "block:01a29c50-0191-75a5-af08-040a35b34269";
/// Shows the file `screen`, and writes down what is typed into it.
const REX: &str = r#"#!/bin/sh
D=$(dirname "$0")
[ "$1" = --timeout ] && shift 2
box() { printf '\342\224\200\342\224\200\342\224\200\342\224\200\n\342\235\257 %s\n\342\224\200\342\224\200\342\224\200\342\224\200\n' "$1" > "$D/screen"; }
case $1 in
capture) [ -e "$D/closed" ] && exit 1; cat "$D/screen" ;;
send) T=$(cat); printf 'text %s\n' "$T" >> "$D/log"; box "$T" ;;
send-key) for K; do :; done; K=$2; [ "$K" = -b ] && K=$4
  echo "key $K" >> "$D/log"
  if [ -e "$D/next" ]; then mv "$D/next" "$D/screen"; else box ''; fi ;;
esac
"#;
const FREE: &str = "hello\n────\n❯ \n────\n";
const PICKER: &str = "▔▔▔▔\n   Select model\n   ❯ 1. Haiku\n     2. Sonnet\n   Esc to cancel\n";

fn script(p: &Path, text: &str) {
    fs::write(p, text).unwrap();
    fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
}

struct Rig {
    t: T,
    process: Child,
}
impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
impl Rig {
    /// An open chat with session `s1`, which runs in a pane.
    fn new() -> Rig {
        let mut t = T::new(150, 40);
        let d = t.dir.path().to_path_buf();
        script(&d.join("rex"), REX);
        // `ps` shows the environment of ordinary programs only, not of the ones in /bin
        let exe = std::env::current_exe().unwrap();
        let process = Command::new(exe)
            .args(["stand_in", "--ignored", "--exact"])
            .env("REX_BLOCK", BLOCK)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        fs::create_dir(d.join("sessions")).unwrap();
        let v = json!({"pid": process.id(), "sessionId": "s1", "cwd": "/w/s1", "status": "idle"});
        fs::write(d.join("sessions/1.json"), v.to_string()).unwrap();
        t.app.registry = Some(d.join("sessions"));
        t.app.rex = d.join("rex");
        t.busy("s1");
        t.hook("s1", "Stop", json!({}));
        t.tick(10);
        t.select("s1");
        t.press(KeyCode::Enter);
        let r = Rig { t, process };
        r.screen(FREE);
        r
    }
    fn screen(&self, s: &str) {
        fs::write(self.t.dir.path().join("screen"), s).unwrap();
    }
    fn next(&self, s: &str) {
        fs::write(self.t.dir.path().join("next"), s).unwrap();
    }
    fn log(&self) -> Vec<String> {
        let s = fs::read_to_string(self.t.dir.path().join("log")).unwrap_or_default();
        s.lines().map(String::from).collect()
    }
    /// A few frames go by.
    fn wait(&mut self) {
        for _ in 0..4 {
            self.t.tick(400);
            let now = self.t.now;
            self.t.app.look(now);
        }
    }
}

/// Not a test: the process the stand-in session belongs to.
#[test]
#[ignore]
fn stand_in() {
    if std::env::var("REX_BLOCK").as_deref() == Ok(BLOCK) {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

#[test]
fn menu_like_claude_code() {
    let mut t = T::new(150, 40);
    t.busy("s1");
    t.tick(10);
    t.select("s1");
    t.press(KeyCode::Enter);
    has(&t.screen(), &["/ for commands"]);
    t.type_in("/");
    has(&t.screen(), &["/add-dir", "/btw"]);
    t.type_in("mo");
    let out = t.screen();
    has(&out, &["/model", "Set the AI model"]);
    assert!(!out.contains("/btw"), "{out}");
    t.press(KeyCode::Tab);
    has(&t.screen(), &["/model "]);
    assert!(!t.screen().contains("Set the AI model"), "done choosing");
    t.ctrl('u');
    // esc closes the menu, not the chat; typing on brings it back
    t.type_in("/re");
    has(&t.screen(), &["/resume", "/rewind"]);
    t.press(KeyCode::Esc);
    assert!(!t.screen().contains("/resume"));
    t.type_in("s");
    has(&t.screen(), &["/resume"]);
    t.ctrl('u');
    t.type_in("/rew");
    let (x, y) = t.find("/rewind");
    t.click(x, y);
    t.type_in("x");
    has(&t.screen(), &["/rewind x"]);
    // arrows choose
    t.ctrl('u');
    t.type_in("/re");
    let first = t.app.menu()[0].name.clone();
    let second = t.app.menu()[1].name.clone();
    t.press(KeyCode::Down);
    t.press(KeyCode::Tab);
    has(&t.screen(), &[&format!("/{second} ")]);
    assert_ne!(first, second);
}

#[test]
fn menu_asks_claude_code() {
    let mut t = T::new(150, 40);
    let bin = t.dir.path().join("claude");
    let v = json!({"type": "control_response", "response": {"request_id": "0", "response": {"commands": [
        {"name": "my:own", "description": "Mine alone", "argumentHint": "<x>"}]}}});
    script(&bin, &format!("#!/bin/sh\ncat > /dev/null\necho '{v}'\n"));
    t.app.claude = Some(bin);
    let here = t.dir.path().to_string_lossy().to_string();
    t.hook(
        "s1",
        "UserPromptSubmit",
        json!({"prompt": "go", "cwd": here}),
    );
    t.tick(10);
    let i = t.app.rows.iter().position(|r| r.master).unwrap();
    t.app.select(i);
    t.press(KeyCode::Enter);
    t.type_in("/own");
    for _ in 0..100 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        t.tick(10);
        if !t.app.menu().is_empty() {
            break;
        }
    }
    has(&t.screen(), &["/my:own", "<x>", "Mine alone"]);
}

#[test]
fn command_runs_in_the_terminal() {
    let mut r = Rig::new();
    r.t.type_in("/compact keep the plan");
    r.t.press(KeyCode::Enter);
    assert_eq!(r.log(), ["text /compact keep the plan", "key enter"]);
    assert!(r.t.queued("s1").is_empty());
    r.wait();
    let out = r.t.screen();
    assert!(!out.contains("terminal ·"), "nothing to answer:\n{out}");
    assert!(!out.contains("/compact keep"), "the box is empty again");
}

#[test]
fn picker_shows_up_here() {
    let mut r = Rig::new();
    r.next(PICKER);
    r.t.type_in("/model");
    r.t.press(KeyCode::Enter);
    r.wait();
    has(
        &r.t.screen(),
        &["s1's terminal", "Select model", "2. Sonnet"],
    );
    r.next(PICKER);
    r.t.press(KeyCode::Down);
    r.wait();
    has(&r.t.screen(), &["Select model"]);
    r.t.press(KeyCode::Esc);
    r.wait();
    let out = r.t.screen();
    assert!(!out.contains("s1's terminal"), "back by itself:\n{out}");
    has(&out, &["Message s1"]);
    assert_eq!(
        r.log(),
        ["text /model", "key enter", "key down", "key escape"]
    );
}

#[test]
fn never_disturbs_a_draft() {
    let mut r = Rig::new();
    r.screen("────\n❯ half a thought\n────\n");
    r.t.type_in("/clear");
    r.t.press(KeyCode::Enter);
    assert!(r.log().is_empty());
    has(&r.t.screen(), &["not sent", "unsent message", "/clear"]);
}

#[test]
fn question_first() {
    let mut r = Rig::new();
    r.screen(PICKER);
    r.t.type_in("/clear");
    r.t.press(KeyCode::Enter);
    assert!(r.log().is_empty());
    r.wait();
    has(&r.t.screen(), &["Select model"]);
    r.t.press(KeyCode::Esc);
    r.wait();
    has(&r.t.screen(), &["/clear"]);
}

#[test]
fn command_without_a_terminal() {
    let mut t = T::new(150, 40);
    t.busy("s1");
    t.tick(10);
    t.select("s1");
    t.press(KeyCode::Enter);
    t.type_in("/compact");
    t.press(KeyCode::Enter);
    has(&t.screen(), &["not sent", "Rex", "/compact"]);
    assert!(t.queued("s1").is_empty());
    t.ctrl('u');
    t.type_in("/tmp/x is full");
    t.press(KeyCode::Enter);
    assert_eq!(t.queued("s1").len(), 1, "that is a message");
}

#[test]
fn command_to_a_subagent() {
    let mut t = T::sim(150, 40);
    t.select("Draft migration plan");
    t.press(KeyCode::Enter);
    t.type_in("/compact");
    t.press(KeyCode::Enter);
    has(&t.screen(), &["commands go to the main agent", "/compact"]);
}

#[test]
fn message_wakes_an_idle_session() {
    let mut r = Rig::new();
    has(&r.t.screen(), &["Message s1 (starts a new turn)"]);
    r.t.type_in("carry on");
    r.t.press(KeyCode::Enter);
    assert_eq!(r.log(), ["text carry on", "key enter"]);
    assert!(r.t.queued("s1").is_empty());
    r.screen("────\n❯ half a thought\n────\n");
    r.t.type_in("and this");
    r.t.press(KeyCode::Enter);
    assert_eq!(r.t.queued("s1").len(), 1, "kept for later");
}

#[test]
fn answer_from_the_map() {
    let mut r = Rig::new();
    r.t.press(KeyCode::Esc);
    r.t.press(KeyCode::Char('1'));
    r.t.busy("s1");
    let x = tool(None, "Bash", "b", json!({"command": "cargo test"}));
    r.t.hook("s1", "PreToolUse", x.clone());
    r.t.hook("s1", "PermissionRequest", x);
    r.t.tick(10);
    has(&r.t.screen(), &["Waiting for you", "a answers it here"]);
    r.screen("Bash command\n   cargo test\n ❯ 1. Yes\n   2. No\n");
    r.t.press(KeyCode::Char('a'));
    r.wait();
    has(&r.t.screen(), &["s1's terminal", "1. Yes"]);
    r.t.press(KeyCode::Enter);
    r.wait();
    assert_eq!(r.log(), ["key enter"]);
    assert!(!r.t.screen().contains("s1's terminal"));
}

#[test]
fn keys_reach_it_in_order() {
    let mut r = Rig::new();
    r.t.ctrl('t');
    r.wait();
    has(&r.t.screen(), &["s1's terminal", "hello"]);
    r.t.type_in("quit?");
    r.t.press(KeyCode::Left);
    r.t.type_in("q");
    r.t.press(KeyCode::BackTab);
    r.t.ctrl('o');
    r.t.press(KeyCode::Esc);
    r.wait();
    has(&r.t.screen(), &["s1's terminal"]);
    assert!(!r.t.ctrl('c'), "does not quit agentdash either");
    assert!(!r.t.screen().contains("s1's terminal"));
    r.t.ctrl('t');
    r.wait();
    r.t.ctrl('q');
    assert!(!r.t.screen().contains("s1's terminal"));
    let want = [
        "text quit?",
        "key left",
        "text q",
        "key shift+tab",
        "key ctrl+o",
        "key escape",
    ];
    assert_eq!(r.log(), want);
}

#[test]
fn terminal_goes_away() {
    let mut r = Rig::new();
    r.t.ctrl('t');
    r.wait();
    fs::write(r.t.dir.path().join("closed"), "").unwrap();
    r.wait();
    let out = r.t.screen();
    assert!(!out.contains("s1's terminal"), "{out}");
    has(&out, &["does not answer"]);
}

#[test]
fn control_characters_are_removed() {
    let mut r = Rig::new();
    r.t.app.paste("one\x1b[201~\x03\ntwo".into());
    r.t.press(KeyCode::Enter);
    let log = r.log().join("|");
    assert_eq!(
        log, "text \u{1b}[200~one[201~|two\u{1b}[201~|key enter",
        "one paste, one enter"
    );
}

#[test]
fn same_folder_different_names() {
    let mut t = T::new(150, 40);
    for s in ["one", "two"] {
        t.hook(
            s,
            "UserPromptSubmit",
            json!({"prompt": "go", "cwd": "/w/api"}),
        );
    }
    t.hook(
        "three",
        "UserPromptSubmit",
        json!({"prompt": "go", "cwd": "/w/web"}),
    );
    t.tick(10);
    t.press(KeyCode::Char('1'));
    let out = t.screen();
    has(&out, &["api · one", "api · two", " web "]);
    t.hook("two", "SessionEnd", json!({"reason": "exit"}));
    t.tick(10);
    let out = t.screen();
    assert!(!out.contains("api · one"), "only one left:\n{out}");
}

#[test]
fn transcript_that_comes_later() {
    let mut r = Rig::new();
    let d = r.t.dir.path().to_path_buf();
    let v = json!({"pid": r.process.id(), "sessionId": "new", "cwd": "/w/new", "status": "idle", "statusUpdatedAt": NOW});
    fs::write(d.join("sessions/1.json"), v.to_string()).unwrap();
    r.t.tick(500);
    r.t.select("new");
    fs::create_dir_all(d.join("projects/x")).unwrap();
    r.t.say(&d.join("projects/x/new.jsonl"), "here I am");
    r.t.tick(500);
    has(&r.t.screen(), &["here I am"]);
}
