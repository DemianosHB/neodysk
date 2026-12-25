//! Per-profile release rules (#1256): what a release name says about its picture, sound,
//! source and group, and what a profile requires, prefers or leaves out. Pure; an unset
//! rule changes nothing.

use std::collections::HashMap;
use std::sync::LazyLock;

use fancy_regex::Regex;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::quality;

/// Picture height a release name states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
pub enum Resolution {
    #[serde(rename = "4320p")]
    R4320,
    #[serde(rename = "2160p")]
    R2160,
    #[serde(rename = "1080p")]
    R1080,
    #[serde(rename = "720p")]
    R720,
    #[serde(rename = "sd")]
    Sd,
    #[serde(rename = "unknown")]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum Source {
    #[serde(rename = "remux")]
    Remux,
    #[serde(rename = "bluray")]
    BluRay,
    #[serde(rename = "webdl")]
    WebDl,
    #[serde(rename = "webrip")]
    WebRip,
    #[serde(rename = "hdtv")]
    Hdtv,
    #[serde(rename = "dvd")]
    Dvd,
    #[serde(rename = "cam")]
    Cam,
}

/// Dynamic range. A name with none of the HDR tags is `Sdr`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum Hdr {
    #[serde(rename = "dv")]
    DolbyVision,
    #[serde(rename = "hdr10plus")]
    Hdr10Plus,
    #[serde(rename = "hdr10")]
    Hdr10,
    #[serde(rename = "hdr")]
    Hdr,
    #[serde(rename = "sdr")]
    Sdr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum Codec {
    #[serde(rename = "av1")]
    Av1,
    #[serde(rename = "hevc")]
    Hevc,
    #[serde(rename = "avc")]
    Avc,
    #[serde(rename = "vc1")]
    Vc1,
    #[serde(rename = "mpeg2")]
    Mpeg2,
}

/// Declared best first, the order the `audio` sort key uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum Audio {
    #[serde(rename = "atmos")]
    Atmos,
    #[serde(rename = "truehd")]
    TrueHd,
    #[serde(rename = "dtshd")]
    DtsHd,
    #[serde(rename = "flac")]
    Flac,
    #[serde(rename = "ddp")]
    Ddp,
    #[serde(rename = "dts")]
    Dts,
    #[serde(rename = "dd")]
    Dd,
    #[serde(rename = "aac")]
    Aac,
}

/// What one release name states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attributes {
    pub resolution: Resolution,
    pub source: Option<Source>,
    /// Best first; `[Sdr]` when the name states no HDR format.
    pub hdr: Vec<Hdr>,
    pub codec: Option<Codec>,
    /// Best first.
    pub audio: Vec<Audio>,
    /// Lower case.
    pub group: Option<String>,
}

/// A tag between boundaries. `after` is what may not follow.
fn tag(body: &str, after: &str) -> Regex {
    Regex::new(&format!("(?i)(?<![a-z0-9])(?:{body})(?!{after})")).expect("valid regex literal")
}

const WORD: &str = "[a-z0-9]";

static REMUX: LazyLock<Regex> = LazyLock::new(|| tag("remux", WORD));

static HDR_TAGS: LazyLock<[(Hdr, Regex); 4]> = LazyLock::new(|| {
    [
        (Hdr::DolbyVision, tag("dv|dovi|dolby[. ]?vision", WORD)),
        (Hdr::Hdr10Plus, tag(r"hdr10(?:\+|plus|p)", WORD)),
        (Hdr::Hdr10, tag("hdr10", r"[a-z0-9+]")),
        (Hdr::Hdr, tag("hdr", WORD)),
    ]
});

static CODEC_TAGS: LazyLock<[(Codec, Regex); 5]> = LazyLock::new(|| {
    [
        (Codec::Av1, tag("av1", WORD)),
        (Codec::Hevc, tag("x265|h[. ]?265|hevc", WORD)),
        (Codec::Avc, tag("x264|h[. ]?264|avc", WORD)),
        (Codec::Vc1, tag("vc-?1", WORD)),
        (Codec::Mpeg2, tag("mpeg-?2", WORD)),
    ]
});

// The channel layout is often glued on (`DDP5.1`), so digits may follow.
static AUDIO_TAGS: LazyLock<[(Audio, Regex); 8]> = LazyLock::new(|| {
    [
        (Audio::Atmos, tag("atmos", "[a-z]")),
        (Audio::TrueHd, tag("true-?hd", "[a-z]")),
        (Audio::DtsHd, tag("dts[-. ]?(?:hd|ma|x)", "[a-z]")),
        (Audio::Flac, tag("flac", "[a-z]")),
        (Audio::Ddp, tag(r"ddp|dd\+|e-?ac-?3", "[a-z]")),
        (Audio::Dts, tag("dts", "[a-z]|[-. ]?(?:hd|ma|x(?![0-9]))")),
        (Audio::Dd, tag("dd|ac-?3", r"[a-z+]")),
        (Audio::Aac, tag("aac", "[a-z]")),
    ]
});

fn found<T: Copy>(tags: &[(T, Regex)], name: &str) -> Vec<T> {
    tags.iter()
        .filter(|(_, re)| re.is_match(name).unwrap_or(false))
        .map(|(value, _)| *value)
        .collect()
}

/// The release group: a leading `[group]`, else what follows the last `-`.
fn group(name: &str) -> Option<String> {
    let name = name.trim();
    if let Some(rest) = name.strip_prefix('[') {
        return rest.split_once(']').map(|(g, _)| g.to_lowercase());
    }
    let name = name
        .rsplit_once('.')
        .filter(|(_, ext)| matches!(*ext, "mkv" | "mp4" | "avi" | "nzb" | "ts"))
        .map_or(name, |(stem, _)| stem);
    let (head, tail) = name.rsplit_once('-')?;
    let tail = tail.to_lowercase();
    // `WEB-DL`, `DTS-HD` and `Blu-ray` end in a tag, not a group.
    let head = head.to_lowercase();
    let tag = (tail == "dl" && head.ends_with("web"))
        || (tail.starts_with("hd") && head.ends_with("dts"))
        || (tail == "ray" && head.ends_with("blu"));
    (!tag && !tail.is_empty() && tail.chars().all(|c| c.is_ascii_alphanumeric())).then_some(tail)
}

impl Attributes {
    #[must_use]
    pub fn parse(name: &str) -> Self {
        let ranks = quality::parse(Some(name));
        let dotted = name.replace('_', ".");
        let mut hdr = found(&*HDR_TAGS, &dotted);
        if hdr.is_empty() {
            hdr.push(Hdr::Sdr);
        }
        Self {
            resolution: match ranks.resolution {
                quality::RESOLUTION_4320 => Resolution::R4320,
                quality::RESOLUTION_2160 => Resolution::R2160,
                quality::RESOLUTION_1080 => Resolution::R1080,
                quality::RESOLUTION_720 => Resolution::R720,
                quality::RESOLUTION_SD => Resolution::Sd,
                _ => Resolution::Unknown,
            },
            // `BluRay.REMUX` states both; the quality sort reads the first, a rule the finer.
            source: match ranks.source {
                _ if REMUX.is_match(&dotted).unwrap_or(false) => Some(Source::Remux),
                quality::SOURCE_BLURAY => Some(Source::BluRay),
                quality::SOURCE_WEB_DL => Some(Source::WebDl),
                quality::SOURCE_WEB_RIP => Some(Source::WebRip),
                quality::SOURCE_HDTV => Some(Source::Hdtv),
                quality::SOURCE_DVD => Some(Source::Dvd),
                quality::SOURCE_CAM => Some(Source::Cam),
                _ => None,
            },
            hdr,
            codec: found(&*CODEC_TAGS, &dotted).first().copied(),
            audio: found(&*AUDIO_TAGS, &dotted),
            group: group(name),
        }
    }
}

/// What one attribute must, should or must not be. Empty lists say nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(bound(deserialize = "T: Deserialize<'de>"))]
pub struct Rule<T> {
    /// The release must have one of these.
    // The server always sends it, so clients may rely on it.
    #[serde(default = "Vec::new")]
    #[schema(required = true)]
    pub require: Vec<T>,
    /// Releases with one of these are listed first.
    #[serde(default = "Vec::new")]
    #[schema(required = true)]
    pub prefer: Vec<T>,
    /// The release must have none of these.
    #[serde(default = "Vec::new")]
    #[schema(required = true)]
    pub exclude: Vec<T>,
}

impl<T> Default for Rule<T> {
    fn default() -> Self {
        Self {
            require: Vec::new(),
            prefer: Vec::new(),
            exclude: Vec::new(),
        }
    }
}

/// Decimal megabytes; `0` is no limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct SizeRange {
    pub min_mb: u64,
    pub max_mb: u64,
}

/// One step of a profile's own sort order, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum SortKey {
    Resolution,
    Source,
    Hdr,
    VideoCodec,
    Audio,
    /// Largest first.
    Size,
    /// Smallest first.
    Smallest,
    Grabs,
    /// Newest first.
    Age,
    /// The preferred release groups first, in the order they are listed.
    Group,
}

/// The release rules of one search profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default, rename_all = "camelCase")]
pub struct Rules {
    pub resolution: Rule<Resolution>,
    pub source: Rule<Source>,
    pub hdr: Rule<Hdr>,
    pub video_codec: Rule<Codec>,
    pub audio: Rule<Audio>,
    /// Group names, compared without case.
    pub group: Rule<String>,
    pub movie_size: SizeRange,
    pub episode_size: SizeRange,
    /// Empty keeps the profile's quality sort.
    pub sort_order: Vec<SortKey>,
    /// Most releases listed per resolution; `0` is no cap.
    pub max_per_resolution: u32,
}

/// What a release name is, for the size limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Movie,
    Episode,
    SeasonPack,
}

static EPISODE: LazyLock<Regex> = LazyLock::new(|| {
    tag(
        r"s[0-9]{1,3}[. _-]?e[0-9]{1,4}(?:[-e][0-9]{1,4})*|[0-9]{1,2}x[0-9]{2}",
        WORD,
    )
});
static SEASON: LazyLock<Regex> =
    LazyLock::new(|| tag(r"s[0-9]{1,2}|season[. _-]?[0-9]{1,2}", WORD));

/// ` - 05` before a bracket or the end: absolute numbering. A year in brackets after it
/// means a movie with a number in its name.
static ABSOLUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\s-\s[0-9]{1,3}(?:v[0-9])?(?:\s*[\[(](?![12][0-9]{3}[\])])|\.(?:mkv|mp4|avi)$|$)",
    )
    .expect("valid regex literal")
});

impl Kind {
    /// Read from the name, for lists that do not say what was asked for.
    #[must_use]
    pub fn of_name(name: &str) -> Self {
        if EPISODE.is_match(name).unwrap_or(false) || ABSOLUTE.is_match(name).unwrap_or(false) {
            Self::Episode
        } else if SEASON.is_match(name).unwrap_or(false) {
            Self::SeasonPack
        } else {
            Self::Movie
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub enum Field {
    Resolution,
    Source,
    Hdr,
    VideoCodec,
    Audio,
    Group,
}

/// Why a profile left a release out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "rule", rename_all = "camelCase")]
pub enum Rejection {
    Excluded { field: Field, value: String },
    NotRequired { field: Field },
    TooSmall,
    TooLarge,
    OverLimit,
}

/// The list [`Rules::apply`] kept, and what it left out with the reason.
#[derive(Debug, Clone)]
pub struct Arranged<T> {
    pub kept: Vec<T>,
    pub left_out: Vec<(T, Rejection)>,
}

/// The serialized name of a rule value.
fn name_of<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => String::new(),
    }
}

fn check<T: PartialEq + Serialize>(rule: &Rule<T>, has: &[T], field: Field) -> Option<Rejection> {
    if let Some(value) = rule.exclude.iter().find(|v| has.contains(v)) {
        return Some(Rejection::Excluded {
            field,
            value: name_of(value),
        });
    }
    (!rule.require.is_empty() && !rule.require.iter().any(|v| has.contains(v)))
        .then_some(Rejection::NotRequired { field })
}

fn preferred<T: PartialEq>(rule: &Rule<T>, has: &[T]) -> bool {
    rule.prefer.iter().any(|v| has.contains(v))
}

fn lower(rule: &Rule<String>) -> Rule<String> {
    let lower = |v: &[String]| v.iter().map(|g| g.trim().to_lowercase()).collect();
    Rule {
        require: lower(&rule.require),
        prefer: lower(&rule.prefer),
        exclude: lower(&rule.exclude),
    }
}

fn opt<T: Clone>(value: Option<&T>) -> Vec<T> {
    value.cloned().into_iter().collect()
}

impl Rules {
    fn judge(&self, a: &Attributes, size: i64, kind: Kind) -> Option<Rejection> {
        let by_name = check(&self.resolution, &[a.resolution], Field::Resolution)
            .or_else(|| check(&self.source, &opt(a.source.as_ref()), Field::Source))
            .or_else(|| check(&self.hdr, &a.hdr, Field::Hdr))
            .or_else(|| check(&self.video_codec, &opt(a.codec.as_ref()), Field::VideoCodec))
            .or_else(|| check(&self.audio, &a.audio, Field::Audio))
            .or_else(|| check(&lower(&self.group), &opt(a.group.as_ref()), Field::Group));
        if by_name.is_some() {
            return by_name;
        }
        let range = match kind {
            Kind::Movie => self.movie_size,
            Kind::Episode => self.episode_size,
            Kind::SeasonPack => return None,
        };
        let size = u64::try_from(size).ok().filter(|s| *s > 0)?;
        if size < range.min_mb.saturating_mul(1_000_000) {
            Some(Rejection::TooSmall)
        } else if range.max_mb > 0 && size > range.max_mb.saturating_mul(1_000_000) {
            Some(Rejection::TooLarge)
        } else {
            None
        }
    }

    /// Why the profile leaves this release out, if it does.
    #[must_use]
    pub fn rejects(&self, name: &str, size: i64, kind: Kind) -> Option<Rejection> {
        self.judge(&Attributes::parse(name), size, kind)
    }

    /// Whether the rules change the order of a list.
    #[must_use]
    pub fn orders(&self) -> bool {
        let prefers = [
            !self.resolution.prefer.is_empty(),
            !self.source.prefer.is_empty(),
            !self.hdr.prefer.is_empty(),
            !self.video_codec.prefer.is_empty(),
            !self.audio.prefer.is_empty(),
            !self.group.prefer.is_empty(),
        ];
        !self.sort_order.is_empty() || prefers.contains(&true)
    }

    /// Sort value of one release: smaller comes first.
    fn order_key(&self, a: &Attributes, size: i64, posted: i64, grabs: i32) -> Vec<i64> {
        let matches = [
            preferred(&self.resolution, &[a.resolution]),
            preferred(&self.source, &opt(a.source.as_ref())),
            preferred(&self.hdr, &a.hdr),
            preferred(&self.video_codec, &opt(a.codec.as_ref())),
            preferred(&self.audio, &a.audio),
            preferred(&lower(&self.group), &opt(a.group.as_ref())),
        ];
        let mut key = vec![-i64::try_from(matches.iter().filter(|m| **m).count()).unwrap_or(0)];
        // The enums are declared best first, so their position is the rank.
        key.extend(self.sort_order.iter().map(|step| {
            match step {
                SortKey::Resolution => a.resolution as i64,
                SortKey::Source => a.source.map_or(i64::MAX, |v| v as i64),
                SortKey::Hdr => a.hdr.first().map_or(i64::MAX, |v| *v as i64),
                SortKey::VideoCodec => a.codec.map_or(i64::MAX, |v| v as i64),
                SortKey::Audio => a.audio.first().map_or(i64::MAX, |v| *v as i64),
                SortKey::Size => size.saturating_neg(),
                SortKey::Smallest => {
                    if size > 0 {
                        size
                    } else {
                        i64::MAX
                    }
                }
                SortKey::Grabs => -i64::from(grabs),
                SortKey::Age => posted.saturating_neg(),
                SortKey::Group => a
                    .group
                    .as_deref()
                    .and_then(|g| {
                        self.group
                            .prefer
                            .iter()
                            .position(|p| p.trim().eq_ignore_ascii_case(g))
                    })
                    .and_then(|at| i64::try_from(at).ok())
                    .unwrap_or(i64::MAX),
            }
        }));
        key
    }

    /// How many of `items` [`Self::apply`] would keep.
    pub fn count_kept<T>(
        &self,
        items: impl IntoIterator<Item = T>,
        name: impl Fn(&T) -> &str,
        size: impl Fn(&T) -> i64,
        kind: impl Fn(&T) -> Kind,
    ) -> usize {
        let mut per_resolution: HashMap<Resolution, u32> = HashMap::new();
        items
            .into_iter()
            .filter(|item| {
                let attributes = Attributes::parse(name(item));
                if self.judge(&attributes, size(item), kind(item)).is_some() {
                    return false;
                }
                let count = per_resolution.entry(attributes.resolution).or_default();
                *count += 1;
                self.max_per_resolution == 0 || *count <= self.max_per_resolution
            })
            .count()
    }

    /// Filters, orders and caps `items`. `tier` ranks above every rule (the preferred
    /// audio language); items the rules do not tell apart keep their incoming order.
    #[expect(
        clippy::too_many_arguments,
        reason = "one accessor per sort key, like sorter::sort"
    )]
    pub fn apply<T>(
        &self,
        items: Vec<T>,
        name: impl Fn(&T) -> &str,
        size: impl Fn(&T) -> i64,
        posted: impl Fn(&T) -> Option<jiff::Timestamp>,
        tier: impl Fn(&T) -> usize,
        grabs: impl Fn(&T) -> i32,
        kind: impl Fn(&T) -> Kind,
    ) -> Arranged<T> {
        let mut left_out = Vec::new();
        let mut kept = Vec::new();
        for item in items {
            let attributes = Attributes::parse(name(&item));
            match self.judge(&attributes, size(&item), kind(&item)) {
                Some(why) => left_out.push((item, why)),
                None => kept.push((attributes, item)),
            }
        }
        if self.orders() {
            kept.sort_by_cached_key(|(a, item)| {
                let posted = posted(item).map_or(i64::MIN, jiff::Timestamp::as_second);
                (
                    tier(item),
                    self.order_key(a, size(item), posted, grabs(item)),
                )
            });
        }
        let mut per_resolution: HashMap<Resolution, u32> = HashMap::new();
        let mut capped = Vec::with_capacity(kept.len());
        for (attributes, item) in kept {
            let count = per_resolution.entry(attributes.resolution).or_default();
            *count += 1;
            if self.max_per_resolution > 0 && *count > self.max_per_resolution {
                left_out.push((item, Rejection::OverLimit));
            } else {
                capped.push(item);
            }
        }
        Arranged {
            kept: capped,
            left_out,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(json: &str) -> Rules {
        serde_json::from_str(json).expect("valid rules")
    }

    const UHD: &str = "Title.2024.2160p.UHD.BluRay.REMUX.DV.HDR10.HEVC.TrueHD.Atmos.7.1-GRP";
    const WEB: &str = "Title.2024.1080p.WEB-DL.DDP5.1.H.264-other";
    const PLAIN: &str = "Title 2024";

    #[test]
    fn a_name_states_its_attributes() {
        let a = Attributes::parse(UHD);
        assert_eq!(a.resolution, Resolution::R2160);
        assert_eq!(a.source, Some(Source::Remux));
        assert_eq!(a.hdr, [Hdr::DolbyVision, Hdr::Hdr10]);
        assert_eq!(a.codec, Some(Codec::Hevc));
        assert_eq!(a.audio, [Audio::Atmos, Audio::TrueHd]);
        assert_eq!(a.group.as_deref(), Some("grp"));

        let a = Attributes::parse(WEB);
        assert_eq!(a.resolution, Resolution::R1080);
        assert_eq!(a.source, Some(Source::WebDl));
        assert_eq!(a.hdr, [Hdr::Sdr]);
        assert_eq!(a.codec, Some(Codec::Avc));
        assert_eq!(a.audio, [Audio::Ddp]);
        assert_eq!(a.group.as_deref(), Some("other"));

        let a = Attributes::parse(PLAIN);
        assert_eq!(a.resolution, Resolution::Unknown);
        assert_eq!((a.source, a.codec, a.group), (None, None, None));
        assert_eq!(a.audio, [] as [Audio; 0]);
    }

    #[test]
    fn a_source_suffix_is_not_a_group_and_extensions_are_dropped() {
        assert_eq!(Attributes::parse("Title.2024.1080p.WEB-DL").group, None);
        assert_eq!(Attributes::parse("Title.2024.DTS-HD").group, None);
        assert_eq!(
            Attributes::parse("Title.2024.720p.x265-Grp.mkv")
                .group
                .as_deref(),
            Some("grp")
        );
        assert_eq!(
            Attributes::parse("[Grp] Title - 05 (1080p)")
                .group
                .as_deref(),
            Some("grp")
        );
        assert_eq!(
            Attributes::parse("Title.2024.DTS-HD.MA-Grp").audio,
            [Audio::DtsHd]
        );
        assert_eq!(Attributes::parse("Title.2024.HDR10+").hdr, [Hdr::Hdr10Plus]);
    }

    #[test]
    fn unset_rules_keep_everything() {
        let r = Rules::default();
        for name in [UHD, WEB, PLAIN] {
            assert_eq!(r.rejects(name, 0, Kind::Movie), None);
        }
        assert!(!r.orders());
    }

    #[test]
    fn exclude_and_require_reject_with_a_reason() {
        let r = rules(r#"{"hdr":{"exclude":["dv"]},"videoCodec":{"require":["hevc","av1"]}}"#);
        assert_eq!(
            r.rejects(UHD, 0, Kind::Movie),
            Some(Rejection::Excluded {
                field: Field::Hdr,
                value: "dv".into()
            })
        );
        assert_eq!(
            r.rejects(WEB, 0, Kind::Movie),
            Some(Rejection::NotRequired {
                field: Field::VideoCodec
            })
        );
        // A name that does not state the codec cannot meet a requirement.
        assert!(r.rejects(PLAIN, 0, Kind::Movie).is_some());

        let r = rules(r#"{"group":{"exclude":["OTHER"]}}"#);
        assert!(r.rejects(WEB, 0, Kind::Movie).is_some());
        assert_eq!(r.rejects(UHD, 0, Kind::Movie), None);
    }

    #[test]
    fn size_ranges_are_decimal_and_separate_for_movies_and_episodes() {
        let r = rules(r#"{"movieSize":{"minMb":2000},"episodeSize":{"maxMb":1000}}"#);
        assert_eq!(
            r.rejects(WEB, 1_999_999_999, Kind::Movie),
            Some(Rejection::TooSmall)
        );
        assert_eq!(r.rejects(WEB, 2_000_000_000, Kind::Movie), None);
        assert_eq!(
            r.rejects(WEB, 1_000_000_001, Kind::Episode),
            Some(Rejection::TooLarge)
        );
        assert_eq!(r.rejects(WEB, 1_000_000_000, Kind::Episode), None);
        // A season pack is neither, and an indexer that gave no size is not judged.
        assert_eq!(r.rejects(WEB, 50_000_000_000, Kind::SeasonPack), None);
        assert_eq!(r.rejects(WEB, 0, Kind::Movie), None);
    }

    #[test]
    fn the_kind_of_a_name() {
        assert_eq!(Kind::of_name("Show.S01E02.1080p"), Kind::Episode);
        assert_eq!(Kind::of_name("Show.1x02"), Kind::Episode);
        assert_eq!(Kind::of_name("Show.S01.1080p"), Kind::SeasonPack);
        assert_eq!(Kind::of_name("Show Season 2"), Kind::SeasonPack);
        assert_eq!(Kind::of_name(WEB), Kind::Movie);
    }

    fn arranged(r: &Rules, items: &[(&str, i64)]) -> (Vec<String>, Vec<Rejection>) {
        let out = r.apply(
            items.to_vec(),
            |i| i.0,
            |i| i.1,
            |_| None,
            |_| 0,
            |_| 0,
            |_| Kind::Movie,
        );
        (
            out.kept.iter().map(|i| i.0.to_owned()).collect(),
            out.left_out.into_iter().map(|(_, why)| why).collect(),
        )
    }

    #[test]
    fn preferred_releases_move_up_and_keep_their_order_otherwise() {
        let r = rules(r#"{"source":{"prefer":["webdl"]}}"#);
        let (kept, _) = arranged(&r, &[(UHD, 0), (PLAIN, 0), (WEB, 0)]);
        assert_eq!(kept, [WEB, UHD, PLAIN]);
    }

    #[test]
    fn a_sort_order_replaces_the_incoming_order_key_by_key() {
        let r = rules(r#"{"sortOrder":["resolution","smallest"]}"#);
        let small = "Other.2024.1080p.WEB-DL-a";
        let (kept, _) = arranged(&r, &[(WEB, 9), (PLAIN, 1), (small, 3), (UHD, 20)]);
        assert_eq!(kept, [UHD, small, WEB, PLAIN]);
    }

    #[test]
    fn the_cap_counts_per_resolution_after_ordering() {
        let r = rules(r#"{"maxPerResolution":1,"sortOrder":["size"]}"#);
        let other = "Other.2024.1080p.WEB-DL-a";
        let (kept, why) = arranged(&r, &[(WEB, 1), (other, 2), (UHD, 3)]);
        assert_eq!(kept, [UHD, other]);
        assert_eq!(why, [Rejection::OverLimit]);
    }

    #[test]
    fn language_stays_ahead_of_the_rules() {
        let r = rules(r#"{"sortOrder":["resolution"]}"#);
        let out = r.apply(
            vec![(UHD, 1), (WEB, 0)],
            |i| i.0,
            |_| 0,
            |_| None,
            |i| i.1,
            |_| 0,
            |_| Kind::Movie,
        );
        assert_eq!(out.kept, [(WEB, 0), (UHD, 1)]);
    }

    #[test]
    fn absolute_numbering_is_one_episode() {
        for name in [
            "[Grp] Title - 05 (1080p).mkv",
            "Title - 112v2 [720p]",
            "Title - 7",
        ] {
            assert_eq!(Kind::of_name(name), Kind::Episode, "{name}");
        }
        for name in [
            "Title 2024 1080p",
            "Title - 1922 (2017) 1080p",
            "Title - 2 Words",
        ] {
            assert_eq!(Kind::of_name(name), Kind::Movie, "{name}");
        }
    }

    #[test]
    fn release_groups_sort_in_the_order_they_are_preferred() {
        let r = rules(r#"{"group":{"prefer":["second","first"]},"sortOrder":["group"]}"#);
        let out = r.apply(
            vec![
                "Title.1080p-other",
                "Title.1080p-first",
                "Title.1080p-second",
            ],
            |n| *n,
            |_| 0,
            |_| None,
            |_| 0,
            |_| 0,
            |_| Kind::Movie,
        );
        assert_eq!(
            out.kept,
            [
                "Title.1080p-second",
                "Title.1080p-first",
                "Title.1080p-other"
            ]
        );
    }

    #[test]
    fn counting_applies_the_cap_per_resolution() {
        let r = rules(r#"{"maxPerResolution":1,"resolution":{"exclude":["sd"]}}"#);
        let names = ["T.1080p-a", "T.1080p-b", "T.720p-c", "T.480p-d"];
        let kept = r.count_kept(names, |n| *n, |_| 0, |_| Kind::Movie);
        assert_eq!(kept, 2);
    }
}
