//! Simkl's AUTH V2 device flow, token refresh and scrobble calls, as its API documentation
//! states them (api.simkl.org). A device client has no secret.

use reqwest::{Client, header};
use serde::Deserialize;
use serde_json::Value;

use crate::watchlists::http::{self, Reply};
use crate::watchlists::item::SourceError;
use crate::watchlists::trakt::{DeviceCode, Poll, Tokens};

/// Simkl asks every request to name the app.
const APP_NAME: &str = "neodysk";
const USER_AGENT: &str = concat!("neodysk/", env!("CARGO_PKG_VERSION"));

pub struct Simkl<'a> {
    pub base: &'a str,
    pub client_id: &'a str,
}

#[derive(Deserialize)]
struct DeviceAnswer {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_in: u64,
    interval: u64,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
}

impl Simkl<'_> {
    fn http(&self) -> Result<Client, SourceError> {
        http::client(&http::host_of(self.base))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base.trim_end_matches('/'))
    }

    async fn form(&self, path: &str, form: &[(&str, &str)]) -> Result<Reply, SourceError> {
        let body = form
            .iter()
            .map(|(k, v)| format!("{k}={}", encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let request = self
            .http()?
            .post(self.url(path))
            .header(header::USER_AGENT, USER_AGENT)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body);
        http::send(request).await
    }

    /// Starts the device flow with the right to write, which scrobbling needs.
    pub async fn device_code(&self) -> Result<DeviceCode, SourceError> {
        let reply = self
            .form(
                "/oauth2/device",
                &[
                    ("client_id", self.client_id),
                    ("scope", "media:read media:write"),
                ],
            )
            .await?;
        if !reply.status.is_success() {
            return Err(http::refusal(&reply, "Simkl device code"));
        }
        let answer: DeviceAnswer = parse(&reply)?;
        Ok(DeviceCode {
            device_code: answer.device_code,
            user_code: answer.user_code,
            verification_url: answer
                .verification_uri_complete
                .unwrap_or(answer.verification_uri),
            expires_in: answer.expires_in,
            interval: answer.interval,
        })
    }

    /// Asks whether the code was approved. Simkl has no answer for a refusal; such a login
    /// runs out.
    pub async fn poll(&self, device_code: &str, now_ms: i64) -> Result<Poll, SourceError> {
        let reply = self
            .form(
                "/oauth2/token",
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", self.client_id),
                    ("device_code", device_code),
                ],
            )
            .await?;
        if reply.status.is_success() {
            return Ok(Poll::Done(tokens(&reply, now_ms)?));
        }
        let error = serde_json::from_slice::<Value>(&reply.body)
            .ok()
            .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned));
        Ok(match error.as_deref() {
            Some("authorization_pending") => Poll::Pending,
            Some("slow_down") => Poll::SlowDown,
            Some("expired_token") => Poll::Expired,
            _ => return Err(http::refusal(&reply, "Simkl device token")),
        })
    }

    pub async fn refresh(&self, refresh_token: &str, now_ms: i64) -> Result<Tokens, SourceError> {
        let reply = self
            .form(
                "/oauth2/token",
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", self.client_id),
                    ("refresh_token", refresh_token),
                ],
            )
            .await?;
        match reply.status.as_u16() {
            200 => tokens(&reply, now_ms),
            400 | 401 | 403 => Err(SourceError::NeedsReconnect),
            _ => Err(http::refusal(&reply, "Simkl token refresh")),
        }
    }

    /// Reports a playback: `action` is `start` or `stop`.
    pub async fn scrobble(
        &self,
        access_token: &str,
        action: &str,
        body: &Value,
    ) -> Result<(u16, Option<u64>), SourceError> {
        let request = self
            .http()?
            .post(self.url(&format!("/scrobble/{action}")))
            .query(&[
                ("client_id", self.client_id),
                ("app-name", APP_NAME),
                ("app-version", env!("CARGO_PKG_VERSION")),
            ])
            .header(header::USER_AGENT, USER_AGENT)
            .bearer_auth(access_token)
            .json(body);
        let reply = http::send(request).await?;
        Ok((reply.status.as_u16(), reply.retry_after))
    }
}

fn parse<T: serde::de::DeserializeOwned>(reply: &Reply) -> Result<T, SourceError> {
    serde_json::from_slice(&reply.body)
        .map_err(|_| SourceError::Failed("Simkl answered with something unexpected".to_owned()))
}

fn tokens(reply: &Reply, now_ms: i64) -> Result<Tokens, SourceError> {
    let answer: TokenAnswer = parse(reply)?;
    Ok(Tokens {
        access_token: answer.access_token,
        refresh_token: answer.refresh_token,
        expires_at: now_ms.saturating_add(answer.expires_in.saturating_mul(1000)),
    })
}

/// A value of a form body.
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}
