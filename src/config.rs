use std::{path::PathBuf, str::FromStr};

use anyhow::{Context, Result, anyhow, ensure};

pub struct Config {
    pub discord_token: String,
    pub guild_id: u64,
    pub channel_id: u64,
    pub owner_id: u64,
    pub venmo_token: Option<String>,
    pub dry_run: bool,
    pub gemini: Option<GeminiConfig>,
    pub claim_delay_secs: i64,
    pub data_dir: PathBuf,
    pub receipt_senders: Vec<String>,
}

pub struct GeminiConfig {
    pub api_key: String,
    pub model: String,
}

/// An environment variable, treating blank as unset.
fn var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

fn required<T: FromStr>(name: &str) -> Result<T> {
    let v = var(name).with_context(|| format!("{name} is not set"))?;
    v.parse().map_err(|_| anyhow!("{name} is not valid"))
}

pub fn data_dir() -> PathBuf {
    var("DATA_DIR").unwrap_or_else(|| "data".into()).into()
}

pub fn gemini() -> Option<GeminiConfig> {
    var("GEMINI_API_KEY").map(|api_key| GeminiConfig {
        api_key,
        model: var("GEMINI_MODEL").unwrap_or_else(|| "gemini-4-hydrogen".into()),
    })
}

impl Config {
    pub fn from_env() -> Result<Self> {
        // Anything but an explicit "false" keeps real requests off.
        let dry_run = var("VENMO_DRY_RUN").is_none_or(|v| !v.eq_ignore_ascii_case("false"));
        let venmo_token = var("VENMO_ACCESS_TOKEN");
        ensure!(
            dry_run || venmo_token.is_some(),
            "VENMO_ACCESS_TOKEN is required when VENMO_DRY_RUN=false"
        );
        let claim_delay_secs = match var("CLAIM_DELAY_SECS") {
            Some(_) => required("CLAIM_DELAY_SECS")?,
            None => 45,
        };
        ensure!(
            (0..=3600).contains(&claim_delay_secs),
            "CLAIM_DELAY_SECS must be between 0 and 3600"
        );
        Ok(Self {
            discord_token: required("DISCORD_TOKEN")?,
            guild_id: required("GUILD_ID")?,
            channel_id: required("CHANNEL_ID")?,
            owner_id: required("OWNER_ID")?,
            venmo_token,
            dry_run,
            gemini: gemini(),
            claim_delay_secs,
            data_dir: data_dir(),
            receipt_senders: var("RECEIPT_SENDERS")
                .unwrap_or_else(|| "orders@eat.grubhub.com,orders@doordash.com".into())
                .split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect(),
        })
    }
}
