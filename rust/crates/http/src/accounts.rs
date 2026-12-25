//! NZB links that need a `POST` with the account's credentials (Easynews, #1262).
//!
//! The settings publish the accounts, like the proxy. A link holds no credential: it is
//! added here, and only for a link to the account's own origin on the NZB path.

use std::sync::{PoisonError, RwLock};

use reqwest::{Client, RequestBuilder, Url, header};

/// The path of the endpoint that builds an NZB.
const NZB_PATH: &str = "/2.0/api/dl-nzb";

/// One account and the address it belongs to.
#[derive(Clone)]
pub struct Account {
    /// The configured address of the service.
    pub url: String,
    /// The account's user name.
    pub user: String,
    /// The account's password.
    pub password: String,
}

static ACCOUNTS: RwLock<Vec<Account>> = RwLock::new(Vec::new());

/// Replaces the known accounts.
pub fn set_accounts(accounts: Vec<Account>) {
    *ACCOUNTS.write().unwrap_or_else(PoisonError::into_inner) = accounts;
}

fn account_for(url: &Url) -> Option<Account> {
    if !url.path().ends_with(NZB_PATH) {
        return None;
    }
    ACCOUNTS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .find(|a| Url::parse(&a.url).is_ok_and(|base| base.origin() == url.origin()))
        .cloned()
}

/// Whether `url` is fetched as an account's `POST`. Such a request follows no redirect.
#[must_use]
pub fn is_account_link(url: &Url) -> bool {
    account_for(url).is_some()
}

/// The request that downloads the NZB at `url`: a `GET`, or for an account's link the
/// form `POST` that names the file, with its credentials.
pub fn nzb_request(client: &Client, url: &Url) -> RequestBuilder {
    let Some(account) = account_for(url) else {
        return client.get(url.clone());
    };
    let param = |name: &str| {
        url.query_pairs()
            .find(|(k, _)| k == name)
            .map_or_else(String::new, |(_, v)| v.into_owned())
    };
    let key = match param("sig") {
        sig if sig.is_empty() => "0".to_owned(),
        sig => format!("0&sig={sig}"),
    };
    let value = format!(
        "{}|{}:{}",
        param("hash"),
        base64(param("name").as_bytes()),
        base64(param("ext").as_bytes())
    );
    let mut target = url.clone();
    target.set_query(None);
    let body = form(&[
        ("autoNZB", "1"),
        (&key, &value),
        ("nameZipQ0", &param("name")),
    ]);
    client
        .post(target)
        .basic_auth(account.user, Some(account.password))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(body)
}

fn form(pairs: &[(&str, &str)]) -> String {
    // A URL's query writer is the form encoder, so no extra dependency is needed.
    let Ok(mut url) = Url::parse("http://form.invalid") else {
        return String::new();
    };
    url.query_pairs_mut().extend_pairs(pairs);
    url.query().unwrap_or_default().to_owned()
}

/// Standard base64 without padding, as the endpoint takes it.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut n = 0u32;
        for (i, byte) in chunk.iter().enumerate() {
            n |= u32::from(*byte) << (16 - 8 * i);
        }
        for i in 0..=chunk.len() {
            let index = (n >> (18 - 6 * i)) & 63;
            out.push(char::from(ALPHABET[index as usize]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_leaves_out_the_padding() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg");
        assert_eq!(base64(b"fo"), "Zm8");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn credentials_go_only_to_the_accounts_own_nzb_endpoint() {
        set_accounts(vec![Account {
            url: "http://news.example".to_owned(),
            user: "u".to_owned(),
            password: "p".to_owned(),
        }]);
        let link = |s: &str| is_account_link(&Url::parse(s).unwrap());
        assert!(link("http://news.example/2.0/api/dl-nzb?hash=a"));
        assert!(!link("https://news.example/2.0/api/dl-nzb?hash=a"));
        assert!(!link("http://other.example/2.0/api/dl-nzb?hash=a"));
        assert!(!link("http://news.example/else"));
    }
}
