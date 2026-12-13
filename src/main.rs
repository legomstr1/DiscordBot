mod bot;
mod config;
mod gemini;
mod gmail;
mod order;
mod receipt;
mod store;
mod venmo;

use std::{fs, time::Duration};

use anyhow::{Context, Result, bail};
use order::dollars;

#[tokio::main]
async fn main() -> Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,discord_bot=info".into()),
        )
        .init();
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => bot::run(config::Config::from_env()?, http).await,
        ["gmail-auth"] => gmail::sign_in(&http, &config::data_dir()).await,
        ["parse", file] => parse(file, None).await,
        ["parse", file, "--gemini"] => parse(file, Some(&http)).await,
        _ => bail!("usage: discord-bot [gmail-auth | parse <receipt.html> [--gemini]]"),
    }
}

/// Try a saved receipt without Discord or Venmo.
async fn parse(file: &str, http: Option<&reqwest::Client>) -> Result<()> {
    let html = fs::read_to_string(file).with_context(|| format!("reading {file}"))?;
    let receipt = match http {
        None => receipt::parse_grubhub(&html)?,
        Some(http) => {
            let cfg = config::gemini().context("GEMINI_API_KEY is not set")?;
            let text = receipt::redacted_text(&html);
            println!("Sending this to Gemini:\n{text}\n");
            gemini::extract(http, &cfg, &text).await?
        }
    };
    println!(
        "Subtotal {}, total {}",
        dollars(receipt.subtotal),
        dollars(receipt.total)
    );
    for u in receipt.units()? {
        println!("{:>9}  {} {}", dollars(u.owed), u.name, u.detail);
    }
    Ok(())
}
