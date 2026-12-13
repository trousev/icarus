//! One HTTP call to a provider: network, status, body and the meaning of a refusal.
//!
//! The classification is the router's input: a quota that ran out and a broken key are both
//! refusals, but only one of them is worth retrying in five minutes.

use std::{sync::OnceLock, time::Duration};

use reqwest::{RequestBuilder, StatusCode};

/// Why a provider refused. The quarantine length depends on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Credits or quota ran out: a day (or until the provider's calendar reset).
    Credits,
    /// A rate limit: five minutes.
    Rate,
    /// The page itself was not served (404, robots, paywall): not the provider's fault.
    Page,
    /// A normal refusal: five minutes.
    Http,
    Network,
    Timeout,
}

#[derive(Clone, Debug)]
pub struct Failure {
    pub kind: Kind,
    pub message: String,
    pub status: Option<u16>,
    /// A piece of the provider's answer: the page shows it, it is already short.
    pub body: String,
}

impl Failure {
    pub fn new(
        kind: Kind,
        message: impl Into<String>,
        status: Option<u16>,
        body: impl Into<String>,
    ) -> Self {
        let body = body.into();
        Self {
            kind,
            message: message.into(),
            status,
            body: body.chars().take(400).collect(),
        }
    }

    pub fn http(message: impl Into<String>) -> Self {
        Self::new(Kind::Http, message, None, "")
    }

    pub fn page(message: impl Into<String>) -> Self {
        Self::new(Kind::Page, message, None, "")
    }

    pub fn timeout() -> Self {
        Self::new(
            Kind::Timeout,
            "the provider did not answer in time",
            None,
            "",
        )
    }

    pub fn network(error: impl std::fmt::Display) -> Self {
        Self::new(Kind::Network, error.to_string(), None, "")
    }

    /// The line the page and the tool error show: the message and the provider's own words.
    pub fn summary(&self) -> String {
        let body = self.body.trim();
        if body.is_empty() {
            self.message.clone()
        } else {
            format!(
                "{}: {}",
                self.message,
                body.chars().take(200).collect::<String>()
            )
        }
    }
}

/// What counts as "credits ran out". Providers send it under every status they like; a bare 429
/// without these words is only a rate limit.
pub fn looks_like_credits(text: &str) -> bool {
    let text = text.to_lowercase();
    [
        "credit",
        "quota",
        "insufficient",
        "out of searches",
        "run out",
        "exhausted",
        "billing",
        "payment required",
        "plan limit",
        "usage limit",
        "balance",
        "free tier",
        "limit exceeded",
    ]
    .iter()
    .any(|hint| text.contains(hint))
}

pub fn classify(status: u16, body: &str) -> Kind {
    // 402/432 — money by the standard and at Tavily; 433 — its pay-as-you-go limit.
    if matches!(status, 402 | 432 | 433) {
        return Kind::Credits;
    }
    if matches!(status, 401 | 403 | 429) && looks_like_credits(body) {
        return Kind::Credits;
    }
    if status == 429 {
        return Kind::Rate;
    }
    Kind::Http
}

/// The listener's error and the provider's answer: a timeout, a network failure or a status.
pub fn from_response(status: StatusCode, body: String, classify: fn(u16, &str) -> Kind) -> Failure {
    if status.is_success() {
        return Failure::new(
            Kind::Http,
            "the provider answered successfully",
            Some(status.as_u16()),
            "",
        );
    }
    let kind = classify(status.as_u16(), &body);
    Failure::new(kind, format!("HTTP {status}"), Some(status.as_u16()), body)
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .user_agent("icarus-websearch/0.1")
            .build()
            .unwrap_or_default()
    })
}

pub fn get(url: &str) -> RequestBuilder {
    client().get(url)
}

pub fn post(url: &str) -> RequestBuilder {
    client().post(url)
}

/// Send a request and return the body as text, whatever the status: an error body is what tells
/// the router whether the key is out of credits or merely rate limited.
pub async fn send(
    request: RequestBuilder,
    timeout: Duration,
    classify: fn(u16, &str) -> Kind,
) -> Result<(String, StatusCode), Failure> {
    let response = request.timeout(timeout).send().await.map_err(|error| {
        if error.is_timeout() {
            Failure::timeout()
        } else {
            Failure::network(error)
        }
    })?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(from_response(status, body, classify));
    }
    Ok((body, status))
}

pub async fn request_text(
    request: RequestBuilder,
    timeout: Duration,
    classify: fn(u16, &str) -> Kind,
) -> Result<String, Failure> {
    Ok(send(request, timeout, classify).await?.0)
}

pub async fn request_json(
    request: RequestBuilder,
    timeout: Duration,
    classify: fn(u16, &str) -> Kind,
) -> Result<serde_json::Value, Failure> {
    let body = request_text(request, timeout, classify).await?;
    serde_json::from_str(&body).map_err(|_| {
        Failure::new(
            Kind::Http,
            "the provider's answer was not JSON",
            None,
            body.chars().take(200).collect::<String>(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{Kind, classify};

    #[test]
    fn money_is_told_apart_from_a_rate_limit() {
        assert_eq!(classify(402, ""), Kind::Credits);
        assert_eq!(classify(432, ""), Kind::Credits);
        assert_eq!(classify(429, "free tier limit exceeded"), Kind::Credits);
        assert_eq!(classify(429, "slow down"), Kind::Rate);
        assert_eq!(classify(403, "insufficient credits"), Kind::Credits);
        assert_eq!(classify(403, "forbidden"), Kind::Http);
        assert_eq!(classify(500, ""), Kind::Http);
    }
}
