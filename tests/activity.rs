//! docs/EDGE_CASES.md, group B: raw tool calls become plain words.
use agentdash::activity::tool;

fn t(name: &str, label: &str) -> String {
    tool(name, (!label.is_empty()).then_some(label)).text()
}

#[test]
fn tools_read_as_plain_words() {
    for (name, label, want) in [
        ("WebSearch", "ratatui", "Searching the web: ratatui"),
        ("WebFetch", "docs.rs", "Reading a web page: docs.rs"),
        ("Glob", "**/*.rs", "Finding files: **/*.rs"),
        ("Grep", "fn main", "Searching code: fn main"),
        ("Read", "/w/a.rs", "Reading /w/a.rs"),
        ("Edit", "/w/a.rs", "Editing /w/a.rs"),
        ("Write", "/w/a.rs", "Writing /w/a.rs"),
        ("Bash", "cargo test -q", "Running tests: cargo test -q"),
        (
            "Bash",
            "npm install x",
            "Installing packages: npm install x",
        ),
        ("Bash", "cargo build", "Building cargo build"),
        ("Bash", "git push origin x", "Using git: git push origin x"),
        (
            "Bash",
            "curl -s example.com",
            "Fetching data: curl -s example.com",
        ),
        ("Bash", "ls -la", "Running ls -la"),
        ("Agent", "Map the flow", "Starting an agent: Map the flow"),
        ("Skill", "deploy", "Using a skill: deploy"),
        ("AskUserQuestion", "", "Asking you a question"),
        ("ExitPlanMode", "", "Showing you a plan"),
        ("TodoWrite", "", "Updating its to-do list"),
        ("ToolSearch", "", "Looking up tools"),
        ("SubagentHandback", "", "Handing back results"),
    ] {
        assert_eq!(t(name, label), want, "{name} {label}");
    }
    // a command that only mentions a word is not that kind of command
    assert_eq!(t("Bash", "cat latest.txt"), "Running cat latest.txt");
    assert_eq!(t("Bash", "rm -r build"), "Running rm -r build");
    assert_eq!(t("Bash", "ls test"), "Running ls test");
    assert_eq!(
        t("Bash", "cd /w && cargo test"),
        "Running tests: cd /w && cargo test"
    );
}

#[test]
fn mcp_names_are_humanised() {
    assert_eq!(
        t("mcp__plugin_atlassian_atlassian__getJiraIssue", ""),
        "Getting jira issue · atlassian"
    );
    assert_eq!(
        t("mcp__claude_ai_Claude_Data__list_certified_queries", ""),
        "Listing certified queries · claude data"
    );
    assert_eq!(
        t("mcp__users__get_user_data", ""),
        "Getting user data · users"
    );
    assert_eq!(t("mcp__db__execute", ""), "Using execute · db");
}

#[test]
fn unknown_tools() {
    assert_eq!(t("BrandNewTool", "x"), "Using BrandNewTool: x");
    assert_eq!(t("", ""), "Using a tool");
    assert_eq!(t("mcp__", ""), "Using a tool");
    assert_eq!(t("mcp__only", ""), "Using only");
}
