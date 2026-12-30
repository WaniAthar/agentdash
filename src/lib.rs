#![forbid(unsafe_code)]
//! agentdash: live dashboard for Claude Code sessions and subagents, fed by hooks.
pub mod activity;
pub mod calls;
pub mod chat;
pub mod claude;
pub mod config;
pub mod db;
pub mod extras;
pub mod hook;
pub mod inbox;
pub mod install;
pub mod live;
pub mod redact;
pub mod rex;
pub mod simulate;
pub mod state;
pub mod transcript;
pub mod tui;
