//! `MDBList`'s scrobble calls, as its API schema states them (api.mdblist.com/docs). Each
//! person uses their own API key; there is no app to register.

use serde_json::{Value, json};

use crate::watchlists::http;
use crate::watchlists::item::SourceError;

pub struct Mdblist<'a> {
    pub base: &'a str,
}

impl Mdblist<'_> {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base.trim_end_matches('/'))
    }

    /// Whether `MDBList` takes the key.
    pub async fn check_key(&self, key: &str) -> Result<(), SourceError> {
        let request = http::client(&http::host_of(self.base))?
            .get(self.url("/user"))
            .query(&[("apikey", key)]);
        let reply = http::send(request).await?;
        match reply.status.as_u16() {
            200 => Ok(()),
            401 | 403 => Err(SourceError::Failed(
                "MDBList does not take that API key".to_owned(),
            )),
            _ => Err(http::refusal(&reply, "MDBList")),
        }
    }

    /// Reports a playback: `action` is `start` or `stop`. The version 2 routes, where only a
    /// stop can mark a title as watched.
    pub async fn scrobble(
        &self,
        key: &str,
        action: &str,
        media: &Value,
        progress: f64,
    ) -> Result<(u16, Option<u64>), SourceError> {
        let request = http::client(&http::host_of(self.base))?
            .post(self.url(&format!("/v2/scrobble/{action}")))
            .query(&[("apikey", key)])
            .json(&body(media, progress));
        let reply = http::send(request).await?;
        Ok((reply.status.as_u16(), reply.retry_after))
    }
}

/// `MDBList` names an episode inside the show, not next to it.
fn body(media: &Value, progress: f64) -> Value {
    let mut body = match (media.get("show"), media.get("episode")) {
        (Some(show), Some(episode)) => {
            let mut show = show.clone();
            show["season"] = episode["season"].clone();
            show["episode"] = episode["number"].clone();
            json!({ "show": show })
        }
        _ => media.clone(),
    };
    body["progress"] = json!(progress);
    body["app_name"] = json!("neodysk");
    body
}
