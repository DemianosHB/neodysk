//! One release listed by several indexers (#1375): which hits are the same post, and how its
//! copies travel with the one that is listed.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

use jiff::Timestamp;

use crate::cache::Candidate;

/// What tells one release from another.
#[derive(Clone, Copy)]
pub struct Release<'a> {
    pub title: &'a str,
    pub size: i64,
    pub poster: Option<&'a str>,
    pub usenet_date: Option<Timestamp>,
}

impl<'a> From<&'a Candidate> for Release<'a> {
    fn from(c: &'a Candidate) -> Self {
        Self {
            title: &c.title,
            size: c.size,
            poster: c.poster.as_deref(),
            usenet_date: c.usenet_date,
        }
    }
}

/// A release name without case and separators.
#[must_use]
pub fn normalized(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Indexer sizes of one post differ a little, so within 5% counts as the same.
#[must_use]
pub fn same_size(a: i64, b: i64) -> bool {
    a > 0 && b > 0 && a.abs_diff(b) <= a.max(b).unsigned_abs() / 20
}

/// Dates further apart than this, together with another poster, are another post.
const SAME_POST_SECONDS: i64 = 3600;

/// Whether two hits of one name and size were posted apart: both the poster and the date
/// say so. One of them alone is often only how an indexer reports it.
fn posted_apart(a: Release<'_>, b: Release<'_>) -> bool {
    match (a.poster, b.poster, a.usenet_date, b.usenet_date) {
        (Some(poster), Some(other), Some(date), Some(then)) => {
            !poster.eq_ignore_ascii_case(other)
                && date.as_second().abs_diff(then.as_second()) > SAME_POST_SECONDS.unsigned_abs()
        }
        _ => false,
    }
}

/// `items` as groups of one release each, groups in the order of their first member. Every
/// member is compared with that first one, so sizes cannot drift along a chain.
pub fn group<T>(items: Vec<T>, of: impl Fn(&T) -> Release<'_>) -> Vec<Vec<T>> {
    let mut groups: Vec<Vec<T>> = Vec::new();
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for item in items {
        let release = of(&item);
        let name = normalized(release.title);
        let found = by_name.get(&name).and_then(|at| {
            at.iter().copied().find(|&i| {
                let first = of(&groups[i][0]);
                same_size(first.size, release.size) && !posted_apart(first, release)
            })
        });
        if let Some(i) = found {
            groups[i].push(item);
        } else {
            if !name.is_empty() {
                by_name.entry(name).or_default().push(groups.len());
            }
            groups.push(vec![item]);
        }
    }
    groups
}

/// The listed release of each group, and the copies of it by its NZB URL. The listed one is
/// a verified one, else one of an indexer with downloads left, else the first.
#[must_use]
pub fn split_copies(
    candidates: Vec<Candidate>,
    out_of_downloads: &HashSet<String, impl BuildHasher>,
) -> (Vec<Candidate>, HashMap<String, Vec<Candidate>>) {
    let mut leaders = Vec::new();
    let mut copies = HashMap::new();
    for mut members in group(candidates, |c| c.into()) {
        let best = members
            .iter()
            .enumerate()
            .min_by_key(|(i, c)| {
                (
                    !c.verified_available,
                    out_of_downloads.contains(&c.indexer_name),
                    *i,
                )
            })
            .map_or(0, |(i, _)| i);
        let leader = members.remove(best);
        if !members.is_empty() {
            for copy in &mut members {
                copy.copy_of = Some(leader.nzb_url.clone());
            }
            copies.insert(leader.nzb_url.clone(), members);
        }
        leaders.push(leader);
    }
    (leaders, copies)
}

/// `leaders` with the copies of each directly behind it.
#[must_use]
pub fn with_copies(
    leaders: Vec<Candidate>,
    mut copies: HashMap<String, Vec<Candidate>, impl BuildHasher>,
) -> Vec<Candidate> {
    let mut out = Vec::with_capacity(leaders.len());
    for leader in leaders {
        let behind = copies.remove(&leader.nzb_url);
        out.push(leader);
        out.extend(behind.into_iter().flatten());
    }
    out
}

/// Lists a copy in place of a listed release that was filtered out.
pub fn promote_copies(candidates: &mut [Candidate]) {
    let listed: HashSet<String> = candidates
        .iter()
        .filter(|c| c.copy_of.is_none())
        .map(|c| c.nzb_url.clone())
        .collect();
    let mut instead: HashMap<String, String> = HashMap::new();
    for c in candidates {
        let Some(leader) = c.copy_of.clone().filter(|l| !listed.contains(l)) else {
            continue;
        };
        if let Some(new) = instead.get(&leader) {
            c.copy_of = Some(new.clone());
        } else {
            instead.insert(leader, c.nzb_url.clone());
            c.copy_of = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_matching_does_not_depend_on_the_order() {
        assert!(same_size(20, 19) && same_size(19, 20));
        assert!(!same_size(20, 18) && !same_size(18, 20));
    }

    fn hit(title: &str, size: i64, url: &str) -> Candidate {
        Candidate {
            title: title.to_owned(),
            size,
            nzb_url: url.to_owned(),
            indexer_name: url.to_owned(),
            ..Candidate::default()
        }
    }

    fn sizes(candidates: Vec<Candidate>) -> Vec<usize> {
        group(candidates, |c| c.into())
            .iter()
            .map(Vec::len)
            .collect()
    }

    #[test]
    fn case_and_separators_and_a_small_size_difference_are_one_release() {
        assert_eq!(
            sizes(vec![
                hit("A.Name.1080p-GRP", 1000, "1"),
                hit("a name 1080p grp", 1040, "2"),
                hit("A_Name_1080p_GRP", 960, "3"),
            ]),
            [3]
        );
    }

    #[test]
    fn another_size_name_or_post_is_another_release() {
        assert_eq!(
            sizes(vec![
                hit("A.Name.1080p-GRP", 1000, "1"),
                hit("A.Name.1080p-GRP", 1100, "2"),
                hit("A.Name.720p-GRP", 1000, "3"),
                hit("A.Name.1080p-GRP", 0, "4"),
                hit("A.Name.1080p-GRP", 0, "5"),
            ]),
            [1, 1, 1, 1, 1]
        );
        let posted = |url: &str, poster: &str, day: &str| Candidate {
            poster: Some(poster.to_owned()),
            usenet_date: format!("2026-01-{day}T00:00:00Z").parse().ok(),
            ..hit("A.Name", 1000, url)
        };
        assert_eq!(
            sizes(vec![posted("1", "a", "01"), posted("2", "b", "09")]),
            [1, 1]
        );
        assert_eq!(
            sizes(vec![posted("1", "a", "01"), posted("2", "b", "01")]),
            [2]
        );
        assert_eq!(
            sizes(vec![posted("1", "a", "01"), posted("2", "A", "09")]),
            [2]
        );
    }

    #[test]
    fn the_listed_copy_is_verified_else_from_an_indexer_with_downloads_left() {
        let out = HashSet::from(["1".to_owned()]);
        let all = || vec![hit("A", 10, "1"), hit("A", 10, "2"), hit("A", 10, "3")];
        let (leaders, copies) = split_copies(all(), &out);
        assert_eq!(leaders[0].nzb_url, "2");
        assert_eq!(copies["2"].len(), 2);
        let mut verified = all();
        verified[2].verified_available = true;
        let (leaders, copies) = split_copies(verified, &out);
        assert_eq!(leaders[0].nzb_url, "3");
        let flat = with_copies(leaders, copies);
        let urls: Vec<&str> = flat.iter().map(|c| c.nzb_url.as_str()).collect();
        assert_eq!(urls, ["3", "1", "2"]);
        assert!(flat[1..].iter().all(|c| c.copy_of.as_deref() == Some("3")));
    }

    #[test]
    fn a_copy_takes_the_place_of_a_filtered_out_release() {
        let (leaders, copies) = split_copies(
            vec![hit("A", 10, "1"), hit("A", 10, "2"), hit("A", 10, "3")],
            &HashSet::new(),
        );
        let mut left = with_copies(leaders, copies)[1..].to_vec();
        promote_copies(&mut left);
        assert_eq!(left[0].copy_of, None);
        assert_eq!(left[1].copy_of.as_deref(), Some("2"));
    }
}
