//! #830: the devices an account has signed in from (migration 0045).
//!
//! A sign-in from an address or browser the account has not used before is worth telling
//! the admin about. [`Db::note_login_device`] records each successful sign-in as a
//! (account, address, browser) row and says whether it was new. The browser is stored as a
//! SHA-256 of its `User-Agent`, never as text, and an account keeps only its most recent
//! few devices, so the table stays small.

use std::fmt::Write as _;
use std::net::IpAddr;

use sha2::{Digest as _, Sha256};
use sqlx::FromRow;

use crate::ip_blocks::{block_key, key_label};
use crate::{Db, Error, Pool, on};

/// One device as stored.
#[derive(Clone, Debug, PartialEq, Eq, FromRow)]
pub struct LoginDeviceRow {
    pub username: String,
    /// The client address; an IPv6 client is written `<network>/64`.
    pub ip: String,
    pub ua_hash: String,
    /// Unix milliseconds.
    pub first_seen: i64,
    /// Unix milliseconds.
    pub last_seen: i64,
}

/// What a sign-in turned out to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceSeen {
    /// The account has signed in from this address with this browser before.
    Known,
    /// A known address, but a browser the account has not used from it.
    NewBrowser,
    /// An address the account has not signed in from before.
    NewAddress,
}

/// The lowercase hex SHA-256 a `User-Agent` is stored under.
#[must_use]
pub fn ua_hash(user_agent: &str) -> String {
    Sha256::digest(user_agent.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The row id of one device.
fn device_id(username: &str, ip: &str, ua_hash: &str) -> String {
    self::ua_hash(&format!("{username}\n{ip}\n{ua_hash}"))
}

impl Db {
    /// Records a successful sign-in of `username` from `ip` with a browser whose
    /// `User-Agent` hashes to `ua_hash`, and says whether the account had used that device
    /// before. At most `keep` devices stay per account; the least recently used go first.
    pub async fn note_login_device(
        &self,
        username: &str,
        ip: IpAddr,
        ua_hash: &str,
        now_ms: i64,
        keep: usize,
    ) -> Result<DeviceSeen, Error> {
        let ip = key_label(block_key(ip));
        let known = self.login_devices(username).await?;
        let seen = if known.iter().any(|d| d.ip == ip && d.ua_hash == ua_hash) {
            DeviceSeen::Known
        } else if known.iter().any(|d| d.ip == ip) {
            DeviceSeen::NewBrowser
        } else {
            DeviceSeen::NewAddress
        };
        let id = device_id(username, &ip, ua_hash);
        let sql = "INSERT INTO login_devices (id, username, ip, ua_hash, first_seen, last_seen) \
                   VALUES ($1, $2, $3, $4, $5, $5) \
                   ON CONFLICT (id) DO UPDATE SET last_seen = excluded.last_seen";
        on!(self, pool => sqlx::query(sql)
            .bind(&id)
            .bind(username)
            .bind(&ip)
            .bind(ua_hash)
            .bind(now_ms)
            .execute(pool)
            .await?
            .rows_affected());
        // `known` is newest first; the new device takes one slot, so keep `keep - 1` of them.
        if seen != DeviceSeen::Known {
            for old in known
                .iter()
                .filter(|d| d.ip != ip || d.ua_hash != ua_hash)
                .skip(keep.saturating_sub(1))
            {
                self.forget_login_device(username, &old.ip, &old.ua_hash)
                    .await?;
            }
        }
        Ok(seen)
    }

    /// The devices of `username`, most recently used first.
    pub async fn login_devices(&self, username: &str) -> Result<Vec<LoginDeviceRow>, Error> {
        let sql = "SELECT username, ip, ua_hash, first_seen, last_seen FROM login_devices \
                   WHERE username = $1 ORDER BY last_seen DESC, id";
        Ok(on!(self, pool => sqlx::query_as(sql)
            .bind(username)
            .fetch_all(pool)
            .await?))
    }

    /// Forgets one device, so its next sign-in alerts again. `false` when it was not there.
    pub async fn forget_login_device(
        &self,
        username: &str,
        ip: &str,
        ua_hash: &str,
    ) -> Result<bool, Error> {
        let id = device_id(username, ip, ua_hash);
        let done = on!(self, pool => sqlx::query("DELETE FROM login_devices WHERE id = $1")
            .bind(&id)
            .execute(pool)
            .await?
            .rows_affected());
        Ok(done > 0)
    }

    /// Forgets every device of `username`, for a deleted account.
    pub async fn forget_login_devices(&self, username: &str) -> Result<u64, Error> {
        Ok(
            on!(self, pool => sqlx::query("DELETE FROM login_devices WHERE username = $1")
            .bind(username)
            .execute(pool)
            .await?
            .rows_affected()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn db() -> Db {
        let path = std::env::temp_dir().join(format!(
            "infinidysk-devices-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .expect("connect")
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn the_user_agent_is_stored_as_a_hash() {
        let hash = ua_hash("Mozilla/5.0");
        assert_eq!(hash.len(), 64);
        assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(!hash.contains("Mozilla"));
        assert_ne!(hash, ua_hash("Mozilla/5.1"));
    }

    #[tokio::test]
    async fn a_device_is_new_once() {
        let db = db().await;
        let a = ua_hash("firefox");
        let b = ua_hash("curl");
        let seen = |user: &'static str, addr: &'static str, ua: &str, t: i64| {
            let (db, ua) = (db.clone(), ua.to_owned());
            async move {
                db.note_login_device(user, ip(addr), &ua, t, 10)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            seen("ann", "203.0.113.5", &a, 1).await,
            DeviceSeen::NewAddress
        );
        assert_eq!(seen("ann", "203.0.113.5", &a, 2).await, DeviceSeen::Known);
        assert_eq!(
            seen("ann", "203.0.113.5", &b, 3).await,
            DeviceSeen::NewBrowser
        );
        assert_eq!(
            seen("ann", "198.51.100.7", &a, 4).await,
            DeviceSeen::NewAddress
        );
        // Another account has its own devices.
        assert_eq!(
            seen("bob", "203.0.113.5", &a, 5).await,
            DeviceSeen::NewAddress
        );
        assert_eq!(db.login_devices("ann").await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn an_ipv6_client_counts_per_64() {
        let db = db().await;
        let ua = ua_hash("firefox");
        let first = db
            .note_login_device("ann", ip("2001:db8:0:1::1"), &ua, 1, 10)
            .await
            .unwrap();
        let rotated = db
            .note_login_device("ann", ip("2001:db8:0:1:aaaa::9"), &ua, 2, 10)
            .await
            .unwrap();
        let elsewhere = db
            .note_login_device("ann", ip("2001:db8:0:2::1"), &ua, 3, 10)
            .await
            .unwrap();
        assert_eq!(first, DeviceSeen::NewAddress);
        assert_eq!(rotated, DeviceSeen::Known, "a privacy address stays known");
        assert_eq!(elsewhere, DeviceSeen::NewAddress);
        assert_eq!(
            db.login_devices("ann").await.unwrap()[1].ip,
            "2001:db8:0:1::/64"
        );
    }

    #[tokio::test]
    async fn an_account_keeps_only_its_newest_devices() {
        let db = db().await;
        let ua = ua_hash("firefox");
        for (n, addr) in ["192.0.2.1", "192.0.2.2", "192.0.2.3", "192.0.2.4"]
            .into_iter()
            .enumerate()
        {
            db.note_login_device("ann", ip(addr), &ua, i64::try_from(n).unwrap(), 3)
                .await
                .unwrap();
        }
        let kept: Vec<_> = db
            .login_devices("ann")
            .await
            .unwrap()
            .into_iter()
            .map(|d| d.ip)
            .collect();
        assert_eq!(kept, ["192.0.2.4", "192.0.2.3", "192.0.2.2"]);
        // The oldest was evicted, so it alerts again.
        assert_eq!(
            db.note_login_device("ann", ip("192.0.2.1"), &ua, 9, 3)
                .await
                .unwrap(),
            DeviceSeen::NewAddress
        );
    }

    #[tokio::test]
    async fn a_forgotten_device_alerts_again() {
        let db = db().await;
        let ua = ua_hash("firefox");
        db.note_login_device("ann", ip("192.0.2.1"), &ua, 1, 10)
            .await
            .unwrap();
        assert!(
            db.forget_login_device("ann", "192.0.2.1", &ua)
                .await
                .unwrap()
        );
        assert!(
            !db.forget_login_device("ann", "192.0.2.1", &ua)
                .await
                .unwrap()
        );
        assert_eq!(
            db.note_login_device("ann", ip("192.0.2.1"), &ua, 2, 10)
                .await
                .unwrap(),
            DeviceSeen::NewAddress
        );
        assert_eq!(db.forget_login_devices("ann").await.unwrap(), 1);
    }
}
