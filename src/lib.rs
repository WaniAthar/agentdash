#![forbid(unsafe_code)]
//! agentdash: live dashboard for Claude Code sessions and subagents, fed by hooks.
pub mod config;
pub mod db;
pub mod extras;
pub mod hook;
pub mod install;
pub mod redact;
pub mod simulate;
pub mod state;
pub mod transcript;
pub mod tui;
