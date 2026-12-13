//! Read-only Gmail access, plus the one-time browser sign-in.

use std::{
    collections::HashMap,
    fs,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{
    Engine, alphabet,
    engine::{DecodePaddingMode, general_purpose as b64},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Mutex,
};
use url::Url;

const SCOPE: &str = "https://www.googleapis.com/auth/gmail.readonly";
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const API: &str = "https://gmail.googleapis.com/gmail/v1/users/me/messages";

#[derive(Deserialize)]
struct CredentialsFile {
    installed: ClientCredentials,
}

#[derive(Deserialize)]
struct ClientCredentials {
    client_id: String,
    client_secret: String,
}

#[derive(Serialize, Deserialize)]
struct SavedToken {
    refresh_token: String,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
}

pub struct Email {
    pub subject: String,
    pub from: String,
    pub html: String,
}

fn credentials(dir: &Path) -> Result<ClientCredentials> {
    let path = dir.join("credentials.json");
    let raw = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let file: CredentialsFile = serde_json::from_str(&raw)
        .context("credentials.json must be for a \"Desktop app\" client")?;
    Ok(file.installed)
}

async fn token_request(http: &reqwest::Client, form: &[(&str, &str)]) -> Result<TokenResponse> {
    let res = http.post(TOKEN_URL).form(form).send().await?;
    let status = res.status();
    if !status.is_success() {
        let body: Value = res.json().await.unwrap_or_default();
        let reason = body["error"].as_str().unwrap_or("unknown error");
        bail!("Google sign-in failed ({status}): {reason}");
    }
    Ok(res.json().await?)
}

/// Sign in through the browser and save a refresh token. Run once, on a machine with a browser.
pub async fn sign_in(http: &reqwest::Client, dir: &Path) -> Result<()> {
    let creds = credentials(dir)?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let mut random = [0u8; 24];
    getrandom::fill(&mut random).map_err(|e| anyhow!("no randomness: {e}"))?;
    let state = b64::URL_SAFE_NO_PAD.encode(random);
    let url = Url::parse_with_params(
        AUTH_URL,
        &[
            ("client_id", creds.client_id.as_str()),
            ("redirect_uri", &redirect),
            ("response_type", "code"),
            ("scope", SCOPE),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("state", &state),
        ],
    )?;
    println!("Open this link in a browser on this computer:\n\n{url}\n");

    let code = wait_for_code(&listener, &redirect, &state).await?;
    let token = token_request(
        http,
        &[
            ("client_id", &creds.client_id),
            ("client_secret", &creds.client_secret),
            ("code", &code),
            ("grant_type", "authorization_code"),
            ("redirect_uri", &redirect),
        ],
    )
    .await?;
    let saved = SavedToken {
        refresh_token: token
            .refresh_token
            .context("Google sent no refresh token")?,
    };
    let path = dir.join("gmail_token.json");
    fs::write(&path, serde_json::to_string(&saved)?)?;
    println!("Saved {}", path.display());
    Ok(())
}

/// Serve the local page Google redirects to, and return the code it passes along.
async fn wait_for_code(listener: &TcpListener, redirect: &str, state: &str) -> Result<String> {
    loop {
        let (mut socket, _) = listener.accept().await?;
        let mut buf = vec![0; 8192];
        let read = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut buf)).await;
        let n = read.ok().and_then(|r| r.ok()).unwrap_or(0);
        let request = String::from_utf8_lossy(&buf[..n]);
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        let query: HashMap<String, String> = Url::parse(redirect)?
            .join(path)
            .map(|u| u.query_pairs().into_owned().collect())
            .unwrap_or_default();
        // Browsers also ask for things like /favicon.ico; only the real redirect has our state.
        let ours = query.get("state").is_some_and(|s| s == state);
        let (status, message) = if ours {
            ("200 OK", "Done. You can close this tab.")
        } else {
            ("404 Not Found", "Not found.")
        };
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{message}",
            message.len()
        );
        let _ = socket.write_all(reply.as_bytes()).await;
        if ours {
            if let Some(e) = query.get("error") {
                bail!("Google sign-in was not approved: {e}");
            }
            return query.get("code").cloned().context("Google sent no code");
        }
    }
}

pub struct Gmail {
    http: reqwest::Client,
    creds: ClientCredentials,
    refresh_token: String,
    query: String,
    access: Mutex<Option<(String, Instant)>>,
}

impl Gmail {
    pub fn new(http: reqwest::Client, dir: &Path, senders: &[String]) -> Result<Self> {
        ensure!(!senders.is_empty(), "RECEIPT_SENDERS is empty");
        let raw = fs::read_to_string(dir.join("gmail_token.json"))
            .context("no Gmail sign-in yet; run `discord-bot gmail-auth`")?;
        let saved: SavedToken = serde_json::from_str(&raw)?;
        let from = senders
            .iter()
            .map(|s| format!("from:{s}"))
            .collect::<Vec<_>>()
            .join(" OR ");
        Ok(Self {
            http,
            creds: credentials(dir)?,
            refresh_token: saved.refresh_token,
            query: format!("newer_than:1d ({from})"),
            access: Mutex::new(None),
        })
    }

    async fn access_token(&self) -> Result<String> {
        let mut cached = self.access.lock().await;
        if let Some((token, expires)) = &*cached
            && Instant::now() < *expires
        {
            return Ok(token.clone());
        }
        let t = token_request(
            &self.http,
            &[
                ("client_id", &self.creds.client_id),
                ("client_secret", &self.creds.client_secret),
                ("refresh_token", &self.refresh_token),
                ("grant_type", "refresh_token"),
            ],
        )
        .await?;
        let expires = Instant::now() + Duration::from_secs(t.expires_in.saturating_sub(60));
        *cached = Some((t.access_token.clone(), expires));
        Ok(t.access_token)
    }

    async fn get(&self, url: &str, query: &[(&str, &str)]) -> Result<Value> {
        let token = self.access_token().await?;
        let request = self.http.get(url).query(query).bearer_auth(token);
        Ok(request.send().await?.error_for_status()?.json().await?)
    }

    /// IDs of the last day's emails from delivery services, oldest first.
    pub async fn recent(&self) -> Result<Vec<String>> {
        let list = self.get(API, &[("q", &self.query)]).await?;
        let mut ids: Vec<String> = list["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["id"].as_str().map(str::to_owned))
            .collect();
        ids.reverse();
        Ok(ids)
    }

    pub async fn fetch(&self, id: &str) -> Result<Email> {
        let msg = self
            .get(&format!("{API}/{id}"), &[("format", "full")])
            .await?;
        let payload = &msg["payload"];
        let header = |name: &str| {
            payload["headers"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|h| {
                    h["name"]
                        .as_str()
                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
                })
                .and_then(|h| h["value"].as_str())
                .unwrap_or_default()
                .to_owned()
        };
        Ok(Email {
            subject: header("Subject"),
            from: header("From"),
            html: html_body(payload).unwrap_or_default(),
        })
    }
}

/// The HTML part, which is usually nested inside multipart sections.
fn html_body(part: &Value) -> Option<String> {
    if part["mimeType"] == "text/html" {
        let engine = b64::GeneralPurpose::new(
            &alphabet::URL_SAFE,
            b64::GeneralPurposeConfig::new()
                .with_decode_padding_mode(DecodePaddingMode::Indifferent),
        );
        let bytes = engine.decode(part["body"]["data"].as_str()?).ok()?;
        return Some(String::from_utf8_lossy(&bytes).into_owned());
    }
    part["parts"].as_array()?.iter().find_map(html_body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_nested_html_with_or_without_padding() {
        for data in ["PGI-aDwvYj4=", "PGI-aDwvYj4"] {
            let payload = json!({"mimeType": "multipart/mixed", "parts": [
                {"mimeType": "text/plain", "body": {"data": "aGk"}},
                {"mimeType": "multipart/alternative", "parts": [
                    {"mimeType": "text/html", "body": {"data": data}}]}]});
            assert_eq!(html_body(&payload).as_deref(), Some("<b>h</b>"));
        }
    }

    #[tokio::test]
    async fn sign_in_ignores_requests_without_our_state() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let redirect = base.clone();
        let wait = tokio::spawn(async move { wait_for_code(&listener, &redirect, "s1").await });
        let forged = reqwest::get(format!("{base}/?state=bad&code=evil"))
            .await
            .unwrap();
        assert_eq!(forged.status(), 404);
        reqwest::get(format!("{base}/?state=s1&code=good"))
            .await
            .unwrap();
        assert_eq!(wait.await.unwrap().unwrap(), "good");
    }
}
