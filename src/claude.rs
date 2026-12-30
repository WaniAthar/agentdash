//! What agentdash asks Claude Code itself: its commands, and how much of the plan is left.
//! Neither uses a model. Hooks are off for these runs, or they would show up on the dashboard.
use crate::transcript::rfc3339;
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Put questions to `claude` in `dir`; its answers in the same order, Null where it had none.
/// This is the protocol of the Agent SDK.
fn ask(claude: &Path, dir: &str, questions: &[&str]) -> Vec<Value> {
    let q = |(i, what): (usize, &&str)| {
        let v = json!({"type": "control_request", "request_id": i.to_string(), "request": {"subtype": what}});
        format!("{v}\n")
    };
    let input: String = questions.iter().enumerate().map(q).collect();
    let run = || {
        let mut p = Command::new(claude)
            .args(["-p", "--verbose", "--input-format", "stream-json"])
            .args(["--output-format", "stream-json"])
            .args(["--settings", "{\"disableAllHooks\":true}"])
            .args(["--strict-mcp-config", "--no-session-persistence"])
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let _ = p.stdin.take()?.write_all(input.as_bytes());
        Some(p.wait_with_output().ok()?.stdout)
    };
    let out = run().unwrap_or_default();
    answers(&String::from_utf8_lossy(&out), questions.len())
}

fn answers(out: &str, n: usize) -> Vec<Value> {
    let mut all = vec![Value::Null; n];
    for l in out.lines() {
        let Ok(mut v) = serde_json::from_str::<Value>(l) else {
            continue;
        };
        let id = v["response"]["request_id"]
            .as_str()
            .and_then(|i| i.parse().ok());
        if let Some(x) = id.and_then(|i: usize| all.get_mut(i)) {
            *x = v["response"]["response"].take();
        }
    }
    all
}

/// One line, safe to show.
fn line(v: &Value) -> String {
    let s = v.as_str().unwrap_or("").split_whitespace();
    crate::redact::safe(&s.collect::<Vec<_>>().join(" "), 200)
}

// ── commands ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Cmd {
    pub name: String,
    pub about: String,
    /// What it takes, like `[model]`.
    pub hint: String,
    pub aliases: Vec<String>,
}

/// Commands that only exist on screen are missing from the list Claude Code gives. They come
/// from its manual, which is read again after every update of Claude Code.
const MANUAL: &str = "https://code.claude.com/docs/en/commands.md";
/// The same, for as long as the manual was never read. A command that is missing from the
/// menu still works when typed in full.
const ON_SCREEN: &[(&str, &str, &str)] = &[
    ("add-dir", "<path>", "Add a folder Claude may work in"),
    (
        "artifacts",
        "",
        "Artifacts you own or that are shared with you",
    ),
    (
        "background",
        "[prompt]",
        "Go on in the background and free this terminal",
    ),
    (
        "branch",
        "[name]",
        "Branch the conversation here, to try something else",
    ),
    (
        "btw",
        "[question]",
        "A side question that stays out of the conversation",
    ),
    ("cd", "<path>", "Move the session to another folder"),
    ("changelog", "", "What is new in each version"),
    ("chrome", "", "Claude in Chrome settings"),
    ("copy", "[N]", "Copy the last answer to the clipboard"),
    ("desktop", "", "Continue in the desktop app"),
    ("diff", "", "Review the changes in your working tree"),
    ("exit", "", "Quit Claude Code"),
    ("export", "[file]", "Save the conversation as text"),
    ("feedback", "[report]", "Send feedback about Claude Code"),
    (
        "fork",
        "[prompt]",
        "Copy the conversation into a background session",
    ),
    ("help", "", "Help and commands"),
    ("hooks", "", "Configured hooks"),
    ("ide", "", "IDE connections and their status"),
    ("keybindings", "", "Open your keyboard shortcuts file"),
    ("login", "", "Sign in"),
    ("logout", "", "Sign out"),
    ("memory", "", "Edit CLAUDE.md files and memory"),
    ("permissions", "", "What Claude may do without asking"),
    ("plan", "[description]", "Plan first, change nothing yet"),
    ("plugin", "[subcommand]", "Manage plugins"),
    ("privacy-settings", "", "View and change privacy settings"),
    ("remote-control", "", "Use this session from claude.ai"),
    ("restart", "", "Restart Claude Code and resume this session"),
    ("resume", "[session]", "Resume another conversation"),
    (
        "rewind",
        "",
        "Take the conversation or the code back to an earlier point",
    ),
    ("sandbox", "", "Turn the sandbox on or off"),
    (
        "ship",
        "[level] [pr]",
        "Commit, push and open a pull request",
    ),
    ("skills", "", "Available skills and what they cost"),
    ("status", "", "Version, model, account, connection"),
    ("statusline", "", "Set up the status line"),
    ("steward", "[pr]", "Watch the open pull request"),
    ("stop", "", "Stop this background session"),
    (
        "subtask",
        "<task>",
        "Give a copy of this conversation a task",
    ),
    ("tasks", "", "Background work in this session"),
    ("teleport", "", "Bring a cloud session into this terminal"),
    ("theme", "", "Change the colors"),
    (
        "tui",
        "[classic|fullscreen]",
        "How Claude Code draws itself",
    ),
    ("upgrade", "", "Switch to a higher plan"),
    ("voice", "", "Talk instead of typing"),
    ("workflows", "", "Progress of workflows"),
];
/// The ones worth having even if Claude Code does not answer.
const BASIC: &[(&str, &str, &str)] = &[
    ("clear", "[name]", "Start over with empty context"),
    (
        "compact",
        "[instructions]",
        "Free up context by summarizing the conversation",
    ),
    ("config", "[key=value]", "Settings"),
    ("context", "", "What fills the context"),
    ("effort", "[level]", "How hard Claude thinks"),
    ("mcp", "", "MCP servers"),
    ("model", "[model]", "Set the AI model"),
    ("rename", "[name]", "Rename the session"),
    ("usage", "", "Cost, plan limits and what uses them up"),
];

fn table(t: &[(&str, &str, &str)]) -> Vec<Cmd> {
    let cmd = |(name, hint, about): &(&str, &str, &str)| Cmd {
        name: name.to_string(),
        about: about.to_string(),
        hint: hint.to_string(),
        aliases: vec![],
    };
    t.iter().map(cmd).collect()
}

/// `2.1.358` as numbers.
fn version(s: &str) -> Vec<u32> {
    s.split('.').map_while(|p| p.parse().ok()).collect()
}

/// The commands in the manual that `have` knows. Skills are left out: Claude Code lists the
/// ones that are really there itself.
fn manual(page: &str, have: &str) -> Vec<Cmd> {
    let have = version(have);
    let row = |l: &str| {
        let l = l.replace("\\|", "¦");
        let mut cells = l.strip_prefix("| `/")?.splitn(2, "` |");
        let (head, about) = (
            cells.next()?,
            cells.next()?.trim().trim_end_matches('|').trim(),
        );
        let (name, hint) = head.split_once(' ').unwrap_or((head, ""));
        let gone = ["Removed", "Alias for", "**[Skill]", "**[Workflow]"];
        if gone.iter().any(|g| about.starts_with(g)) {
            return None;
        }
        let needs = about.split("Requires Claude Code v").nth(1);
        let needs = needs.map(|v| v.split(' ').next().unwrap_or("").trim_end_matches('.'));
        if needs.is_some_and(|v| !have.is_empty() && version(v) > have) {
            return None;
        }
        // [text](link) -> text, and the first sentence only
        let mut text = String::new();
        let mut rest = about;
        while let Some((a, b)) = rest.split_once("](") {
            text.push_str(&a.replacen('[', "", 1));
            rest = b.split_once(')').map_or("", |x| x.1);
        }
        text.push_str(rest);
        let text = text.replace(['`', '*'], "");
        let text = text.split(". ").next().unwrap_or("").trim_end_matches('.');
        Some(Cmd {
            name: name.into(),
            about: crate::redact::safe(text, 200),
            hint: hint.replace('¦', "|"),
            aliases: vec![],
        })
    };
    page.lines().filter_map(row).collect()
}

/// The manual, from `file` if that was read for this version and less than a day ago.
fn read_manual(file: &Path, version: &str) -> String {
    let stamp = format!("<!-- {version} -->\n");
    let old = fs::read_to_string(file).unwrap_or_default();
    let age = fs::metadata(file).and_then(|m| m.modified()).ok();
    let age = age.and_then(|t| t.elapsed().ok());
    if old.starts_with(&stamp) && age.is_some_and(|a| a.as_secs() < 86_400) {
        return old;
    }
    let get = Command::new("curl")
        .args(["-fsSL", "--proto", "=https", "--max-time", "10", MANUAL])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let page = get.map_or(vec![], |o| o.stdout);
    let page = String::from_utf8_lossy(&page);
    if manual(&page, "").len() < 10 {
        return old; // offline, or no longer a page we can read
    }
    let new = stamp + &page;
    let _ = fs::write(file, &new);
    new
}

/// Claude Code's own list, plus what it leaves out.
pub fn commands(answer: &Value, page: &str) -> Vec<Cmd> {
    let words = |v: &Value| {
        v.as_array()
            .map_or(vec![], |a| a.iter().map(line).collect())
    };
    let mut all: Vec<Cmd> = answer["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| Cmd {
            name: line(&c["name"]),
            about: line(c.get("menuDescription").unwrap_or(&c["description"])),
            hint: line(&c["argumentHint"]),
            aliases: words(&c["aliases"]),
        })
        .collect();
    let mut more = manual(page, answer["claude_code_version"].as_str().unwrap_or(""));
    if more.is_empty() {
        more = table(ON_SCREEN);
    }
    if all.is_empty() {
        more.extend(table(BASIC));
    }
    for c in more {
        if !all
            .iter()
            .any(|a| a.name == c.name || a.aliases.contains(&c.name))
        {
            all.push(c);
        }
    }
    let word = |n: &str| is_command(&format!("/{n}")) && !n.contains(' ');
    let gone = |c: &Cmd| c.name.starts_with("__") || c.about.starts_with("(removed)");
    all.retain(|c| word(&c.name) && !gone(c));
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// `keep`: where the manual is kept.
pub fn ask_commands(claude: &Path, dir: &str, keep: &Path) -> Vec<Cmd> {
    let a = ask(claude, dir, &["initialize"]).remove(0);
    let page = match a["claude_code_version"].as_str() {
        Some(v) => read_manual(keep, v),
        None => fs::read_to_string(keep).unwrap_or_default(),
    };
    commands(&a, &page)
}

/// Does this start with a command, and not with a path?
pub fn is_command(text: &str) -> bool {
    let word = text.split_whitespace().next().unwrap_or("");
    text.starts_with('/')
        && word.len() > 1
        && word[1..].starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && word[1..]
            .chars()
            .all(|c| c.is_alphanumeric() || "-_:.".contains(c))
}

/// Commands for what was typed after the slash, best first.
pub fn find<'a>(all: &'a [Cmd], typed: &str) -> Vec<&'a Cmd> {
    let t = typed.to_lowercase();
    let rank = |c: &Cmd| {
        let own = c.name.rsplit(':').next().unwrap_or("");
        let alias = |f: &dyn Fn(&str) -> bool| c.aliases.iter().any(|a| f(a));
        match () {
            _ if c.name == t || alias(&|a| a == t) => 0,
            _ if c.name.starts_with(&t) => 1,
            _ if own.starts_with(&t) || alias(&|a| a.starts_with(&t)) => 2,
            _ if c.name.contains(&t) => 3,
            _ => 9,
        }
    };
    let mut v: Vec<(u8, bool, &Cmd)> = all
        .iter()
        .map(|c| (rank(c), c.name.contains(':'), c))
        .filter(|x| x.0 < 9)
        .collect();
    v.sort_by_key(|x| (x.0, x.1)); // stable: by name within
    v.into_iter().map(|x| x.2).collect()
}

// ── limits ───────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Limit {
    pub name: String,
    /// Percent.
    pub used: f64,
    /// When it began and when it starts over.
    pub start: i64,
    pub end: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Limits {
    pub list: Vec<Limit>,
    /// What uses the most, according to Claude Code: percent of the last 24 hours, what to do.
    pub tips: Vec<(u64, String)>,
    /// A request to Claude to do something about it.
    pub fix: String,
}

/// The answer to `get_usage`. Not a documented format, so every part of it is optional.
pub fn limits(v: &Value) -> Limits {
    let one = |x: &Value| {
        let end = rfc3339(x["resets_at"].as_str()?)?;
        let kind = x["kind"].as_str()?;
        let (name, long) = match kind.strip_prefix("weekly_") {
            None if kind == "session" => ("This 5 hours".to_string(), 5 * 3_600_000),
            Some("all") => ("This week".into(), 7 * 86_400_000),
            Some(what) => (
                format!("This week, {}", what.replace('_', " ")),
                7 * 86_400_000,
            ),
            None => return None,
        };
        Some(Limit {
            name: crate::redact::safe(&name, 40),
            used: x["percent_precise"].as_f64().or(x["percent"].as_f64())?,
            start: end - long,
            end,
        })
    };
    let day = &v["behaviors"]["day"];
    let tip = |x: &Value| {
        let (what, more) = (line(&x["title"]), line(&x["detail"]));
        let sep = if more.is_empty() { "" } else { " · " };
        Some((x["pct"].as_u64()?, format!("{what}{sep}{more}")))
    };
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    Limits {
        list: list(&v["rate_limits"]["limits"])
            .iter()
            .filter_map(one)
            .collect(),
        tips: list(&day["recommendations"])
            .iter()
            .filter_map(tip)
            .collect(),
        fix: day["fix"]["messages"][0]
            .as_str()
            .map_or(String::new(), |s| {
                s.lines()
                    .map(|l| crate::redact::safe(l, 400))
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
    }
}

pub fn ask_limits(claude: &Path) -> Limits {
    let dir = crate::db::home();
    limits(&ask(claude, &dir.to_string_lossy(), &["initialize", "get_usage"]).remove(1))
}

#[derive(Debug, PartialEq)]
pub enum Pace {
    /// Percent used by the reset.
    Fine(u64),
    /// The moment it is used up, before the reset.
    Out(i64),
}

impl Limit {
    /// If it goes on like this. None if it is too early to tell.
    pub fn pace(&self, now: i64) -> Option<Pace> {
        let (gone, all) = (now - self.start, self.end - self.start);
        if gone * 30 < all || now >= self.end || self.used < 1. {
            return None;
        }
        let full = gone as f64 * 100. / self.used;
        Some(if full < all as f64 {
            Pace::Out(self.start + full as i64)
        } else {
            Pace::Fine((self.used * all as f64 / gone as f64) as u64)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_command_list() {
        let a = json!({"claude_code_version": "2.1.358", "commands": [
            {"name": "usage", "description": "Long", "menuDescription": "Short", "argumentHint": "", "aliases": ["cost"]},
            {"name": "my:skill", "description": "Two\nlines", "argumentHint": "<x>"},
            {"name": "__hidden", "description": ""}, {"name": "hidden", "description": "(removed) Ask"}, {"name": "bad name"}, {"description": "no name"}, 7]});
        let c = commands(&a, "");
        let get = |n: &str| c.iter().find(|c| c.name == n);
        assert_eq!(get("usage").unwrap().about, "Short");
        assert_eq!(get("my:skill").unwrap().about, "Two lines");
        assert!(get("btw").is_some(), "known without the manual");
        assert!(get("model").is_none(), "it would have said so");
        assert!(!c
            .iter()
            .any(|c| c.name.contains("hidden") || c.name.contains(' ')));
        let names =
            |t: &str| -> Vec<&str> { find(&c, t).iter().map(|c| c.name.as_str()).collect() };
        assert_eq!(names("cost")[0], "usage");
        assert_eq!(names("skill"), ["skills", "my:skill"]);
        assert!(names("nothing-like-it").is_empty());
        for bad in [Value::Null, json!(3), json!({"commands": 3})] {
            assert!(
                commands(&bad, "").iter().any(|c| c.name == "compact"),
                "{bad}"
            );
        }
        let none = Path::new("/nonexistent/claude");
        assert!(ask_commands(none, "/", none).len() > 20);
        let out = "junk\n{\"response\":{\"request_id\":\"1\",\"response\":{\"a\":1}}}\n{\"response\":{\"request_id\":\"9\"}}";
        assert_eq!(answers(out, 2), [Value::Null, json!({"a": 1})]);
    }

    #[test]
    fn commands_follow_the_manual() {
        let page = "| Command | Purpose |\n| `/rewind` | Go [back](https://x/(a)) in `time`. More. |
| `/plan [open\\|text]` | Plan mode |\n| `/new-one` | Shiny. Requires Claude Code v2.1.400 or later. Alias: `/n` |
| `/vim` | Removed in v2.1.92. |\n| `/cost` | Alias for `/usage` |\n| `/run` | **[Skill](https://x).** Run it |
| `/broken\n| `/../x` | no |\n";
        let on = |v: &str| {
            commands(
                &json!({"claude_code_version": v, "commands": [{"name": "usage"}]}),
                page,
            )
        };
        let names = |v: &str| on(v).iter().map(|c| c.name.clone()).collect::<Vec<_>>();
        assert_eq!(names("2.1.358"), ["plan", "rewind", "usage"]);
        assert_eq!(names("2.1.400"), ["new-one", "plan", "rewind", "usage"]);
        let c = on("2.1.400");
        assert_eq!(c[0].about, "Shiny");
        assert_eq!(c[1].hint, "[open|text]");
        assert!(c[2].about.starts_with("Go back"), "{:?}", c[2]);
    }

    #[test]
    fn manual_is_kept_per_version() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("commands.md");
        fs::write(&f, "<!-- 9.9.9 -->\nkept").unwrap();
        assert_eq!(read_manual(&f, "9.9.9"), "<!-- 9.9.9 -->\nkept");
    }

    #[test]
    fn what_is_a_command() {
        for yes in ["/model", "/model opus", "/a:b-c x", "/compact\nkeep"] {
            assert!(is_command(yes), "{yes}");
        }
        for no in [
            "",
            "/",
            "/ x",
            "hi /model",
            "/tmp/x is full",
            "/Users is",
            "//",
            "/1",
        ] {
            assert!(!is_command(no), "{no}");
        }
    }

    #[test]
    fn reads_the_limits() {
        let at = "2026-12-30T12:00:00+00:00";
        let l = limits(&json!({"rate_limits": {"limits": [
                {"kind": "session", "percent": 18, "percent_precise": 17.6, "resets_at": at},
                {"kind": "weekly_all", "percent": 9, "resets_at": at},
                {"kind": "weekly_opus", "percent": 3, "resets_at": at},
                {"kind": "new_kind", "percent": 3, "resets_at": at}, {"kind": "session"}, 5]},
            "behaviors": {"day": {"recommendations": [{"pct": 82, "title": "Do this", "detail": "run /clear"}, {"title": "x"}],
                "fix": {"messages": ["Fix it.\n1. So"]}}}}));
        let names: Vec<&str> = l.list.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["This 5 hours", "This week", "This week, opus"]);
        assert_eq!((l.list[0].used, l.list[1].used), (17.6, 9.));
        assert_eq!(l.list[0].end - l.list[0].start, 5 * 3_600_000);
        assert_eq!(l.tips, [(82, "Do this · run /clear".to_string())]);
        assert_eq!(l.fix, "Fix it.\n1. So");
    }

    #[test]
    fn limits_that_are_not() {
        for odd in [
            Value::Null,
            json!({"rate_limits": null}),
            json!({"rate_limits": {"limits": [{"kind": "session", "percent": "x", "resets_at": "soon"}]}}),
        ] {
            assert_eq!(limits(&odd), Limits::default());
        }
        assert_eq!(
            ask_limits(Path::new("/nonexistent/claude")),
            Limits::default()
        );
    }

    #[test]
    fn pace() {
        let h = 3_600_000;
        let l = |used| Limit {
            used,
            end: 5 * h,
            ..Limit::default()
        };
        assert_eq!(l(50.).pace(h / 10), None, "too early");
        assert_eq!(l(0.).pace(h), None);
        assert_eq!(l(15.).pace(h), Some(Pace::Fine(75)));
        assert_eq!(l(50.).pace(h), Some(Pace::Out(2 * h)));
        assert_eq!(l(100.).pace(2 * h), Some(Pace::Out(2 * h)));
        assert_eq!(l(50.).pace(6 * h), None, "already started over");
    }
}
