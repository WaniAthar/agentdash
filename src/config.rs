//! `~/.config/agentdash/config.toml`. Every guard is off by default.
use crate::db;
use crate::transcript::Totals;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    pub retention_days: u32,
    pub stale_minutes: u64,
    pub context_window: u64,
    pub show_internal: bool,
    /// Ring the terminal bell when an agent starts waiting for you.
    pub bell: bool,
    pub guards: Guards,
    /// USD per million tokens, keyed by a substring of the model id (longest match wins).
    pub prices: BTreeMap<String, Price>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            retention_days: 7,
            stale_minutes: 15,
            context_window: 200_000,
            show_internal: false,
            bell: true,
            guards: Guards::default(),
            prices: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Guards {
    pub budget_tokens: Option<u64>,
    pub max_parallel: Option<usize>,
    pub dashboard_control: bool,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

pub fn path() -> PathBuf {
    std::env::var_os("AGENTDASH_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            db::home()
                .join(".config")
                .join("agentdash")
                .join("config.toml")
        })
}

pub fn load_checked() -> Result<Config> {
    match fs::read_to_string(path()) {
        Ok(s) => Ok(toml::from_str(&s)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e.into()),
    }
}

/// Never fails: a broken config means defaults (all guards off). `doctor` reports the error.
pub fn load() -> Config {
    load_checked().unwrap_or_default()
}

pub const TEMPLATE: &str = r#"# agentdash configuration. Every guard is OFF by default.

retention_days = 7        # SessionStart prunes events older than this (0 = keep forever)
stale_minutes = 15        # no events for this long and no SessionEnd => "stale"
context_window = 200000   # tokens; denominator of the Context % column
bell = true               # ring the terminal bell when an agent starts waiting for you
show_internal = false     # show Claude Code's internal agents (prompt suggestion, compaction)

[guards]
# budget_tokens = 20000000  # block new subagents once a session's transcript total reaches this
# max_parallel = 4          # block new subagents while this many are already running
dashboard_control = false   # allow the TUI 'b' key to pause new subagents per session

# Estimated cost. USD per million tokens, keyed by a substring of the model id (longest
# match wins). No prices ship with agentdash: fill these in from your current price list.
# [prices.opus]
# input = 0.0
# output = 0.0
# cache_read = 0.0
# cache_write = 0.0
"#;

/// Write the template if no config exists. Returns true if written.
pub fn write_default() -> Result<bool> {
    let p = path();
    if p.exists() {
        return Ok(false);
    }
    if let Some(d) = p.parent() {
        db::ensure_private_dir(d)?;
    }
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&p)?;
    f.write_all(TEMPLATE.as_bytes())?;
    Ok(true)
}

impl Config {
    pub fn price(&self, model: &str) -> Option<&Price> {
        self.prices
            .iter()
            .filter(|(k, _)| model.contains(k.as_str()))
            .max_by_key(|(k, _)| k.len())
            .map(|(_, p)| p)
    }

    pub fn cost_of(&self, model: &str, t: [u64; 4]) -> Option<f64> {
        let p = self.price(model)?;
        let m = 1_000_000.0;
        Some(
            (t[0] as f64 * p.input
                + t[1] as f64 * p.output
                + t[2] as f64 * p.cache_read
                + t[3] as f64 * p.cache_write)
                / m,
        )
    }

    pub fn cost(&self, t: &Totals) -> Option<f64> {
        self.cost_of(&t.model, [t.input, t.output, t.cache_read, t.cache_write])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses_to_defaults() {
        let c: Config = toml::from_str(TEMPLATE).unwrap();
        assert_eq!(c.retention_days, 7);
        assert!(c.guards.budget_tokens.is_none() && !c.guards.dashboard_control);
        assert!(c.prices.is_empty());
    }

    #[test]
    fn longest_price_key_wins() {
        let c: Config = toml::from_str(
            "[prices.opus]\ninput=1.0\n[prices.\"opus-5-5\"]\ninput=2.0\noutput=10.0\n",
        )
        .unwrap();
        assert_eq!(c.price("claude-opus-5-5").unwrap().input, 2.0);
        assert_eq!(c.price("claude-opus-4").unwrap().input, 1.0);
        assert!(c.price("claude-haiku").is_none());
        assert_eq!(
            c.cost_of("claude-opus-5-5", [1_000_000, 100_000, 0, 0]),
            Some(3.0)
        );
    }
}
