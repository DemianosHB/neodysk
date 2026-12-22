//! Which provider entries log in to the same account, and the connection limit they share.
//!
//! A provider counts connections per account, not per entry, so two entries with the same
//! login must not add up their limits. Each entry states the plan's limit; when they
//! differ, the highest one counts, and every entry still keeps to its own.

use std::sync::{Arc, Mutex, PoisonError};

use infinidysk_nntp::Account;
use uuid::Uuid;

use crate::config;

/// Who a provider entry likely logs in as. Two entries likely share an account when the
/// usernames match and either the catalog profiles or the hostnames match. A backbone
/// alone never matches. An entry without a username matches nothing.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AccountKey {
    username: String,
    profile: Option<String>,
    host: String,
}

impl AccountKey {
    pub(crate) fn of(provider: &config::Provider) -> Self {
        Self {
            username: provider.username.trim().to_owned(),
            profile: provider
                .profile
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_owned),
            host: normalize_host(&provider.hostname),
        }
    }

    pub(crate) fn shares_account(&self, other: &Self) -> bool {
        !self.username.is_empty()
            && self.username == other.username
            && ((self.profile.is_some() && self.profile == other.profile)
                || (!self.host.is_empty() && self.host == other.host))
    }
}

/// Lowercase, without surrounding space or a trailing root dot.
fn normalize_host(hostname: &str) -> String {
    hostname.trim().trim_end_matches('.').to_ascii_lowercase()
}

struct Member {
    id: Uuid,
    key: AccountKey,
}

impl Member {
    fn of(provider: &config::Provider) -> Self {
        Self {
            id: provider.id,
            key: AccountKey::of(provider),
        }
    }

    /// The same account: a shared login, or the same unchanged entry without a username.
    fn matches(&self, other: &Self) -> bool {
        self.key.shares_account(&other.key) || (self.id == other.id && self.key == other.key)
    }
}

struct Group {
    members: Vec<Member>,
    account: Arc<Account>,
}

/// The accounts of the saved providers. Kept across saves, so the sockets of a replaced
/// pool still count until they have closed.
#[derive(Default)]
pub(crate) struct Accounts(Mutex<Vec<Group>>);

impl Accounts {
    /// Groups the saved `providers`, disabled ones included, by account.
    pub(crate) fn configure(&self, providers: &[config::Provider]) {
        let mut next: Vec<(Vec<Member>, usize)> = Vec::new();
        for provider in providers {
            let member = Member::of(provider);
            // One entry can join two groups: by profile the one, by hostname the other.
            let (same, rest): (Vec<_>, Vec<_>) = next
                .into_iter()
                .partition(|(members, _)| members.iter().any(|m| m.matches(&member)));
            next = rest;
            let mut limit = usize::from(provider.max_connections);
            let mut members = vec![member];
            for (joined, other) in same {
                members.extend(joined);
                limit = limit.max(other);
            }
            next.push((members, limit));
        }
        let mut groups = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut previous = std::mem::take(&mut *groups);
        for (members, limit) in next {
            let known = previous.iter().position(|group| {
                group
                    .members
                    .iter()
                    .any(|old| members.iter().any(|new| new.matches(old)))
            });
            let account = known.map_or_else(
                || Account::new(limit),
                |index| previous.swap_remove(index).account,
            );
            account.set_limit(limit);
            groups.push(Group { members, account });
        }
    }

    /// The account `provider` logs in to; one of its own when no saved entry shares it,
    /// such as an entry that is only being checked.
    pub(crate) fn of(&self, provider: &config::Provider) -> Arc<Account> {
        let member = Member::of(provider);
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|group| group.members.iter().any(|m| m.matches(&member)))
            .map_or_else(
                || Account::new(provider.max_connections.into()),
                |group| Arc::clone(&group.account),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u128, username: &str, host: &str, connections: u16) -> config::Provider {
        config::Provider {
            id: Uuid::from_u128(id),
            username: username.to_owned(),
            hostname: host.to_owned(),
            max_connections: connections,
            ..config::Provider::default()
        }
    }

    #[test]
    fn entries_with_one_login_share_the_highest_stated_limit() {
        let accounts = Accounts::default();
        let a = entry(1, "user", "news.example.com", 20);
        let b = entry(2, "user", "NEWS.example.com.", 50);
        let c = entry(3, "other", "news.example.com", 10);
        accounts.configure(&[a.clone(), b.clone(), c.clone()]);
        assert!(Arc::ptr_eq(&accounts.of(&a), &accounts.of(&b)));
        assert_eq!(accounts.of(&a).limit(), Some(50));
        assert!(!Arc::ptr_eq(&accounts.of(&a), &accounts.of(&c)));
        assert_eq!(accounts.of(&c).limit(), Some(10));
    }

    #[test]
    fn an_entry_that_matches_two_groups_joins_them() {
        let accounts = Accounts::default();
        let profile = |p: config::Provider| config::Provider {
            profile: Some("catalog".to_owned()),
            ..p
        };
        let a = profile(entry(1, "user", "eu.example.com", 20));
        let b = entry(2, "user", "us.example.com", 30);
        let both = profile(entry(3, "user", "us.example.com", 10));
        accounts.configure(&[a.clone(), b.clone(), both]);
        assert!(Arc::ptr_eq(&accounts.of(&a), &accounts.of(&b)));
        assert_eq!(accounts.of(&a).limit(), Some(30));
    }

    #[tokio::test]
    async fn a_save_keeps_the_account_and_what_it_has_open() {
        let accounts = Accounts::default();
        let a = entry(1, "", "news.example.com", 20);
        accounts.configure(std::slice::from_ref(&a));
        let before = accounts.of(&a);
        let _open = before.acquire().await;
        let edited = config::Provider {
            max_connections: 5,
            ..a
        };
        accounts.configure(std::slice::from_ref(&edited));
        let after = accounts.of(&edited);
        assert!(Arc::ptr_eq(&before, &after));
        assert_eq!((after.limit(), after.used()), (Some(5), 1));
    }

    #[test]
    fn an_unsaved_entry_gets_an_account_of_its_own() {
        let accounts = Accounts::default();
        let saved = entry(1, "user", "news.example.com", 20);
        accounts.configure(std::slice::from_ref(&saved));
        // Another login typed into the same entry is another account.
        let edited = entry(1, "new-user", "news.example.com", 8);
        assert!(!Arc::ptr_eq(&accounts.of(&saved), &accounts.of(&edited)));
        assert_eq!(accounts.of(&edited).limit(), Some(8));
    }
}
