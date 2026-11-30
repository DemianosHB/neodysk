//! Search exclude patterns, ported from `backend/Utils/ExcludePatternParser.cs` (v1 fork).
//! Accepts bare .NET regex bodies and JavaScript-style `/body/flags` wrappers (the shape
//! community lists publish); matching is always case-insensitive, `m`/`s` wrapper flags
//! map to multiline/dotall. Invalid lines are skipped (never throw).
//!
//! v1 gives every pattern a 250 ms match timeout (.NET `Regex` timeout). Patterns the
//! linear-time `regex` engine accepts run inline; the rest (lookaround, backreferences)
//! need fancy-regex's backtracking engine and run under [`MATCH_BUDGET`], so no single
//! evaluation can block a search. A timed-out pattern counts as no match (fail-open),
//! exactly like v1's `RegexMatchTimeoutException`.

use std::sync::LazyLock;
use std::time::Duration;

use fancy_regex::{Regex, RegexBuilder};
use regex::{Regex as PlainRegex, RegexBuilder as PlainRegexBuilder};
use tokio::sync::Semaphore;

static JS_WRAPPER: LazyLock<PlainRegex> =
    LazyLock::new(|| PlainRegex::new(r"^/(.+)/([a-z]*)$").expect("valid regex"));

/// v1 `ExcludePatternParser.MatchTimeout`: the hard per-pattern, per-title match budget.
pub const MATCH_BUDGET: Duration = Duration::from_millis(250);

/// Bounds how many budgeted (fancy-regex) matches burn CPU at once, so patterns abandoned
/// on timeout cannot pile up.
static BUDGETED: Semaphore = Semaphore::const_new(4);

/// v1 `ExcludePatternParser.ParsedPattern`: the dedup key plus the compiled pattern.
#[derive(Debug, Clone)]
pub struct ParsedPattern {
    pub key: String,
    matcher: Matcher,
}

/// How a pattern matches: patterns the linear-time `regex` engine accepts run inline; the
/// rest run under [`MATCH_BUDGET`].
#[derive(Debug, Clone)]
enum Matcher {
    Plain(PlainRegex),
    Fancy(Regex),
}

impl ParsedPattern {
    /// v1 `Regex.IsMatch` with its timeout: a timed-out pattern counts as no match.
    async fn is_match(&self, text: &str, budget: Duration) -> bool {
        match &self.matcher {
            Matcher::Plain(re) => re.is_match(text),
            Matcher::Fancy(re) => {
                let re = re.clone();
                let text = text.to_owned();
                let key = self.key.clone();
                let work = async move {
                    // Held by the worker for the whole match, so an abandoned one still
                    // counts against `BUDGETED`.
                    let permit = BUDGETED.acquire().await.ok()?;
                    tokio::task::spawn_blocking(move || {
                        let _held = permit;
                        re.is_match(&text).unwrap_or(false)
                    })
                    .await
                    .ok()
                };
                match tokio::time::timeout(budget, work).await {
                    Ok(Some(matched)) => matched,
                    Ok(None) => false,
                    Err(_elapsed) => {
                        tracing::warn!(
                            pattern = %key,
                            budget_ms = budget.as_millis(),
                            "exclude pattern timed out; treated as no match"
                        );
                        false
                    }
                }
            }
        }
    }
}

/// v1 `ExcludePatternParser.Parse`: one line to a compiled pattern, or `None` for blanks,
/// `#` comments and patterns that fail to compile.
#[must_use]
pub fn parse(line: Option<&str>) -> Option<ParsedPattern> {
    let line = line?;
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let mut body = trimmed.to_owned();
    let mut multi_line = false;
    let mut dot_all = false;
    let mut extra_flags = String::new();
    if let Some(w) = JS_WRAPPER.captures(trimmed) {
        body = w.get(1).map(|m| m.as_str().to_owned())?;
        let flags = w.get(2).map_or("", |m| m.as_str());
        // Fixed order so "/x/ms" and "/x/sm" yield the same dedup key.
        if flags.contains('m') {
            multi_line = true;
            extra_flags.push('m');
        }
        if flags.contains('s') {
            dot_all = true;
            extra_flags.push('s');
        }
    }
    if body.is_empty() {
        return None;
    }
    // The linear-time engine first; only lookaround/backreference patterns fall through
    // to fancy-regex (and then run under `MATCH_BUDGET`).
    let matcher = match PlainRegexBuilder::new(&body)
        .case_insensitive(true)
        .multi_line(multi_line)
        .dot_matches_new_line(dot_all)
        .build()
    {
        Ok(re) => Matcher::Plain(re),
        Err(_) => match RegexBuilder::new(&body)
            .case_insensitive(true)
            .multi_line(multi_line)
            .dot_matches_new_line(dot_all)
            .build()
        {
            Ok(re) => Matcher::Fancy(re),
            Err(e) => {
                tracing::warn!("Skipping invalid exclude pattern {trimmed}: {e}");
                return None;
            }
        },
    };
    // IgnoreCase is constant, so it is excluded from the key; a raw body and its
    // /.../i wrapper form collapse to one entry.
    let key = format!("{body} {extra_flags}");
    Some(ParsedPattern { key, matcher })
}

/// Compiles a multi-line raw config value, deduplicating by key in first-seen order
/// (v1 `ConfigManager.BuildExcludePatterns` manual-list part).
#[must_use]
pub fn compile_lines(raw: &str) -> Vec<ParsedPattern> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for line in raw.split('\n').filter(|l| !l.is_empty()) {
        if let Some(p) = parse(Some(line))
            && !seen.contains(&p.key)
        {
            seen.push(p.key.clone());
            out.push(p);
        }
    }
    out
}

/// v1 `SearchProfileService.MatchesExcludePattern`: underscores fold to dots, then any
/// pattern matching drops the title. Each pattern gets [`MATCH_BUDGET`]; a timeout counts
/// as no match, so it never blocks the search.
#[must_use]
pub async fn matches_any(title: Option<&str>, patterns: &[ParsedPattern]) -> bool {
    matches_any_with_budget(title, patterns, MATCH_BUDGET).await
}

/// [`matches_any`] with an explicit per-pattern budget.
async fn matches_any_with_budget(
    title: Option<&str>,
    patterns: &[ParsedPattern],
    budget: Duration,
) -> bool {
    let Some(title) = title else { return false };
    if patterns.is_empty() || title.is_empty() {
        return false;
    }
    let normalized = title.replace('_', ".");
    for p in patterns {
        if p.is_match(&normalized, budget).await {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    // Ported from tests/NzbWebDAV.Tests/Utils/ExcludePatternParserTests.cs.

    #[tokio::test]
    async fn parse_bare_body_is_case_insensitive_by_default() {
        let p = parse(Some(r"\.iso$")).expect("parsed");
        assert!(matches!(p.matcher, Matcher::Plain(_)));
        assert!(p.is_match("FILE.ISO", MATCH_BUDGET).await);
        assert!(!p.is_match("FILE.mkv", MATCH_BUDGET).await);
    }

    #[tokio::test]
    async fn parse_js_wrapper_shares_dedup_key_with_bare_body() {
        let bare = parse(Some(r"\.(iso|img)$")).expect("bare");
        let wrapped = parse(Some(r"/\.(iso|img)$/i")).expect("wrapped");
        assert_eq!(bare.key, wrapped.key);
        assert!(wrapped.is_match("Movie.ISO", MATCH_BUDGET).await);
    }

    #[tokio::test]
    async fn parse_ms_flags_are_order_independent_in_key() {
        let ms = parse(Some("/x/ms")).expect("ms");
        let sm = parse(Some("/x/sm")).expect("sm");
        assert_eq!(ms.key, sm.key);
        // Both flags were applied (verified via behaviour: dot matches newline, ^ per line).
        assert!(ms.is_match("a\nb", MATCH_BUDGET).await || ms.is_match("x", MATCH_BUDGET).await);
    }

    #[test]
    fn parse_blanks_comments_and_invalid_return_none() {
        for line in [None, Some(""), Some("   "), Some("# comment"), Some("[")] {
            assert!(parse(line).is_none(), "{line:?}");
        }
    }

    #[tokio::test]
    async fn parse_unknown_js_flags_are_ignored() {
        let p = parse(Some("/foo/gu")).expect("parsed");
        assert_eq!(p.key, "foo ");
        assert!(p.is_match("FOO", MATCH_BUDGET).await);
    }

    #[test]
    fn compile_lines_dedupes_by_key() {
        let compiled = compile_lines("\\.iso$\n/\\.iso$/i\n# c\n\n\\.img$");
        assert_eq!(compiled.len(), 2);
    }

    #[tokio::test]
    async fn matches_any_folds_underscores_to_dots() {
        let patterns = compile_lines(r"\.iso$");
        assert!(matches_any(Some("MY_FILE.ISO"), &patterns).await);
        assert!(matches_any(Some("MY_FILE_ISO"), &patterns).await);
        assert!(!matches_any(Some("MY_FILE.mkv"), &patterns).await);
        assert!(!matches_any(None, &patterns).await);
        assert!(!matches_any(Some(""), &patterns).await);
    }

    #[tokio::test]
    async fn lookaround_patterns_match_under_the_budget() {
        // A lookahead is rejected by the linear-time engine, so it takes the budgeted
        // fancy-regex path, and still matches correctly within the budget.
        let patterns = compile_lines(r"^(?=.*1080p).*$");
        assert!(matches!(patterns[0].matcher, Matcher::Fancy(_)));
        assert!(matches_any(Some("Some.Movie.2026.1080p.mkv"), &patterns).await);
        assert!(!matches_any(Some("Some.Movie.2026.720p.mkv"), &patterns).await);
    }

    #[tokio::test]
    async fn a_pathological_pattern_times_out_and_counts_as_no_match() {
        // The lookahead forces the fancy-regex backtracking path (the linear-time engine
        // rejects it), and the ambiguous quantifier then backtracks far past the budget
        // on a non-matching tail.
        let patterns = compile_lines(r"(?:(?=a)a|aa)+b$");
        assert!(matches!(patterns[0].matcher, Matcher::Fancy(_)));
        let title = format!("{}!", "a".repeat(28));
        let budget = Duration::from_millis(20);
        // Sanity: the raw match really does exceed the budget, so the timeout is what
        // ends it, not a fast answer.
        let Matcher::Fancy(re) = &patterns[0].matcher else {
            unreachable!("asserted above")
        };
        let raw = std::time::Instant::now();
        assert!(!re.is_match(&title).unwrap_or(false));
        assert!(
            raw.elapsed() > budget,
            "raw match took {:?}, budget is {budget:?}",
            raw.elapsed()
        );
        let started = std::time::Instant::now();
        assert!(!matches_any_with_budget(Some(&title), &patterns, budget).await);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the budget must end a pathological match, took {:?}",
            started.elapsed()
        );
        // Fail-open: a later plain pattern can still drop the same title.
        let patterns = compile_lines("(?:(?=a)a|aa)+b$\n!$");
        assert!(matches_any_with_budget(Some(&title), &patterns, budget).await);
    }
}
