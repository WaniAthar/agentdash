//! Tool calls in plain words: `Grep` -> "Searching code", `mcp__x__getUser` -> "Getting user · x".

#[derive(Debug, Clone, PartialEq)]
pub struct Doing {
    pub icon: &'static str,
    pub verb: String,
    pub detail: String,
}

impl Doing {
    pub fn text(&self) -> String {
        // "Editing a.rs", but "Searching the web: rust"
        let phrase = self.verb.contains(' ') && !self.detail.starts_with('·');
        let gap = if phrase && !self.detail.is_empty() {
            ":"
        } else {
            ""
        };
        format!("{}{gap} {}", self.verb, self.detail)
            .trim()
            .to_string()
    }
}

pub fn tool(name: &str, label: Option<&str>) -> Doing {
    let detail = label.unwrap_or("").to_string();
    let (icon, verb) = match name {
        "WebSearch" => ("⌕", "Searching the web"),
        "WebFetch" => ("⇣", "Reading a web page"),
        "Glob" => ("⌕", "Finding files"),
        "Grep" => ("⌕", "Searching code"),
        "Read" | "NotebookRead" => ("▤", "Reading"),
        "Edit" | "MultiEdit" | "NotebookEdit" => ("✎", "Editing"),
        "Write" => ("✎", "Writing"),
        "Bash" | "PowerShell" => shell(&detail),
        "Monitor" => ("◔", "Watching"),
        "Agent" | "Task" => ("◆", "Starting an agent"),
        "SendMessage" => ("✉", "Messaging another agent"),
        "Skill" => ("✦", "Using a skill"),
        "AskUserQuestion" => ("?", "Asking you a question"),
        "ExitPlanMode" => ("?", "Showing you a plan"),
        "EnterPlanMode" => ("☰", "Planning"),
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" => {
            ("☰", "Updating its to-do list")
        }
        "TaskOutput" | "BashOutput" => ("◔", "Checking a background task"),
        "TaskStop" | "KillShell" => ("■", "Stopping a background task"),
        "ToolSearch" => ("⌕", "Looking up tools"),
        "SubagentHandback" => ("↩", "Handing back results"),
        _ => return other(name, detail),
    };
    Doing {
        icon,
        verb: verb.into(),
        detail,
    }
}

/// Programs whose first argument is a subcommand (`rm build` is not a build).
const RUNNERS: &[&str] = &[
    "cargo", "npm", "pnpm", "yarn", "bun", "deno", "go", "flutter", "dart", "mvn", "mvnw",
    "gradle", "gradlew", "dotnet", "swift", "bazel", "mix", "rake", "rails", "docker", "zig",
    "next", "vite", "turbo", "nx", "make", "just",
];

/// What kind of command is it? Looks at the program each segment starts with, so
/// `cat latest.txt` is not a test run and `cd x && cargo test` is.
fn shell(cmd: &str) -> (&'static str, &'static str) {
    for seg in cmd.split(['|', ';', '&', '\n']) {
        let mut words = seg
            .split_whitespace()
            .skip_while(|w| w.contains('=') || matches!(*w, "sudo" | "time" | "npx" | "env"));
        let prog = words.next().unwrap_or("");
        let prog = prog.rsplit('/').next().unwrap_or("");
        let sub = words.find(|w| !w.starts_with(['-', '+'])).unwrap_or("");
        let sub = if sub == "run" {
            words.next().unwrap_or("")
        } else {
            sub
        };
        return match (prog, sub) {
            ("" | "cd" | "export" | "set" | "source" | ".", _) => continue,
            ("pytest" | "jest" | "vitest" | "rspec" | "phpunit" | "ctest", _) => {
                ("✓", "Running tests")
            }
            (p, s)
                if RUNNERS.contains(&p)
                    && (s == "test" || s == "nextest" || s.starts_with("test:")) =>
            {
                ("✓", "Running tests")
            }
            (
                "npm" | "pnpm" | "yarn" | "bun" | "pip" | "pip3" | "brew" | "apt" | "apt-get"
                | "gem" | "cargo" | "uv" | "poetry",
                "install" | "add" | "ci" | "i" | "sync",
            ) => ("⇣", "Installing packages"),
            ("make" | "ninja" | "tsc" | "webpack" | "xcodebuild", _) => ("⚒", "Building"),
            (p, "build" | "compile" | "assemble") if RUNNERS.contains(&p) => ("⚒", "Building"),
            ("git", _) => ("⎇", "Using git"),
            ("gh", _) => ("⎇", "Using GitHub"),
            ("curl" | "wget" | "http", _) => ("⇣", "Fetching data"),
            ("rg" | "grep" | "ag", _) => ("⌕", "Searching code"),
            ("find" | "fd", _) => ("⌕", "Finding files"),
            ("psql" | "mysql" | "sqlite3" | "redis-cli" | "mongosh", _) => {
                ("▦", "Querying a database")
            }
            _ => ("❯", "Running"),
        };
    }
    ("❯", "Running")
}

/// `getJiraIssue` / `get_jira_issue` / `Claude_Data` -> lowercase words.
fn words(s: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    let mut prev_lower = false;
    let mut fresh = true;
    for c in s.chars() {
        if !c.is_alphanumeric() {
            fresh = true;
            prev_lower = false;
            continue;
        }
        if fresh || (c.is_uppercase() && prev_lower) {
            out.push(String::new());
            fresh = false;
        }
        prev_lower = c.is_lowercase() || c.is_numeric();
        if let Some(w) = out.last_mut() {
            w.extend(c.to_lowercase());
        }
    }
    out
}

fn other(name: &str, detail: String) -> Doing {
    let make = |icon, verb: String, detail| Doing { icon, verb, detail };
    let Some(rest) = name.strip_prefix("mcp__") else {
        let n = if name.is_empty() { "a tool" } else { name };
        return make("⚙", format!("Using {n}"), detail);
    };
    let (server, tool) = rest.split_once("__").unwrap_or(("", rest));
    let mut from = words(
        server
            .trim_start_matches("plugin_")
            .trim_start_matches("claude_ai_"),
    );
    from.dedup();
    let w = words(tool);
    let Some((first, tail)) = w.split_first() else {
        return make("⚙", "Using a tool".into(), detail);
    };
    let (icon, verb) = match first.as_str() {
        "get" => ("▦", "Getting"),
        "fetch" => ("▦", "Fetching"),
        "read" => ("▦", "Reading"),
        "list" => ("▦", "Listing"),
        "query" => ("▦", "Querying"),
        "search" | "find" => ("⌕", "Searching"),
        "create" | "add" => ("✎", "Creating"),
        "update" | "edit" | "write" => ("✎", "Updating"),
        "delete" | "remove" => ("✎", "Deleting"),
        "send" => ("✉", "Sending"),
        _ => ("⚙", "Using"),
    };
    let what = if verb == "Using" { &w[..] } else { tail };
    let mut detail = detail;
    if !from.is_empty() {
        detail = format!("· {} {detail}", from.join(" ")).trim_end().into();
    }
    let verb = format!("{verb} {}", what.join(" ")).trim_end().to_string();
    make(icon, verb, detail)
}
