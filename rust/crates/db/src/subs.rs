//! Subtitle streams of a stored media analysis: the `MediaInfo` JSON a probe keeps in
//! `media_probes.info`, read back for the tracks a file serves (see `core::subs`).

use infinidysk_core::subs::SubStream;

/// The subtitle streams of a stored `MediaInfo` JSON, in stream order; empty when the
/// file was not analyzed or has no subtitle streams.
#[must_use]
pub fn subtitle_streams(info_json: &str) -> Vec<SubStream> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(info_json) else {
        return Vec::new();
    };
    let Some(streams) = value.get("streams").and_then(|s| s.as_array()) else {
        return Vec::new();
    };
    let text =
        |s: &serde_json::Value, key: &str| s.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    streams
        .iter()
        .filter(|s| text(s, "kind").as_deref() == Some("subtitle"))
        .enumerate()
        .map(|(ordinal, s)| SubStream {
            ordinal,
            codec: text(s, "codec").unwrap_or_default(),
            language: text(s, "language"),
            title: text(s, "title"),
            forced: s
                .get("forced")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_subtitle_streams_from_analysis_json() {
        let json = r#"{"v":1,"container":"matroska,webm","streams":[
            {"kind":"video","codec":"avc"},
            {"kind":"audio","codec":"aac","language":"deu"},
            {"kind":"subtitle","codec":"subrip","language":"deu","title":"German","forced":false,"default":true},
            {"kind":"subtitle","codec":"ass","language":"eng","title":"English SDH","forced":false,"default":false}
        ]}"#;
        let subs = subtitle_streams(json);
        assert_eq!(subs.len(), 2);
        assert_eq!(subs[0].ordinal, 0);
        assert_eq!(subs[0].codec, "subrip");
        assert_eq!(subs[0].language.as_deref(), Some("deu"));
        assert_eq!(subs[1].title.as_deref(), Some("English SDH"));
        assert_eq!(subtitle_streams("not json"), Vec::new());
        assert_eq!(subtitle_streams(r#"{"v":1,"streams":[]}"#), Vec::new());
    }
}
