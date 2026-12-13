mod bot;
mod config;
mod gemini;
mod inbox;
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
        ["inbox"] => list_inbox(http).await,
        ["parse", file] => parse(file, None).await,
        ["parse", file, "--gemini"] => parse(file, Some(&http)).await,
        _ => bail!("usage: discord-bot [inbox | parse <receipt.html> [--gemini]]"),
    }
}

/// Check the connection to the Cloudflare inbox. Leaves the emails where they are.
async fn list_inbox(http: reqwest::Client) -> Result<()> {
    let inbox = inbox::Inbox::new(http, &config::inbox()?)?;
    let ids = inbox.list().await?;
    println!("Connected. {} waiting.", ids.len());
    for id in ids {
        let email = inbox.fetch(&id).await?;
        let genuine = if email.verified {
            ""
        } else {
            " (sender not confirmed)"
        };
        println!("{}: {}{genuine}", email.from, email.subject);
    }
    Ok(())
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
        "Subtotal {}, charged {}, discounts {}, to split {}",
        dollars(receipt.subtotal),
        dollars(receipt.total),
        dollars(receipt.discounts),
        dollars(receipt.full_total())
    );
    for u in receipt.units()? {
        println!("{:>9}  {} {}", dollars(u.owed), u.name, u.detail);
    }
    Ok(())
}
