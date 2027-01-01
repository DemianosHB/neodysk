//! Release notes from the `CHANGELOG.md` release-please writes, built into the binary so
//! they always match the running version.

use axum::Json;
use serde::Serialize;
use utoipa::ToSchema;

const CHANGELOG: &str = include_str!("../../../CHANGELOG.md");
/// Notes of every release tag up to the one this binary was built from, stamped by the release
/// workflow into `release-notes.build.md`; a build without a stamp has none.
const BUILD_NOTES: &str = include_str!(concat!(env!("OUT_DIR"), "/release-notes.build.md"));
/// The stamped section with the plain-language notes (`.github/scripts/stamp-release-notes.sh`).
const HIGHLIGHTS: &str = "Highlights";

#[derive(Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct Release {
    pub version: String,
    /// `YYYY-MM-DD`.
    pub date: Option<String>,
    /// The changes since the previous release on GitHub.
    pub url: Option<String>,
    pub sections: Vec<ReleaseSection>,
}

#[derive(Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReleaseSection {
    /// Such as "Features" or "Bug Fixes".
    pub title: String,
    /// Changes that need action when upgrading.
    pub breaking: bool,
    pub changes: Vec<ReleaseChange>,
}

#[derive(Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReleaseChange {
    /// The part of infinidysk it touches, such as `queue`.
    pub scope: Option<String>,
    pub text: String,
    /// The issue, then the commit.
    pub links: Vec<ReleaseLink>,
}

#[derive(Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct ReleaseLink {
    pub label: String,
    pub url: String,
}

/// Release notes of this version and every one before it, newest first.
#[utoipa::path(get, path = "/api/v1/release-notes", tag = "status",
    responses((status = 200, body = Vec<Release>)))]
pub async fn get_release_notes() -> Json<Vec<Release>> {
    Json(merge(parse(BUILD_NOTES), parse(CHANGELOG)))
}

/// Every version once, the stamped ones first. A version both sources have shows its stamped
/// highlights and then the changelog's sections, which say the same as the stamped PR titles.
fn merge(stamped: Vec<Release>, mut changelog: Vec<Release>) -> Vec<Release> {
    let mut releases = stamped;
    for release in &mut releases {
        if let Some(at) = changelog.iter().position(|c| c.version == release.version) {
            release.sections.retain(|s| s.title == HIGHLIGHTS);
            release.sections.append(&mut changelog.remove(at).sections);
        }
    }
    releases.extend(changelog);
    releases
}

fn parse(changelog: &str) -> Vec<Release> {
    let mut releases = Vec::<Release>::new();
    let mut change: Option<String> = None;
    for line in changelog.lines().map(str::trim) {
        let heading = line
            .strip_prefix("## ")
            .or_else(|| line.strip_prefix("### "));
        let bullet = line.strip_prefix("* ").or_else(|| line.strip_prefix("- "));
        if heading.is_some() || bullet.is_some() || line.is_empty() {
            push(&mut releases, change.take());
        }
        if let Some(heading) = heading {
            if let Some(release) = release(heading) {
                releases.push(release);
            } else if let Some(release) = releases.last_mut() {
                let title = heading.trim_start_matches('⚠').trim();
                release.sections.push(ReleaseSection {
                    title: title.to_owned(),
                    breaking: title.eq_ignore_ascii_case("breaking changes"),
                    changes: Vec::new(),
                });
            }
        } else if let Some(bullet) = bullet {
            change = Some(bullet.to_owned());
        } else if let Some(change) = &mut change
            && !line.is_empty()
        {
            change.push(' ');
            change.push_str(line);
        }
    }
    push(&mut releases, change);
    releases
}

/// `[1.2.0](compare-url) (2026-11-01)` or `1.2.0 (2026-11-01)`; other headings are sections.
fn release(heading: &str) -> Option<Release> {
    let (version, url, rest) = if let Some(linked) = heading.strip_prefix('[') {
        let (version, rest) = linked.split_once("](")?;
        let (url, rest) = rest.split_once(')')?;
        (version, https(url), rest)
    } else {
        let (version, rest) = heading.split_once(' ').unwrap_or((heading, ""));
        (version, None, rest)
    };
    if !version.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let date = rest
        .trim()
        .strip_prefix('(')
        .and_then(|d| d.strip_suffix(')'))
        .map(str::to_owned);
    Some(Release {
        version: version.to_owned(),
        date,
        url,
        sections: Vec::new(),
    })
}

fn push(releases: &mut [Release], change: Option<String>) {
    if let Some(change) = change
        && let Some(section) = releases.last_mut().and_then(|r| r.sections.last_mut())
    {
        section.changes.push(parse_change(&change));
    }
}

/// `**scope:** text ([#41](url)) ([abc1234](url)) ([@app](url)[bot]), closes [#40](url)`.
fn parse_change(line: &str) -> ReleaseChange {
    let (scope, rest) = match line.strip_prefix("**").and_then(|l| l.split_once(":**")) {
        Some((scope, rest)) => (Some(scope.to_owned()), rest),
        None => (None, line),
    };
    let (mut rest, footers) = split_footers(rest);
    let mut links = Vec::new();
    while let Some(head) = rest.strip_suffix(')')
        && let (head, bot) = head
            .strip_suffix("[bot]")
            .map_or((head, ""), |head| (head, "[bot]"))
        && let Some(head) = head.strip_suffix(')')
        && let Some((head, link)) = head.rsplit_once(" ([")
        && let Some((label, url)) = link.split_once("](")
        && let Some(url) = https(url)
    {
        links.push(ReleaseLink {
            label: format!("{label}{bot}"),
            url,
        });
        rest = head;
    }
    links.reverse();
    links.extend(footers);
    ReleaseChange {
        scope,
        text: unlink(rest.trim()),
        links,
    }
}

/// Splits release-please's `, closes [#40](url)` and `, refs [#39](url)` tails off a change.
/// A tail stays in the text when any part of it is not an `https` link.
fn split_footers(mut line: &str) -> (&str, Vec<ReleaseLink>) {
    let mut links = Vec::new();
    while let Some((head, found)) = line.rmatch_indices(", ").find_map(|(at, comma)| {
        let (word, tail) = line[at + comma.len()..].split_once(' ')?;
        let footer = word.bytes().all(|b| b.is_ascii_lowercase());
        Some((&line[..at], footer.then(|| footer_links(tail))??))
    }) {
        links.splice(0..0, found);
        line = head;
    }
    (line, links)
}

/// `[#40](url) [#39](url)`; `None` when anything else is in the list.
fn footer_links(mut tail: &str) -> Option<Vec<ReleaseLink>> {
    let mut links = Vec::new();
    tail = tail.trim();
    while !tail.is_empty() {
        // The label ends at the first `]`, and `(` must follow it at once: `[plain text] [#40](…)`
        // is text, not one link labelled `plain text] [#40`.
        let (label, after) = tail.strip_prefix('[')?.split_once(']')?;
        let (url, after) = after.strip_prefix('(')?.split_once(')')?;
        links.push(ReleaseLink {
            label: label.to_owned(),
            url: https(url)?,
        });
        tail = after.trim_start_matches([' ', ',']);
    }
    (!links.is_empty()).then_some(links)
}

/// Leaves only the label of each `https` link inside a change's text; others stay as written.
fn unlink(mut text: &str) -> String {
    let mut plain = String::new();
    while let Some(open) = text.find('[') {
        let (before, link) = text.split_at(open);
        plain.push_str(before);
        if let Some((label, url, after)) = leading_link(link) {
            if https(url).is_some() {
                plain.push_str(&unlink(label));
            } else {
                plain.push_str(&link[..link.len() - after.len()]);
            }
            text = after;
        } else {
            plain.push('[');
            text = &link[1..];
        }
    }
    plain.push_str(text);
    plain
}

/// Label, URL and remainder of the `[label](url)` that `text` starts with. The label may hold
/// brackets of its own, as a linked badge does.
fn leading_link(text: &str) -> Option<(&str, &str, &str)> {
    let mut depth = 0_usize;
    let (end, _) = text.match_indices(['[', ']']).find(|&(_, bracket)| {
        if bracket == "[" {
            depth += 1;
        } else {
            depth -= 1;
        }
        depth == 0
    })?;
    // The destination ends at the `)` that closes its opening one, so a URL may hold pairs.
    let tail = text[end + 1..].strip_prefix('(')?;
    let mut depth = 0_usize;
    let (close, _) = tail.match_indices(['(', ')']).find(|&(_, paren)| {
        let closes = paren == ")" && depth == 0;
        if paren == "(" {
            depth += 1;
        } else {
            depth = depth.saturating_sub(1);
        }
        closes
    })?;
    Some((&text[1..end], &tail[..close], &tail[close + 1..]))
}

/// Only web links reach the UI's `href`s.
fn https(url: &str) -> Option<String> {
    url.starts_with("https://").then(|| url.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closes_tail_with_plain_text_stays_in_the_text() {
        let line = "fix it, closes [plain text] [#40](https://example.com/issues/40)";
        let (text, links) = split_footers(line);
        assert_eq!(text, line);
        assert_eq!(links, Vec::new());
        let (text, links) = split_footers("fix it, closes [#40](https://example.com/issues/40)");
        assert_eq!(text, "fix it");
        assert_eq!(links.len(), 1);
    }

    #[test]
    fn any_lowercase_footer_word_splits_off_the_end() {
        let change = parse_change(
            "keep it ([abc1234](https://example.com/c/abc1234)), closes [#40](https://example.com/i/40), refs [#39](https://example.com/i/39)",
        );
        assert_eq!(change.text, "keep it");
        assert_eq!(labels(&change), ["abc1234", "#40", "#39"]);
    }

    #[test]
    fn an_author_link_keeps_its_bot_suffix() {
        let change = parse_change(
            "bump a crate ([abc1234](https://example.com/c/abc1234)) ([@dependabot](https://example.com/apps/dependabot)[bot])",
        );
        assert_eq!(change.text, "bump a crate");
        assert_eq!(labels(&change), ["abc1234", "@dependabot[bot]"]);
        assert_eq!(change.links[1].url, "https://example.com/apps/dependabot");
    }

    #[test]
    fn a_link_in_the_subject_keeps_only_its_label() {
        let change = parse_change(
            "broken since [#7](https://example.com/i/7) (see [a [b]](https://example.com/b)) ([abc1234](https://example.com/c/abc1234))",
        );
        assert_eq!(change.text, "broken since #7 (see a [b])");
        assert_eq!(labels(&change), ["abc1234"]);
        let change = parse_change("[x] then [y](https://example.com/y), and ü");
        assert_eq!(change.text, "[x] then y, and ü");
    }

    #[test]
    fn an_https_link_around_brackets_keeps_the_inner_labels() {
        let line = "[![badge](https://example.com/badge.svg)](https://example.com) passes";
        assert_eq!(parse_change(line).text, "!badge passes");
    }

    #[test]
    fn a_parenthesized_url_keeps_only_its_label() {
        let change = parse_change("see [x](https://example.com/a_(b)) now");
        assert_eq!(change.text, "see x now");
    }

    #[test]
    fn non_https_links_stay_as_written() {
        for line in [
            "see [x](http://example.com) now",
            "tail, refs [#1](http://example.com/i/1)",
            "by someone ([@app](javascript:alert(1))[bot])",
            "open [bracket and [y](",
            "a [![badge](https://example.com/badge.svg)](http://example.com) badge",
            "[see [x](https://example.com/x)](mailto:someone)",
        ] {
            let change = parse_change(line);
            assert_eq!(change.text, line);
            assert_eq!(change.links, Vec::new());
        }
    }

    fn labels(change: &ReleaseChange) -> Vec<&str> {
        change.links.iter().map(|l| l.label.as_str()).collect()
    }

    #[test]
    fn parses_release_please_output() {
        let changelog = "# Changelog

## [2.0.0](https://example.com/compare/v1.0.0...v2.0.0) (2026-11-01)


### ⚠ BREAKING CHANGES

* **db:** old databases no longer open. Back up the config
directory first.

### Bug Fixes

* **queue:** keep paused jobs paused ([#41](https://example.com/issues/41)) ([abc1234](https://example.com/commit/abc1234))
* unscoped fix ([def5678](https://example.com/commit/def5678))
* not a link ([x](javascript:alert(1)))
* **mount:** retry busy unmounts ([#43](https://example.com/issues/43)) ([0123abc](https://example.com/commit/0123abc)), closes [#40](https://example.com/issues/40) [#39](https://example.com/issues/39)
* keeps a plain closes, closes the gap

## 1.0.0 (2026-10-01)

### Features

* first release
";
        let link = |label: &str, url: &str| ReleaseLink {
            label: label.to_owned(),
            url: url.to_owned(),
        };
        assert_eq!(
            parse(changelog),
            [
                Release {
                    version: "2.0.0".to_owned(),
                    date: Some("2026-11-01".to_owned()),
                    url: Some("https://example.com/compare/v1.0.0...v2.0.0".to_owned()),
                    sections: vec![
                        ReleaseSection {
                            title: "BREAKING CHANGES".to_owned(),
                            breaking: true,
                            changes: vec![ReleaseChange {
                                scope: Some("db".to_owned()),
                                text: "old databases no longer open. Back up the config directory first."
                                    .to_owned(),
                                links: vec![],
                            }],
                        },
                        ReleaseSection {
                            title: "Bug Fixes".to_owned(),
                            breaking: false,
                            changes: vec![
                                ReleaseChange {
                                    scope: Some("queue".to_owned()),
                                    text: "keep paused jobs paused".to_owned(),
                                    links: vec![
                                        link("#41", "https://example.com/issues/41"),
                                        link("abc1234", "https://example.com/commit/abc1234"),
                                    ],
                                },
                                ReleaseChange {
                                    scope: None,
                                    text: "unscoped fix".to_owned(),
                                    links: vec![link(
                                        "def5678",
                                        "https://example.com/commit/def5678"
                                    )],
                                },
                                ReleaseChange {
                                    scope: None,
                                    text: "not a link ([x](javascript:alert(1)))".to_owned(),
                                    links: vec![],
                                },
                                ReleaseChange {
                                    scope: Some("mount".to_owned()),
                                    text: "retry busy unmounts".to_owned(),
                                    links: vec![
                                        link("#43", "https://example.com/issues/43"),
                                        link("0123abc", "https://example.com/commit/0123abc"),
                                        link("#40", "https://example.com/issues/40"),
                                        link("#39", "https://example.com/issues/39"),
                                    ],
                                },
                                ReleaseChange {
                                    scope: None,
                                    text: "keeps a plain closes, closes the gap".to_owned(),
                                    links: vec![],
                                },
                            ],
                        },
                    ],
                },
                Release {
                    version: "1.0.0".to_owned(),
                    date: Some("2026-10-01".to_owned()),
                    url: None,
                    sections: vec![ReleaseSection {
                        title: "Features".to_owned(),
                        breaking: false,
                        changes: vec![ReleaseChange {
                            scope: None,
                            text: "first release".to_owned(),
                            links: vec![],
                        }],
                    }],
                },
            ]
        );
    }

    #[test]
    fn parses_a_stamped_fork_release() {
        let notes = "## [2-beta.04](https://github.com/DemianosHB/neodysk/releases/tag/v2-beta.04) (2026-11-27)\n\n### Changes\n\n* fix(ui): let fetch set the form content-type ([#47](https://github.com/DemianosHB/neodysk/pull/47))\n";
        let releases = parse(notes);
        assert_eq!(releases.len(), 1);
        assert_eq!(releases[0].version, "2-beta.04");
        assert_eq!(releases[0].date.as_deref(), Some("2026-11-27"));
        assert_eq!(
            releases[0].url.as_deref(),
            Some("https://github.com/DemianosHB/neodysk/releases/tag/v2-beta.04")
        );
        assert_eq!(releases[0].sections[0].title, "Changes");
        assert!(!releases[0].sections[0].breaking);
        assert_eq!(
            releases[0].sections[0].changes[0].text,
            "fix(ui): let fetch set the form content-type"
        );
        assert_eq!(releases[0].sections[0].changes[0].links[0].label, "#47");
    }

    #[test]
    fn a_version_in_both_sources_is_listed_once() {
        let stamped = parse(
            "## [3.1.0](https://example.com/tag/v3.1.0) (2026-12-25)\n\n### Highlights\n\n* Plain words ([#2](https://example.com/pull/2))\n\n### Changes\n\n* fix(ui): a title ([#2](https://example.com/pull/2))\n\n\
             ## [2-beta.04](https://example.com/tag/v2-beta.04) (2026-11-27)\n\n### Changes\n\n* fix(ui): only stamped\n",
        );
        let changelog = parse(
            "## [3.1.0](https://example.com/compare) (2026-12-25)\n\n### Bug Fixes\n\n* **ui:** a title\n\n\
             ## 2.0.0-alpha.1 (2026-10-01)\n\n### Features\n\n* only in the changelog\n",
        );
        let releases = merge(stamped, changelog);
        let listed: Vec<(&str, Vec<&str>)> = releases
            .iter()
            .map(|r| {
                let titles = r.sections.iter().map(|s| s.title.as_str()).collect();
                (r.version.as_str(), titles)
            })
            .collect();
        assert_eq!(
            listed,
            [
                ("3.1.0", vec!["Highlights", "Bug Fixes"]),
                ("2-beta.04", vec!["Changes"]),
                ("2.0.0-alpha.1", vec!["Features"]),
            ]
        );
        assert_eq!(
            releases[0].url.as_deref(),
            Some("https://example.com/tag/v3.1.0")
        );
    }

    #[test]
    fn reads_every_change_of_the_shipped_changelog() {
        let releases = parse(CHANGELOG);
        assert_eq!(
            releases.first().map(|r| r.version.as_str()),
            Some(crate::update::VERSION)
        );
        let bullets = CHANGELOG.lines().filter(|l| l.starts_with("* ")).count();
        let changes: Vec<_> = releases
            .iter()
            .flat_map(|r| &r.sections)
            .flat_map(|s| &s.changes)
            .collect();
        assert_eq!(changes.len(), bullets);
        assert!(changes.iter().all(|c| !c.text.is_empty()));
        assert!(
            changes.iter().all(|c| !c.text.contains(", closes [#")),
            "a change text keeps a closes tail"
        );
        assert!(
            changes.iter().all(|c| !c.text.contains("](https://")),
            "a change text keeps a raw link"
        );
        assert!(
            releases
                .iter()
                .all(|r| r.date.is_some() && !r.sections.is_empty())
        );
    }
}
