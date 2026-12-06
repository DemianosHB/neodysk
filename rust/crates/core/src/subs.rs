//! Subtitle tracks of a media file and the virtual file names they are served under:
//! `<stem>.<lang>[.forced][.sdh].<ext>` next to the video, Plex-style.

/// Sidecar subtitle extensions that are separate NZB members.
pub const SIDECAR_EXTS: &[&str] = &["srt", "ass", "ssa", "vtt"];

/// Whether a file name is a sidecar subtitle.
#[must_use]
pub fn is_subtitle(name: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| SIDECAR_EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext)))
}

/// One subtitle stream of a stored media analysis (ffprobe `MediaInfo` JSON), in stream
/// order. Only the fields subtitle serving needs are read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubStream {
    /// Ordinal among the file's subtitle streams, matching the `TrackEntry` order of a
    /// Matroska file.
    pub ordinal: usize,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub forced: bool,
}

/// The file extension a subtitle codec is served as, `None` for codecs that are not
/// servable text (PGS, DVB, …).
#[must_use]
pub fn codec_ext(codec: &str) -> Option<&'static str> {
    match codec.to_ascii_lowercase().as_str() {
        "subrip" | "srt" | "text" => Some("srt"),
        "ass" | "ssa" => Some("ass"),
        "webvtt" => Some("vtt"),
        _ => None,
    }
}

/// Two-letter language code for the common three-letter Matroska/ffprobe codes; anything
/// else passes through lowercased, `und` when unknown.
#[must_use]
pub fn lang2(lang: &str) -> String {
    let l = lang.trim().to_ascii_lowercase();
    let mapped = match l.as_str() {
        "deu" | "ger" => "de",
        "eng" => "en",
        "fra" | "fre" => "fr",
        "spa" => "es",
        "ita" => "it",
        "jpn" => "ja",
        "kor" => "ko",
        "zho" | "chi" => "zh",
        "rus" => "ru",
        "por" => "pt",
        "nld" | "dut" => "nl",
        "swe" => "sv",
        "nor" => "no",
        "dan" => "da",
        "fin" => "fi",
        "pol" => "pl",
        "tur" => "tr",
        "ces" | "cze" => "cs",
        "hun" => "hu",
        "ell" | "gre" => "el",
        "ara" => "ar",
        "heb" => "he",
        "tha" => "th",
        "vie" => "vi",
        "ukr" => "uk",
        _ => l.as_str(),
    };
    if mapped.is_empty() {
        "und".to_owned()
    } else {
        mapped.to_owned()
    }
}

/// Whether a title marks the track as SDH/CC.
#[must_use]
pub fn is_sdh(title: Option<&str>) -> bool {
    title.is_some_and(|t| {
        let t = t.to_ascii_lowercase();
        t.contains("sdh") || t.contains("cc") || t.contains("hoh")
    })
}

/// The virtual file name a subtitle stream is served under next to `stem`:
/// `<stem>.<lang>[.forced][.sdh].<ext>`.
#[must_use]
pub fn virtual_name(stem: &str, stream: &SubStream, ext: &str) -> String {
    let lang = stream
        .language
        .as_deref()
        .map_or_else(|| "und".to_owned(), lang2);
    let mut name = format!("{stem}.{lang}");
    if stream.forced {
        name.push_str(".forced");
    }
    if is_sdh(stream.title.as_deref()) {
        name.push_str(".sdh");
    }
    name.push('.');
    name.push_str(ext);
    name
}

/// The stem of a media file name: the name without its last extension.
#[must_use]
pub fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// Parses a sidecar file name into its language and extension: `Movie.de.srt` →
/// (`de`, `srt`), `Movie.srt` → (`und`, `srt`).
#[must_use]
pub fn parse_sidecar(name: &str) -> Option<(String, &'static str)> {
    let (stem, ext) = name.rsplit_once('.')?;
    let ext = SIDECAR_EXTS
        .iter()
        .copied()
        .find(|e| e.eq_ignore_ascii_case(ext))?;
    let lang = stem
        .rsplit_once('.')
        .map(|(_, last)| last)
        .filter(|t| (2..=3).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_alphabetic()))
        .map_or_else(|| "und".to_owned(), lang2);
    Some((lang, ext))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_virtual_files_plex_style() {
        let stream = SubStream {
            ordinal: 0,
            codec: "subrip".into(),
            language: Some("deu".into()),
            title: None,
            forced: false,
        };
        assert_eq!(virtual_name("Movie", &stream, "srt"), "Movie.de.srt");
        let forced = SubStream {
            forced: true,
            language: Some("eng".into()),
            title: None,
            ..stream.clone()
        };
        assert_eq!(virtual_name("Movie", &forced, "srt"), "Movie.en.forced.srt");
        let sdh = SubStream {
            language: Some("eng".into()),
            title: Some("SDH".into()),
            ..stream
        };
        assert_eq!(virtual_name("Movie", &sdh, "ass"), "Movie.en.sdh.ass");
    }

    #[test]
    fn parses_sidecar_names() {
        assert_eq!(parse_sidecar("Movie.de.srt"), Some(("de".into(), "srt")));
        assert_eq!(parse_sidecar("Movie.srt"), Some(("und".into(), "srt")));
        assert_eq!(parse_sidecar("Movie.deu.ass"), Some(("de".into(), "ass")));
        assert_eq!(parse_sidecar("Movie.mkv"), None);
    }

    #[test]
    fn maps_codecs_to_extensions() {
        assert_eq!(codec_ext("subrip"), Some("srt"));
        assert_eq!(codec_ext("ASS"), Some("ass"));
        assert_eq!(codec_ext("webvtt"), Some("vtt"));
        assert_eq!(codec_ext("hdmv_pgs_subtitle"), None);
    }
}
