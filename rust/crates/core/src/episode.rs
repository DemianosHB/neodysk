//! The `SxxExx` tag a release's file names carry, and the folder layout a season pack is
//! handed off in: `<series>/Season NN/<series> SxxEyy.ext` (#326).

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;

use crate::media;

/// The season and episodes one file name names: `S01E02`, `s01e02e03` or `S1E2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EpisodeTag {
    pub season: u32,
    /// The tag's first episode; equal to [`Self::last`] for a single episode.
    pub first: u32,
    pub last: u32,
}

impl EpisodeTag {
    /// `S01E02`, or `S01E02E03` for a tag spanning episodes.
    #[must_use]
    pub fn code(&self) -> String {
        let code = episode_code(self.season, self.first);
        if self.last == self.first {
            code
        } else {
            format!("{code}E{:02}", self.last)
        }
    }
}

/// `S01E02`: the convention Watchtower titles, the Arrs and this layout share.
#[must_use]
pub fn episode_code(season: u32, episode: u32) -> String {
    format!("S{season:02}E{episode:02}")
}

/// The episode tag of a file or folder name, case-insensitively.
///
/// A tag counts where a word starts, so `Show.S01E02.mkv` and `Show - s1e2.mkv` have one
/// and `XS01E02.mkv` does not.
#[must_use]
pub fn episode_tag(name: &str) -> Option<EpisodeTag> {
    scan(name).map(|(tag, _)| tag)
}

/// Whether a release name names a season or an episode: `S01`, `Season 2`, `S01E02`.
#[must_use]
pub fn names_season(name: &str) -> bool {
    static SEASON: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(^|[. _\-\[(])(s[0-9]{1,2}|season[. _]?[0-9]{1,2})($|[. _\-\])])")
            .expect("valid regex literal")
    });
    episode_tag(name).is_some() || SEASON.is_match(name)
}

/// Where one file of a season pack goes, relative to the release's own folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    /// The folders below the category folder: the series and its season.
    pub dirs: [String; 2],
    /// The stem the file is named after.
    pub stem: String,
}

/// The split layout of a season pack: for each path (components below the release's own
/// folder, the file name last), where that file goes.
///
/// A pack is a release with more than one video carrying an episode tag; a release of one
/// episode keeps today's layout, and so does everything the [`placements`] rules leave
/// alone.
#[must_use]
pub fn season_pack_layout(paths: &[&[String]]) -> Vec<Option<Placement>> {
    let layout = placements(paths);
    let videos = paths
        .iter()
        .zip(&layout)
        .filter(|(path, placement)| {
            placement.is_some() && path.last().is_some_and(|name| media::is_video(name))
        })
        .count();
    if videos < 2 {
        return vec![None; paths.len()];
    }
    layout
}

/// Where each path goes when its name carries an episode tag, whatever the release is.
///
/// A video is named `<series> SxxEyy`; a sidecar such as a subtitle keeps what followed the
/// tag, so `Show.S01E02.en.srt` stays the subtitle of `Show S01E02.strm`. A name without a
/// tag, a name whose series would be empty, and a name whose target another file of the
/// pack already claims all keep the release layout.
fn placements(paths: &[&[String]]) -> Vec<Option<Placement>> {
    let mut claimed: HashSet<String> = HashSet::new();
    let mut layout = Vec::with_capacity(paths.len());
    for path in paths {
        let mut placement = placed(path);
        if let Some(p) = &placement
            && !claimed.insert(p.stem.to_lowercase())
        {
            placement = None;
        }
        layout.push(placement);
    }
    layout
}

/// Where `path` goes when its name carries an episode tag.
fn placed(path: &[String]) -> Option<Placement> {
    let name = path.last()?;
    let (tag, at) = scan(name)?;
    let stem = stem_of(name);
    // A tag in the extension (`Show.S01E02` has none) names no episode.
    if at.end > stem.len() {
        return None;
    }
    let series = series_name(&name[..at.start]);
    if series.is_empty() {
        return None;
    }
    let code = tag.code();
    let stem = if media::is_video(name) {
        format!("{series} {code}")
    } else {
        let rest = stem[at.end.min(stem.len())..].trim_end_matches([' ', '.', '-', '_']);
        format!("{series} {code}{rest}")
    };
    Some(Placement {
        dirs: [series, format!("Season {:02}", tag.season)],
        stem,
    })
}

/// The episode tag in `name` and where it sits.
fn scan(name: &str) -> Option<(EpisodeTag, std::ops::Range<usize>)> {
    let bytes = name.as_bytes();
    (0..bytes.len()).find_map(|i| {
        let word_start = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        (word_start && bytes[i].eq_ignore_ascii_case(&b's')).then(|| tag_at(bytes, i))?
    })
}

/// The episode tag that starts with the `s` at `start`.
fn tag_at(bytes: &[u8], start: usize) -> Option<(EpisodeTag, std::ops::Range<usize>)> {
    fn digit(bytes: &[u8], i: usize, max: usize) -> Option<(u32, usize)> {
        let run = bytes
            .get(i..)?
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .take(max)
            .count();
        (run > 0).then(|| (number(&bytes[i..i + run]), i + run))
    }
    let (season, at) = digit(bytes, start + 1, 4)?;
    if !bytes.get(at)?.eq_ignore_ascii_case(&b'e') {
        return None;
    }
    let (first, mut at) = digit(bytes, at + 1, 3)?;
    let mut last = first;
    while bytes.get(at).is_some_and(|b| b.eq_ignore_ascii_case(&b'e'))
        && let Some((episode, after)) = digit(bytes, at + 1, 3)
    {
        last = episode;
        at = after;
    }
    Some((
        EpisodeTag {
            season,
            first,
            last,
        },
        start..at,
    ))
}

/// The number `digits` spells; `0` only for all-zero digits.
fn number(digits: &[u8]) -> u32 {
    digits
        .iter()
        .fold(0_u32, |n, d| n * 10 + u32::from(d - b'0'))
}

static SEASONS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bseasons[. _]?[0-9]{1,2}\s?-\s?[0-9]{1,2}\b").expect("valid regex literal")
});

static ABSOLUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s-\s([0-9]{1,4})(?:v[0-9])?(?:\s?[-~]\s?([0-9]{1,4})(?:v[0-9])?)?(?:\s*[\[(]([^\])]*)|\.(?:mkv|mp4|avi)$|$)",
    )
    .expect("valid regex literal")
});

static AIR_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:^|[^0-9])((?:19|20)[0-9]{2})[. _-](0[1-9]|1[0-2])[. _-](0[1-9]|[12][0-9]|3[01])(?:[^0-9]|$)",
    )
    .expect("valid regex literal")
});

/// The absolute episode numbers a name carries, first and last: ` - 05`, ` - 05v2` or
/// ` - 01-12` before a bracket or the end. A year, as the number or in brackets after it,
/// means a movie with a number in its name.
#[must_use]
pub fn absolute_numbers(name: &str) -> Option<(u32, u32)> {
    // `Seasons 1 - 3` numbers seasons, not episodes.
    if SEASONS.is_match(name) {
        return None;
    }
    let found = ABSOLUTE.captures(name)?;
    // `[1080]` is a resolution, not a year.
    let is_year = |text: &str| {
        text.len() == 4
            && text
                .parse::<u16>()
                .is_ok_and(|year| (1900..=2099).contains(&year))
    };
    // A year in the number's place is a movie's too.
    if is_year(&found[1]) || found.get(3).is_some_and(|inside| is_year(inside.as_str())) {
        return None;
    }
    let number = |i| found.get(i).and_then(|n| n.as_str().parse::<u32>().ok());
    let first = number(1)?;
    let last = number(2).filter(|last| *last >= first).unwrap_or(first);
    Some((first, last))
}

/// The air date a name carries, as year, month and day.
#[must_use]
pub fn air_date(name: &str) -> Option<(u16, u8, u8)> {
    let found = AIR_DATE.captures(name)?;
    Some((
        found[1].parse().ok()?,
        found[2].parse().ok()?,
        found[3].parse().ok()?,
    ))
}

/// `name` without its extension.
fn stem_of(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// The series a release name names, as a folder name: dots and underscores to spaces,
/// runs of spaces folded and the separators around the tag dropped.
fn series_name(prefix: &str) -> String {
    let spaced: String = prefix
        .chars()
        .map(|c| if matches!(c, '.' | '_') { ' ' } else { c })
        .collect();
    let folded = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    folded.trim_matches([' ', '-']).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> Vec<String> {
        name.split('/').map(str::to_owned).collect()
    }

    fn layout(names: &[&str]) -> Vec<Option<Placement>> {
        let paths: Vec<Vec<String>> = names.iter().map(|n| path(n)).collect();
        let refs: Vec<&[String]> = paths.iter().map(Vec::as_slice).collect();
        placements(&refs)
    }

    fn pack(names: &[&str]) -> Vec<Option<Placement>> {
        let paths: Vec<Vec<String>> = names.iter().map(|n| path(n)).collect();
        let refs: Vec<&[String]> = paths.iter().map(Vec::as_slice).collect();
        season_pack_layout(&refs)
    }

    fn dirs(dirs: [&str; 2]) -> [String; 2] {
        dirs.map(str::to_owned)
    }

    #[test]
    fn reads_episode_tags_case_insensitively() {
        let tag = |name| episode_tag(name);
        assert_eq!(
            tag("Show.Name.S01E02.1080p.mkv"),
            Some(EpisodeTag {
                season: 1,
                first: 2,
                last: 2
            })
        );
        assert_eq!(
            tag("show - s1e2.mkv").map(|t| (t.season, t.first)),
            Some((1, 2))
        );
        assert_eq!(
            tag("Show.s01e02e03.mkv").map(|t| (t.first, t.last)),
            Some((2, 3))
        );
        assert_eq!(tag("Show.S01E02E03E04.mkv").map(|t| t.last), Some(4));
        assert!(tag("Season 01").is_none());
        assert!(tag("Show.1080p.WEB-DL.mkv").is_none());
        assert!(tag("XS01E02.mkv").is_none(), "mid-word is no tag");
        assert!(tag("Show.S01.mkv").is_none(), "no episode");
        assert!(tag("Show.S01E.mkv").is_none(), "no episode number");
        assert_eq!(tag("Über.S01E02.mkv").map(|t| t.season), Some(1));
    }

    #[test]
    fn names_a_video_by_its_series_and_episode() {
        assert_eq!(
            layout(&["Show.Name.S01E02.1080p.WEB-DL-GRP/a.mkv"])[0],
            None,
            "no tag, no layout"
        );
        assert_eq!(
            layout(&["Show.Name.S01E02.1080p.WEB-DL-GRP.mkv"])[0],
            Some(Placement {
                dirs: dirs(["Show Name", "Season 01"]),
                stem: "Show Name S01E02".to_owned(),
            })
        );
        assert_eq!(
            layout(&["Show_Name.s12e07e08.mkv"])[0],
            Some(Placement {
                dirs: dirs(["Show Name", "Season 12"]),
                stem: "Show Name S12E07E08".to_owned(),
            })
        );
    }

    #[test]
    fn keeps_what_followed_the_tag_on_a_sidecar() {
        let layout = layout(&[
            "Show.Name.S01E02.1080p.mkv",
            "Show.Name.S01E02.1080p.en.srt",
            "Show.Name.S01E02.1080p.de.forced.ass",
        ]);
        assert_eq!(
            layout,
            [
                Some(Placement {
                    dirs: dirs(["Show Name", "Season 01"]),
                    stem: "Show Name S01E02".to_owned(),
                }),
                Some(Placement {
                    dirs: dirs(["Show Name", "Season 01"]),
                    stem: "Show Name S01E02.1080p.en".to_owned(),
                }),
                Some(Placement {
                    dirs: dirs(["Show Name", "Season 01"]),
                    stem: "Show Name S01E02.1080p.de.forced".to_owned(),
                }),
            ]
        );
    }

    #[test]
    fn a_name_without_a_series_keeps_the_release_layout() {
        assert_eq!(layout(&["S01E02.mkv"])[0], None);
        assert_eq!(layout(&["Season 01/S01E02.mkv"])[0], None);
    }

    #[test]
    fn one_target_per_name() {
        let layout = layout(&[
            "Show.S01E02.1080p.mkv",
            "Show.S01E02.2160p.mkv",
            "Show.S01E03.mkv",
        ]);
        assert!(layout[0].is_some());
        assert_eq!(layout[1], None, "the first file keeps the name");
        assert!(layout[2].is_some());
    }

    #[test]
    fn only_a_release_of_several_episodes_is_split() {
        let one = pack(&["Show.S01E02.1080p.mkv", "Show.S01E02.1080p.en.srt"]);
        assert_eq!(one, [None, None], "one episode keeps today's layout");
        let pack = pack(&["Show.S01E02.1080p.mkv", "Show.S01E03.1080p.mkv"]);
        assert!(pack.iter().all(Option::is_some));
    }

    #[test]
    fn nested_folders_do_not_change_the_target() {
        let layout = layout(&["Season 01/Show.S01E02.mkv", "Extras/Show.S01E09.mkv"]);
        assert_eq!(
            layout[0],
            Some(Placement {
                dirs: dirs(["Show", "Season 01"]),
                stem: "Show S01E02".to_owned(),
            })
        );
        assert_eq!(
            layout[1].as_ref().map(|p| p.stem.clone()),
            Some("Show S01E09".to_owned())
        );
    }

    #[test]
    fn a_season_folder_names_the_season_when_the_tag_does() {
        assert_eq!(
            layout(&["Season 02/Show.S02E05.mkv"])[0]
                .as_ref()
                .map(|p| p.dirs.clone()),
            Some(dirs(["Show", "Season 02"]))
        );
    }

    #[test]
    fn folds_release_separators_in_the_series_name() {
        assert_eq!(
            layout(&["The_Show.2020.-.S01E02.mkv"])[0]
                .as_ref()
                .map(|p| p.dirs[0].clone()),
            Some("The Show 2020".to_owned())
        );
    }
}
