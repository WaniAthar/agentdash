#![forbid(unsafe_code)]
use agentdash::{config, db, extras, hook, inbox, install, simulate, tui};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    version,
    about = "Live TUI dashboard for Claude Code sessions and subagents"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Hook entry point (registered in settings.json for every event)
    Hook,
    /// Second Stop hook: waits for a dashboard message and wakes the idle session with it
    Wait,
    /// The dashboard (default)
    Tui {
        /// DB path (default: $AGENTDASH_DB or ~/.claude/agentdash/events.db)
        #[arg(long)]
        db: Option<PathBuf>,
    },
    /// One line for Claude Code's statusLine
    Statusline,
    /// Add agentdash hooks to settings.json (backup first, idempotent)
    Install {
        /// Write ./.claude/settings.json instead of ~/.claude/settings.json
        #[arg(long)]
        project: bool,
        /// Print the diff, change nothing
        #[arg(long)]
        dry_run: bool,
        /// Remove agentdash entries only
        #[arg(long)]
        uninstall: bool,
        /// Also set statusLine (only if none is configured)
        #[arg(long)]
        statusline: bool,
    },
    /// Replay fake sessions (2 busy masters, parallel + background subagents, a permission
    /// wait, a compaction, a failed tool, a killed and an ended session)
    Simulate {
        /// Write everything at once and exit
        #[arg(long)]
        instant: bool,
        /// Replay without opening the dashboard
        #[arg(long)]
        no_tui: bool,
        /// Playback speed multiplier
        #[arg(long, default_value_t = 1.0)]
        speed: f64,
        /// Directory for sim.db and fake transcripts (default ~/.claude/agentdash/sim)
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Dump one session (id or prefix) as JSON
    Export { session_id: String },
    /// Check settings, DB, permissions, hook latency, Claude Code version
    Doctor,
}

fn main() {
    // Fast path: no clap, no TUI code touched.
    if std::env::args().nth(1).as_deref() == Some("hook") {
        std::process::exit(hook::main_entry());
    }
    let code = match run(Cli::parse()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("agentdash: {e:#}");
            1
        }
    };
    std::process::exit(code);
}

fn run(cli: Cli) -> anyhow::Result<i32> {
    match cli.cmd.unwrap_or(Cmd::Tui { db: None }) {
        Cmd::Hook => Ok(hook::main_entry()),
        Cmd::Wait => Ok(inbox::wait_main()),
        Cmd::Tui { db: path } => {
            let sessions = db::home().join(".claude").join("sessions");
            tui::run(
                path.unwrap_or_else(db::path),
                config::load(),
                Some(sessions),
            )?;
            Ok(0)
        }
        Cmd::Statusline => Ok(extras::statusline()),
        Cmd::Install {
            project,
            dry_run,
            uninstall,
            statusline,
        } => {
            install::run(project, dry_run, uninstall, statusline)?;
            Ok(0)
        }
        Cmd::Simulate {
            instant,
            no_tui,
            speed,
            dir,
        } => {
            let (dbp, dir) = simulate::prepare(dir)?;
            if instant {
                simulate::populate(&dbp, &dir, hook::now_ms())?;
                println!(
                    "simulated sessions written to {}\nview: agentdash tui --db {}",
                    dbp.display(),
                    dbp.display()
                );
            } else if no_tui {
                simulate::live(&dbp, &dir, speed)?;
            } else {
                let (d2, dir2) = (dbp.clone(), dir.clone());
                std::thread::spawn(move || simulate::live(&d2, &dir2, speed));
                std::thread::sleep(std::time::Duration::from_millis(300));
                tui::run(dbp, config::load(), None)?;
            }
            Ok(0)
        }
        Cmd::Export { session_id } => {
            extras::export(&session_id)?;
            Ok(0)
        }
        Cmd::Doctor => extras::doctor(),
    }
}
