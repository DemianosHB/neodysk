//! What the media analysis of a library file says about it, for the stream list (#1384).
//! Reads the `MediaInfo` JSON a probe keeps in `media_probes.info`; no provider or indexer
//! is asked.

use serde::Deserialize;

use infinidysk_search::language;

#[derive(Deserialize)]
struct Info {
    duration_ms: Option<u64>,
    #[serde(default)]
    streams: Vec<Track>,
}

#[derive(Deserialize)]
struct Track {
    kind: String,
    #[serde(default)]
    codec: String,
    profile: Option<String>,
    hdr: Option<String>,
    channels: Option<u32>,
    language: Option<String>,
    title: Option<String>,
    #[serde(default)]
    default: bool,
}

impl Track {
    fn is_commentary(&self) -> bool {
        self.title
            .as_deref()
            .is_some_and(|t| t.to_ascii_lowercase().contains("commentary"))
    }
}

/// The analysis of the file a stream list entry plays.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Analyzed {
    /// Languages of the audio tracks; `None` when no track names one.
    pub audio: Option<Vec<String>>,
    /// Languages of the embedded subtitle tracks and sidecar files; empty when the file has
    /// none, `None` when it has some and none of them names a language.
    pub subtitles: Option<Vec<String>>,
    pub duration_secs: Option<u64>,
    /// Video codec, HDR and the main audio track, e.g. `HEVC · HDR · EAC3 5.1`.
    pub summary: Option<String>,
}

impl Analyzed {
    /// `sidecars` are the language codes of the subtitle files beside the video.
    pub(crate) fn parse(info_json: &str, sidecars: &[String]) -> serde_json::Result<Self> {
        let info: Info = serde_json::from_str(info_json)?;
        let of_kind = |kind: &'static str| info.streams.iter().filter(move |t| t.kind == kind);
        let audio = languages(
            of_kind("audio")
                .filter(|t| !t.is_commentary())
                .filter_map(|t| t.language.as_deref()),
        );
        let subtitle_tags = of_kind("subtitle")
            .filter_map(|t| t.language.as_deref())
            .chain(sidecars.iter().map(String::as_str));
        let subtitles = languages(subtitle_tags);
        let has_subtitles = of_kind("subtitle").next().is_some() || !sidecars.is_empty();
        let main_audio = of_kind("audio")
            .filter(|t| !t.is_commentary())
            .min_by_key(|t| !t.default);
        let summary: Vec<String> = [
            of_kind("video").next().map(codec_label),
            of_kind("video")
                .find_map(|v| v.hdr.as_deref())
                .map(|h| if h == "hlg" { "HLG" } else { "HDR" }.to_owned()),
            main_audio.map(|a| match a.channels {
                Some(n) => format!("{} {}", codec_label(a), channel_label(n)),
                None => codec_label(a),
            }),
        ]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
        Ok(Self {
            audio: (!audio.is_empty()).then_some(audio),
            subtitles: (!subtitles.is_empty() || !has_subtitles).then_some(subtitles),
            duration_secs: info.duration_ms.map(|ms| ms / 1000).filter(|s| *s > 0),
            summary: (!summary.is_empty()).then(|| summary.join(" · ")),
        })
    }
}

/// The stream list's language codes for the tags of some tracks, sorted; `und` is unknown.
fn languages<'a>(tags: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = tags
        .flat_map(|tag| language::parse_languages(Some(tag)))
        .filter(|code| !matches!(code.as_str(), "und" | "unk" | "mul" | "zxx" | "mis"))
        .collect();
    out.sort();
    out.dedup();
    out
}

fn codec_label(track: &Track) -> String {
    let profile = track.profile.as_deref().unwrap_or_default();
    match track.codec.as_str() {
        "h264" => "H.264".to_owned(),
        "mpeg2video" => "MPEG-2".to_owned(),
        "vc1" => "VC-1".to_owned(),
        "dts" if profile.starts_with("DTS") => profile.to_owned(),
        other => other.to_ascii_uppercase(),
    }
}

fn channel_label(channels: u32) -> String {
    match channels {
        1 => "1.0".to_owned(),
        2 => "2.0".to_owned(),
        6 => "5.1".to_owned(),
        8 => "7.1".to_owned(),
        n => format!("{n}ch"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_languages_are_not_stated_as_none() {
        let json = r#"{"v":1,"streams":[
            {"kind":"audio","codec":"dts","profile":"DTS-HD MA","channels":8,"language":"und"},
            {"kind":"subtitle","codec":"subrip"}
        ]}"#;
        let found = Analyzed::parse(json, &[]).unwrap();
        assert_eq!(found.audio, None);
        assert_eq!(found.subtitles, None);
        assert_eq!(found.duration_secs, None);
        assert_eq!(found.summary.as_deref(), Some("DTS-HD MA 7.1"));
    }

    #[test]
    fn no_subtitle_track_means_none_and_sidecars_count() {
        let json = r#"{"v":1,"streams":[{"kind":"video","codec":"h264"}]}"#;
        assert_eq!(
            Analyzed::parse(json, &[]).unwrap().subtitles,
            Some(Vec::new())
        );
        assert_eq!(
            Analyzed::parse(json, &["de".to_owned()]).unwrap().subtitles,
            Some(vec!["de".to_owned()])
        );
        // A subtitle file without a language is there, but its language is unknown.
        assert_eq!(
            Analyzed::parse(json, &["und".to_owned()])
                .unwrap()
                .subtitles,
            None
        );
        assert!(Analyzed::parse("not json", &[]).is_err());
    }
}
