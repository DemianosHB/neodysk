//! The media server's sidecar for a STRM (`infinidysk-lab:docs/strm-support-proposal.md` §4.2):
//! what an analysis found, as the `.nfo` Kodi reads beside a file. Jellyfin and Emby probe a
//! `.strm` themselves and take nothing from it; Kodi shows the streams from here.

use std::fmt::Write as _;

use infinidysk_profiles::filename;

use crate::probe::MediaInfo;

/// The `.nfo` document for the video `name`, as Kodi's scraper writes it.
#[must_use]
pub fn document(name: &str, info: &MediaInfo) -> String {
    // An episode without episode numbers still reads as one; a film never parses as either.
    let episode = filename::parse_episode(Some(name)).is_some();
    let (open, close) = if episode {
        ("<episodedetails>", "</episodedetails>")
    } else {
        ("<movie>", "</movie>")
    };
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n");
    let _ = writeln!(xml, "{open}");
    if let Some(minutes) = info.duration_ms.map(|ms| ms / 60_000).filter(|m| *m > 0) {
        let _ = writeln!(xml, "  <runtime>{minutes}</runtime>");
    }
    xml.push_str("  <fileinfo>\n    <streamdetails>\n");
    if let Some(video) = info.streams.iter().find(|s| s.kind == "video") {
        xml.push_str("      <video>\n");
        field(&mut xml, "codec", Some(video.codec.as_str()));
        field(
            &mut xml,
            "width",
            video.width.map(|w| w.to_string()).as_deref(),
        );
        field(
            &mut xml,
            "height",
            video.height.map(|h| h.to_string()).as_deref(),
        );
        field(
            &mut xml,
            "durationinseconds",
            info.duration_ms
                .map(|ms| (ms / 1000).to_string())
                .as_deref(),
        );
        xml.push_str("      </video>\n");
    }
    for audio in info.streams.iter().filter(|s| s.kind == "audio") {
        xml.push_str("      <audio>\n");
        field(&mut xml, "codec", Some(audio.codec.as_str()));
        field(&mut xml, "language", audio.language.as_deref());
        field(
            &mut xml,
            "channels",
            audio.channels.map(|c| c.to_string()).as_deref(),
        );
        xml.push_str("      </audio>\n");
    }
    for subtitle in info.streams.iter().filter(|s| s.kind == "subtitle") {
        let Some(language) = subtitle.language.as_deref() else {
            continue;
        };
        xml.push_str("      <subtitle>\n");
        field(&mut xml, "language", Some(language));
        xml.push_str("      </subtitle>\n");
    }
    xml.push_str("    </streamdetails>\n  </fileinfo>\n");
    let _ = writeln!(xml, "{close}");
    xml
}

/// `<name>value</name>` indented for a stream block; empty values are left out.
fn field(xml: &mut String, name: &str, value: Option<&str>) {
    let Some(value) = value.filter(|v| !v.trim().is_empty()) else {
        return;
    };
    let _ = writeln!(xml, "        <{name}>{}</{name}>", escaped(value));
}

/// `value` with the characters XML reserves, so a codec or language cannot break the file.
fn escaped(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // Panics are the assertions.

    use super::*;
    use crate::probe::MediaStream;

    fn info() -> MediaInfo {
        MediaInfo {
            v: 1,
            container: "matroska,webm".to_owned(),
            duration_ms: Some(5_700_400),
            bps: Some(4_000_000),
            streams: vec![
                MediaStream {
                    kind: "video".to_owned(),
                    codec: "h264".to_owned(),
                    profile: Some("High".to_owned()),
                    width: Some(1920),
                    height: Some(1080),
                    frame_rate: Some(23.976),
                    hdr: None,
                    channels: None,
                    channel_layout: None,
                    sample_rate: None,
                    bps: Some(3_600_000),
                    language: None,
                    title: None,
                    default: true,
                    forced: false,
                },
                MediaStream {
                    kind: "audio".to_owned(),
                    codec: "aac".to_owned(),
                    profile: None,
                    width: None,
                    height: None,
                    frame_rate: None,
                    hdr: None,
                    channels: Some(2),
                    channel_layout: Some("stereo".to_owned()),
                    sample_rate: Some(48_000),
                    bps: Some(192_000),
                    language: Some("eng".to_owned()),
                    title: None,
                    default: true,
                    forced: false,
                },
                MediaStream {
                    kind: "subtitle".to_owned(),
                    codec: "subrip".to_owned(),
                    profile: None,
                    width: None,
                    height: None,
                    frame_rate: None,
                    hdr: None,
                    channels: None,
                    channel_layout: None,
                    sample_rate: None,
                    bps: None,
                    language: Some("ger".to_owned()),
                    title: None,
                    default: false,
                    forced: false,
                },
            ],
        }
    }

    #[test]
    fn a_film_gets_the_movie_document_with_its_streams() {
        let xml = document("Some.Film.2019.1080p.mkv", &info());
        assert!(xml.starts_with(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<movie>\n"
        ));
        assert!(xml.contains("  <runtime>95</runtime>\n"), "{xml}");
        assert!(xml.contains("        <codec>h264</codec>\n"), "{xml}");
        assert!(xml.contains("        <width>1920</width>\n"), "{xml}");
        assert!(
            xml.contains("        <durationinseconds>5700</durationinseconds>\n"),
            "{xml}"
        );
        assert!(xml.contains("        <language>eng</language>\n"), "{xml}");
        assert!(xml.contains("        <channels>2</channels>\n"), "{xml}");
        assert!(xml.contains("        <language>ger</language>\n"), "{xml}");
        assert!(xml.ends_with("</movie>\n"), "{xml}");
        assert!(!xml.contains("<episodedetails>"), "{xml}");
    }

    #[test]
    fn an_episode_gets_the_episode_document() {
        let xml = document("Some.Show.S02E07.1080p.mkv", &info());
        assert!(xml.contains("<episodedetails>\n"), "{xml}");
        assert!(xml.ends_with("</episodedetails>\n"), "{xml}");
        assert!(!xml.contains("<movie>"), "{xml}");
    }

    #[test]
    fn what_ffprobe_left_out_stays_out() {
        let quiet = MediaInfo {
            duration_ms: None,
            streams: Vec::new(),
            ..info()
        };
        let xml = document("Some.Film.mkv", &quiet);
        assert!(!xml.contains("<runtime>"), "{xml}");
        assert!(!xml.contains("<video>"), "{xml}");
        assert!(!xml.contains("<audio>"), "{xml}");
        assert!(xml.contains("<streamdetails>\n"), "{xml}");
        assert!(xml.ends_with("</movie>\n"), "{xml}");
    }

    #[test]
    fn stream_values_cannot_break_the_document() {
        let hostile = MediaInfo {
            streams: vec![MediaStream {
                codec: "a&b<c>\"d\"".to_owned(),
                language: Some("e'f".to_owned()),
                ..info().streams[1].clone()
            }],
            ..info()
        };
        let xml = document("Some.Film.mkv", &hostile);
        assert!(
            xml.contains("<codec>a&amp;b&lt;c&gt;&quot;d&quot;</codec>"),
            "{xml}"
        );
        assert!(xml.contains("<language>e&apos;f</language>"), "{xml}");
    }
}
