//! Collects forwarded receipts from the Cloudflare inbox in `worker/`.

use anyhow::{Context, Result, ensure};
use mail_parser::MessageParser;
use reqwest::{Method, RequestBuilder};
use url::Url;

use crate::config::InboxConfig;

/// Gmail sends the link that confirms a new forwarding address from here.
const GMAIL_CONFIRMATION: &str = "forwarding-noreply@google.com";

pub struct Email {
    pub subject: String,
    pub from: String,
    pub html: String,
    pub text: String,
    /// Whether Cloudflare confirmed that the From address is genuine.
    pub verified: bool,
}

impl Email {
    fn parse(raw: &[u8]) -> Result<Self> {
        let msg = MessageParser::default()
            .parse(raw)
            .context("unreadable email")?;
        let body = |b: Option<std::borrow::Cow<str>>| b.unwrap_or_default().into_owned();
        let senders: Vec<_> = msg.from().into_iter().flat_map(|a| a.iter()).collect();
        let from = match senders[..] {
            [only] => only.address().unwrap_or_default().to_lowercase(),
            // Not a normal receipt. Leaving the sender blank also leaves it unverified.
            _ => String::new(),
        };
        let verified = is_verified(&msg.headers_raw().collect::<Vec<_>>(), &from);
        Ok(Self {
            subject: msg.subject().unwrap_or("(no subject)").to_owned(),
            from,
            html: body(msg.body_html(0)),
            text: body(msg.body_text(0)),
            verified,
        })
    }

    pub fn is_gmail_confirmation(&self) -> bool {
        self.from == GMAIL_CONFIRMATION
    }
}

/// Cloudflare puts its verdict first. Any later ones could have been written by the sender.
fn is_verified(headers: &[(&str, &str)], from: &str) -> bool {
    let Some((_, domain)) = from.rsplit_once('@') else {
        return false;
    };
    let named = |name: &str| {
        headers
            .iter()
            .filter(move |(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| *v)
            .collect::<Vec<_>>()
    };
    let results = named("Authentication-Results");
    let Some(verdict) = results.first() else {
        return false;
    };
    let mut parts = verdict.split(';').map(str::trim);
    let server = parts.next().and_then(|p| p.split_whitespace().next());
    let by_cloudflare = server == Some("mx.cloudflare.net");
    let dmarc: Vec<_> = parts.filter(|p| p.starts_with("dmarc=")).collect();
    // The domain the verdict is about, which has to be the one we show the owner.
    let checked: Vec<_> = dmarc
        .iter()
        .flat_map(|d| d.split_whitespace())
        .filter_map(|word| word.strip_prefix("header.from="))
        .map(str::to_lowercase)
        .collect();
    // More than one result or From address means someone may be playing tricks.
    by_cloudflare
        && dmarc.len() == 1
        && dmarc[0].split_whitespace().next() == Some("dmarc=pass")
        && checked == [domain]
        && named("From").len() == 1
}

pub struct Inbox {
    http: reqwest::Client,
    url: String,
    token: String,
}

impl Inbox {
    pub fn new(http: reqwest::Client, cfg: &InboxConfig) -> Result<Self> {
        let url = &cfg.url;
        let parsed = Url::parse(url).context("INBOX_URL is not valid")?;
        let local = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1"));
        ensure!(
            parsed.scheme() == "https" || local,
            "INBOX_URL must start with https://"
        );
        Ok(Self {
            http,
            url: format!("{}/emails", url.trim_end_matches('/')),
            token: cfg.token.clone(),
        })
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(&self.token)
    }

    /// IDs of waiting emails, oldest first.
    pub async fn list(&self) -> Result<Vec<String>> {
        let res = self.request(Method::GET, "").send().await?;
        Ok(res.error_for_status()?.json().await?)
    }

    pub async fn fetch(&self, id: &str) -> Result<Email> {
        let res = self.request(Method::GET, &format!("/{id}")).send().await?;
        Email::parse(&res.error_for_status()?.bytes().await?)
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        let res = self.request(Method::DELETE, &format!("/{id}"));
        res.send().await?.error_for_status()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: &str = "Authentication-Results: mx.cloudflare.net;\r\n\tdkim=pass header.d=eat.grubhub.com;\r\n\t\
         dmarc=pass header.from=eat.grubhub.com policy.dmarc=reject;\r\n\tspf=pass\r\n";
    const MAIL: &str = "From: Grubhub <Orders@eat.grubhub.com>\r\nSubject: Your order\r\n\
        MIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\
        Content-Transfer-Encoding: quoted-printable\r\n\r\n<b class=3D\"x\">Subtotal</b>\r\n";

    fn parse(headers: &str) -> Email {
        Email::parse(format!("{headers}{MAIL}").as_bytes()).unwrap()
    }

    #[test]
    fn reads_an_encoded_email() {
        let email = parse(PASS);
        assert_eq!(email.from, "orders@eat.grubhub.com");
        assert_eq!(email.subject, "Your order");
        assert!(email.html.contains("<b class=\"x\">Subtotal</b>"));
        assert!(email.verified);
    }

    #[test]
    fn trusts_only_cloudflares_own_verdict() {
        let fail = PASS.replace("dmarc=pass", "dmarc=fail");
        for headers in [
            String::new(),
            fail.clone(),
            format!("{fail}{PASS}"),
            PASS.replace("mx.cloudflare.net", "mx.evil.example"),
            PASS.replace("spf=pass", "spf=pass smtp.mailfrom=\"a; dmarc=pass\""),
            PASS.replace("header.from=eat.grubhub.com", "header.from=evil.example"),
            PASS.replace("header.from=eat.grubhub.com", ""),
            format!("{PASS}From: other@example.com\r\n"),
        ] {
            assert!(!parse(&headers).verified, "trusted:\n{headers}");
        }
    }

    #[test]
    fn two_senders_are_never_verified() {
        for domain in ["evil.example", "eat.grubhub.com"] {
            let pass = PASS.replace(
                "header.from=eat.grubhub.com",
                &format!("header.from={domain}"),
            );
            let raw = format!("{pass}{MAIL}")
                .replace("From: Grubhub <", "From: x@evil.example, Grubhub <");
            let email = Email::parse(raw.as_bytes()).unwrap();
            assert!(!email.verified);
            assert_eq!(email.from, "");
        }
    }

    #[test]
    fn token_is_never_sent_unencrypted() {
        let new = |url: &str| {
            let (url, token) = (url.to_owned(), "t".to_owned());
            Inbox::new(reqwest::Client::new(), &InboxConfig { url, token })
        };
        assert!(new("http://inbox.example.com").is_err());
        assert!(new("https://inbox.example.com/").is_ok());
        assert!(new("http://localhost:8787").is_ok());
    }
}
