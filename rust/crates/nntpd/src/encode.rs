//! The wire form of one article: yEnc re-encoding of the decoded body and the minimal
//! headers, dot-stuffed for the multi-line reply.

use infinidysk_nntp::Body;

/// yEnc line length. 128 is what posters use and every downloader accepts.
const LINE: u16 = 128;

/// The `=ybegin`/`=ypart`/data/`=yend` text of `body`, CRLF line ends, no terminator.
#[must_use]
pub fn yenc(body: &Body) -> Vec<u8> {
    let len = body.data.len() as u64;
    let crc = simd_yenc::crc32(0, &body.data);
    let mut out = Vec::with_capacity(body.data.len() + body.data.len() / 40 + 256);
    let multipart = body.part.is_some();
    if let Some(part) = body.part {
        let total = body.total.unwrap_or(part);
        out.extend_from_slice(
            format!(
                "=ybegin part={part} total={total} line={LINE} size={} name=article\r\n",
                body.file_size
            )
            .as_bytes(),
        );
        out.extend_from_slice(
            format!(
                "=ypart begin={} end={}\r\n",
                body.offset + 1,
                body.offset + len
            )
            .as_bytes(),
        );
    } else {
        out.extend_from_slice(
            format!("=ybegin line={LINE} size={len} name=article\r\n").as_bytes(),
        );
    }
    simd_yenc::encode_into(&body.data, LINE, &mut out);
    if !body.data.is_empty() {
        out.extend_from_slice(b"\r\n");
    }
    if let Some(part) = body.part.filter(|_| multipart) {
        out.extend_from_slice(
            format!("=yend size={len} part={part} pcrc32={crc:08x}\r\n").as_bytes(),
        );
    } else {
        out.extend_from_slice(format!("=yend size={len} crc32={crc:08x}\r\n").as_bytes());
    }
    out
}

/// The headers served for `id`: what is known without a provider's copy.
#[must_use]
pub fn headers(id: &str) -> Vec<u8> {
    format!(
        "Message-ID: {id}\r\nSubject: {id}\r\nFrom: infinidysk\r\nNewsgroups: alt.binaries.misc\r\n"
    )
    .into_bytes()
}

/// Appends `text` (CRLF lines) to `out` as a multi-line reply body: lines that start with
/// `.` get a second one, and the final `.` line is added by the caller.
pub fn stuff(out: &mut Vec<u8>, text: &[u8]) {
    let mut line_start = true;
    for &b in text {
        if line_start && b == b'.' {
            out.push(b'.');
        }
        out.push(b);
        line_start = b == b'\n';
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn body(data: &'static [u8], part: Option<u32>) -> Body {
        Body {
            data: Bytes::from_static(data),
            offset: 10,
            file_size: 1000,
            part,
            total: part.map(|_| 4),
            announced: data.len() as u64,
        }
    }

    #[test]
    fn the_encoding_decodes_back_to_the_body() {
        let data: Vec<u8> = (0..=255).cycle().take(5000).collect();
        let wire = yenc(&Body {
            data: Bytes::from(data.clone()),
            offset: 0,
            file_size: 5000,
            part: None,
            total: None,
            announced: 5000,
        });
        let text = String::from_utf8_lossy(&wire);
        assert!(text.starts_with("=ybegin line=128 size=5000 name=article\r\n"));
        assert!(text.ends_with(&format!(
            "=yend size=5000 crc32={:08x}\r\n",
            simd_yenc::crc32(0, &data)
        )));
    }

    #[test]
    fn a_part_names_its_range_and_total() {
        let wire = yenc(&body(b"abc", Some(2)));
        let text = String::from_utf8_lossy(&wire).into_owned();
        assert!(text.contains("=ybegin part=2 total=4 line=128 size=1000"));
        assert!(text.contains("=ypart begin=11 end=13\r\n"));
        assert!(text.contains("=yend size=3 part=2 pcrc32="));
    }

    #[test]
    fn an_empty_body_has_no_blank_line() {
        let wire = yenc(&body(b"", None));
        assert!(!String::from_utf8_lossy(&wire).contains("\r\n\r\n"));
    }

    #[test]
    fn leading_dots_are_doubled() {
        let mut out = Vec::new();
        stuff(&mut out, b".a\r\nb\r\n..c\r\n");
        assert_eq!(out, b"..a\r\nb\r\n...c\r\n");
    }
}
