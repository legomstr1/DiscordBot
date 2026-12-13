//! Venmo has no public API for this. These calls copy what the unofficial Python library
//! `venmo-api` does, so Venmo could change or block them at any time.

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::{order::Cents, store::VenmoUser};

const API: &str = "https://api.venmo.com/v1";
/// The same value the Python library sends.
const USER_AGENT: &str = "Venmo/7.44.0 (iPhone; iOS 13.0; Scale/2.0)";

pub struct Venmo {
    http: reqwest::Client,
    api: String,
    token: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RequestError {
    /// Venmo definitely did not create the request, so trying again is safe.
    Rejected(String),
    /// It may have gone through. Trying again could charge someone twice.
    Unknown(String),
}

impl Venmo {
    pub fn new(http: reqwest::Client, token: &str) -> Self {
        let token = token.trim_start_matches("Bearer").trim().to_owned();
        Self {
            http,
            api: API.into(),
            token,
        }
    }

    /// Look up a username. `None` if nobody has exactly that name.
    pub async fn find(&self, username: &str) -> Result<Option<VenmoUser>> {
        let res = self
            .http
            .get(format!("{}/users", self.api))
            .query(&[("query", username), ("type", "username"), ("limit", "50")])
            .header("User-Agent", USER_AGENT)
            .bearer_auth(&self.token)
            .send()
            .await
            // The URL holds the person's username, which shouldn't reach the logs.
            .map_err(|e| e.without_url())?;
        ensure!(
            res.status().is_success(),
            "Venmo lookup failed ({})",
            res.status()
        );
        let found = res.json().await.map_err(|e| e.without_url())?;
        Ok(pick_user(&found, username))
    }

    pub async fn request(
        &self,
        venmo_id: &str,
        amount: Cents,
        note: &str,
    ) -> Result<(), RequestError> {
        // A negative amount is a request; a positive one would send money.
        let amount = -(amount.abs() as f64) / 100.0;
        let body = json!({
            "user_id": venmo_id,
            "audience": "private",
            "amount": amount,
            "note": note,
        });
        let res = self
            .http
            .post(format!("{}/payments", self.api))
            .header("User-Agent", USER_AGENT)
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                let never_sent = e.is_connect() || e.is_builder();
                let why = e.without_url().to_string();
                if never_sent {
                    RequestError::Rejected(why)
                } else {
                    RequestError::Unknown(why)
                }
            })?;
        let status = res.status();
        if status.is_client_error() && status.as_u16() != 408 {
            let body: Value = res.json().await.unwrap_or_default();
            let why = body["error"]["message"]
                .as_str()
                .unwrap_or("no reason given");
            return Err(RequestError::Rejected(format!("{status}: {why}")));
        }
        if !status.is_success() {
            return Err(RequestError::Unknown(status.to_string()));
        }
        let body: Value = res
            .json()
            .await
            .map_err(|e| RequestError::Unknown(e.without_url().to_string()))?;
        // Venmo reports some failures inside a 200 response.
        let data = &body["data"];
        if data["error_code"].is_null() {
            Ok(())
        } else {
            let why = data["error_msg"].as_str().unwrap_or("no reason given");
            Err(RequestError::Rejected(why.to_owned()))
        }
    }
}

/// Tidy what someone typed, or `None` if it can't be a Venmo username.
pub fn clean_username(raw: &str) -> Option<String> {
    let name = raw.trim().trim_start_matches('@');
    let ok = (1..=40).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    ok.then(|| name.to_owned())
}

fn pick_user(body: &Value, username: &str) -> Option<VenmoUser> {
    body["data"].as_array()?.iter().find_map(|u| {
        let name = u["username"].as_str()?;
        let id = match &u["id"] {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return None,
        };
        name.eq_ignore_ascii_case(username).then(|| VenmoUser {
            username: name.to_owned(),
            venmo_id: Some(id),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    /// Answer one request with a canned reply, and return what the client sent.
    async fn exchange(status: &str, body: &str) -> (Result<(), RequestError>, String) {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", server.local_addr().unwrap());
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let served = tokio::spawn(async move {
            let (mut s, _) = server.accept().await.unwrap();
            let mut seen = String::new();
            let mut buf = [0; 4096];
            while !seen.ends_with('}') {
                let n = s.read(&mut buf).await.unwrap();
                assert!(n > 0, "client hung up early");
                seen += &String::from_utf8_lossy(&buf[..n]);
            }
            s.write_all(reply.as_bytes()).await.unwrap();
            seen
        });
        let venmo = Venmo {
            http: reqwest::Client::new(),
            api,
            token: "t".into(),
        };
        let result = venmo.request("42", 1234, "Dinner").await;
        (result, served.await.unwrap())
    }

    #[tokio::test]
    async fn asks_for_money_rather_than_sending_it() {
        let (result, sent) = exchange("200 OK", r#"{"data":{}}"#).await;
        assert_eq!(result, Ok(()));
        assert!(sent.contains(r#""amount":-12.34"#), "{sent}");
        assert!(sent.contains(r#""audience":"private""#), "{sent}");
    }

    #[tokio::test]
    async fn separates_safe_failures_from_uncertain_ones() {
        for (status, body) in [
            ("400 Bad Request", r#"{"error":{"message":"no"}}"#),
            ("200 OK", r#"{"data":{"error_code":1,"error_msg":"no"}}"#),
        ] {
            let (result, _) = exchange(status, body).await;
            assert!(
                matches!(result, Err(RequestError::Rejected(_))),
                "{result:?}"
            );
        }
        for (status, body) in [("502 Bad Gateway", "{}"), ("200 OK", "oops")] {
            let (result, _) = exchange(status, body).await;
            assert!(
                matches!(result, Err(RequestError::Unknown(_))),
                "{result:?}"
            );
        }
    }

    #[test]
    fn usernames() {
        assert_eq!(clean_username(" @Ann-Lee-3 ").as_deref(), Some("Ann-Lee-3"));
        assert_eq!(clean_username("ann lee"), None);
        let body = json!({"data": [
            {"username": "annie", "id": "1"},
            {"username": "Ann", "id": "2"},
        ]});
        let found = pick_user(&body, "ann").unwrap();
        assert_eq!(found.venmo_id.as_deref(), Some("2"));
        assert!(pick_user(&body, "an").is_none());
    }
}
