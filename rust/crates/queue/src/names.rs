//! What a file name says about a file: archive volume, split part, or plain file.

use infinidysk_core::episode::{EpisodeTag, episode_tag};

/// How a file takes part in an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Par2,
    /// RAR volume; `volume` is the zero-based position its name implies.
    Rar {
        set: String,
        volume: u32,
    },
    /// `.7z` or one of `.7z.001`, `.7z.002`, …
    SevenZip {
        set: String,
        volume: u32,
    },
    /// A single-file `.zip` archive.
    Zip {
        set: String,
    },
    /// Raw byte split of a video, `video.mkv.001`, …
    Split {
        set: String,
        volume: u32,
    },
    Plain,
}

const BLOCKED: &[&str] = &[
    "par2", "nfo", "sfv", "srr", "srs", "exe", "scr", "bat", "cmd", "com", "lnk", "url", "vbs",
    "ps1",
];

fn ext(name: &str) -> Option<(&str, &str)> {
    name.rsplit_once('.')
}

fn digits(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// `.par2`, or the single-number volume naming `file.vol-01.par` (SABnzbd 5.2.0). A bare
/// `.par` extension is not enough.
fn is_par2(stem: &str, ext: &str) -> bool {
    ext == "par2"
        || (ext == "par"
            && stem.rsplit_once(".vol").is_some_and(|(_, rest)| {
                rest.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+')
            }))
}

pub fn classify(name: &str) -> Kind {
    let lower = name.to_ascii_lowercase();
    let Some((stem, ext)) = ext(&lower) else {
        return Kind::Plain;
    };
    if is_par2(stem, ext) {
        return Kind::Par2;
    }
    if ext == "rar" {
        if let Some((set, part)) = stem.rsplit_once(".part")
            && let Some(n) = digits(part)
        {
            return Kind::Rar {
                set: set.to_owned(),
                volume: n.saturating_sub(1),
            };
        }
        return Kind::Rar {
            set: stem.to_owned(),
            volume: 0,
        };
    }
    if let Some(letter @ b'r'..=b'z') = ext.bytes().next()
        && ext.len() == 3
        && let Some(n) = digits(&ext[1..])
    {
        return Kind::Rar {
            set: stem.to_owned(),
            volume: u32::from(letter - b'r') * 100 + n + 1,
        };
    }
    if ext == "7z" {
        return Kind::SevenZip {
            set: lower,
            volume: 0,
        };
    }
    if ext == "zip" {
        return Kind::Zip {
            set: stem.to_owned(),
        };
    }
    if let Some(n) = digits(ext) {
        if stem.rsplit_once('.').is_some_and(|(_, e)| e == "7z") {
            return Kind::SevenZip {
                set: stem.to_owned(),
                volume: n.saturating_sub(1),
            };
        }
        if ext.len() == 3 && is_video(stem) {
            return Kind::Split {
                set: stem.to_owned(),
                volume: n,
            };
        }
    }
    Kind::Plain
}

pub use infinidysk_core::media::is_video;

/// Files never worth importing: PAR2 and release info, unpack leftovers, and programs.
const BLOCKED_GLOBS: &[&str] = &["*.unpack.*", "*unpack.mkv"];

/// Files never worth importing, plus those matching an `extra` glob.
pub fn is_blocked(name: &str, extra: &[String]) -> bool {
    ext(name).is_some_and(|(_, e)| BLOCKED.iter().any(|b| e.eq_ignore_ascii_case(b)))
        || classify(name) == Kind::Par2
        || BLOCKED_GLOBS.iter().any(|g| glob(g, name))
        || extra.iter().any(|g| glob(g, name))
}

/// Whether a file of this name is a subtitle.
pub fn is_subtitle(name: &str) -> bool {
    const SUBTITLES: &[&str] = &["srt", "ass", "ssa", "vtt", "sub", "idx", "sup"];
    ext(name).is_some_and(|(_, e)| SUBTITLES.iter().any(|s| e.eq_ignore_ascii_case(s)))
}

/// Whether the extension of `name` says that the file only comes with media: a subtitle,
/// text, an image, a playlist or checksums.
pub fn is_sidecar(name: &str) -> bool {
    const SIDECARS: &[&str] = &[
        "smi", "lrc", "txt", "log", "rtf", "htm", "html", "xml", "json", "jpg", "jpeg", "png",
        "gif", "bmp", "webp", "tbn", "cue", "m3u", "m3u8", "pls", "md5", "ffp", "accurip",
    ];
    is_subtitle(name)
        || ext(name).is_some_and(|(_, e)| SIDECARS.iter().any(|s| e.eq_ignore_ascii_case(s)))
}

/// Case-insensitive match of `name` against `pattern`, where `*` is any run of characters
/// and `?` one character.
pub fn glob(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (
        pattern.to_lowercase().chars().collect(),
        name.to_lowercase().chars().collect(),
    );
    let (mut pi, mut ni) = (0, 0);
    // Where the last `*` was and how much of `name` it has swallowed.
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ni));
            pi += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp + 1;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// Whether a file stem has `sample` or `proof` as a word of its own.
pub fn is_sample(stem: &str) -> bool {
    stem.split(|c: char| !c.is_alphanumeric())
        .any(|w| w.eq_ignore_ascii_case("sample") || w.eq_ignore_ascii_case("proof"))
}

/// Whether a file stem (no extension) looks like random characters rather than a title,
/// using the same signals as `SABnzbd`'s deobfuscation.
pub fn is_obfuscated(stem: &str) -> bool {
    let hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    if stem.len() == 32 && stem.chars().all(hex) {
        return true;
    }
    if stem.len() >= 40 && stem.chars().all(|c| hex(c) || c == '.') {
        return true;
    }
    if stem.starts_with("abc.xyz") {
        return true;
    }
    let count = |f: fn(&char) -> bool| stem.chars().filter(f).count();
    let digits = count(char::is_ascii_digit);
    let upper = count(|c| c.is_uppercase());
    let lower = count(|c| c.is_lowercase());
    let gaps = count(|c| matches!(c, ' ' | '.' | '_'));
    let titled =
        stem.chars().next().is_some_and(char::is_uppercase) && lower > 2 && upper * 4 <= lower;
    !((upper >= 2 && lower >= 2 && gaps >= 1)
        || gaps >= 3
        || (upper + lower >= 4 && digits >= 4 && gaps >= 1)
        || titled)
}

/// The episode a file stem names in any form that tells the files of a pack apart: the
/// `S01E02` forms of [`episode_tag`], the same with separators (`S01 - E02`, `S01E02-E03`),
/// and `1x02`. Wider than `episode_tag`, which also names the hand-off folders.
pub fn pack_episode(stem: &str) -> Option<EpisodeTag> {
    const SEPARATORS: [char; 4] = [' ', '.', '_', '-'];
    // `S01 - E02` reads as `S01E02` without what separates a number from the next `E`.
    let digit = |c: char| c.is_ascii_digit();
    let mut joined = String::with_capacity(stem.len());
    for part in stem.split_inclusive(SEPARATORS) {
        let number = joined.trim_end_matches(SEPARATORS);
        if number.ends_with(digit)
            && part
                .strip_prefix(['e', 'E'])
                .is_some_and(|rest| rest.starts_with(digit))
        {
            joined.truncate(number.len());
        }
        joined.push_str(part);
    }
    episode_tag(&joined).or_else(|| {
        stem.split(|c: char| !c.is_alphanumeric())
            .find_map(cross_episode)
    })
}

/// The episode of a word such as `1x02` or `1x02v2`. An episode has two or three digits and
/// a season at most two, so `4x3` and `1920x1080` name none.
fn cross_episode(word: &str) -> Option<EpisodeTag> {
    let (season, rest) = word.split_once(['x', 'X'])?;
    let (episode, version) = rest
        .split_once(['v', 'V'])
        .map_or((rest, None), |(episode, version)| (episode, Some(version)));
    if season.len() > 2 || !(2..=3).contains(&episode.len()) {
        return None;
    }
    if let Some(version) = version {
        digits(version)?;
    }
    let episode = digits(episode)?;
    Some(EpisodeTag {
        season: digits(season)?,
        first: episode,
        last: episode,
    })
}

/// Bytes in a path component: 255 less room for ` (n)` and `.rclonelink`.
pub const MAX_NAME: usize = 230;

const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// One path component that is safe on Linux and Windows, or `None` when nothing usable
/// is left.
pub fn sanitize(component: &str) -> Option<String> {
    let clean: String = component
        .chars()
        .map(|c| match c {
            '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\u{FFFE}' | '\u{FFFF}' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    // Cut first: a long padded name can shorten to a reserved stem (`AUX   …   .txt` → `AUX.txt`).
    let mut clean = fit(trim(&clean));
    // Windows ignores trailing spaces in the stem, so `CON   .txt` is `CON` as well.
    let stem = clean.split('.').next().unwrap_or_default().trim_end();
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        // The prefix can push the name past the limit again; the new stem starts with `_`
        // and so can never be reserved.
        clean = fit(&format!("_{clean}"));
    }
    (!clean.is_empty()).then_some(clean)
}

/// Shortens `name` to at most [`MAX_NAME`] bytes on a char boundary, keeping an extension of up
/// to 16 bytes.
fn fit(name: &str) -> String {
    if name.len() <= MAX_NAME {
        return name.to_owned();
    }
    let ext = name
        .rfind('.')
        .map(|at| &name[at..])
        .filter(|ext| ext.len() <= 16)
        .unwrap_or_default();
    let mut cut = MAX_NAME - ext.len();
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{ext}", trim(&name[..cut]))
}

/// Windows drops trailing dots and spaces, so names never end in one.
fn trim(name: &str) -> &str {
    name.trim_start()
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
}

/// The job name SABnzbd derives from an NZB file name: no `.nzb`, no password.
pub fn job_name(file_name: &str) -> String {
    sanitize(split_password(file_name).0).unwrap_or_else(|| "job".to_owned())
}

/// The archive password an NZB file name carries, as `name{{pw}}.nzb` or
/// `name password=pw.nzb`.
pub fn password(file_name: &str) -> Option<&str> {
    split_password(file_name).1
}

/// `file_name` without directories and password.
pub fn without_password(file_name: &str) -> String {
    format!("{}.nzb", password_free_stem(file_name))
}

/// Archive password markers must be checked before discarding any part of a path.
#[must_use]
pub fn has_password_marker(value: &str) -> bool {
    value.contains("{{") || value.contains("}}") || value.to_ascii_lowercase().contains("password=")
}

/// The name of a submitted NZB that may be shown outside the server, `None` when a
/// password marker makes it ambiguous: a separator can fall inside a password, so the
/// last path component may itself be a password fragment.
#[must_use]
pub fn report_name(file_name: &str) -> Option<String> {
    if let Some((parent, _)) = file_name.rsplit_once(['/', '\\'])
        && has_password_marker(parent)
    {
        return None;
    }
    let stem = password_free_stem(file_name);
    if has_password_marker(stem) {
        return None;
    }
    sanitize(stem)
}

fn password_free_stem(file_name: &str) -> &str {
    let mut base = split_password(file_name).0;
    // A name can carry both markers; strip until none parses.
    loop {
        let next = split_password(base).0;
        if next == base {
            return base;
        }
        base = next;
    }
}

/// One compression extension off the end of a name, as SABnzbd reads `a.nzb.gz` as `a.nzb`.
fn strip_compression(name: &str) -> &str {
    for suffix in [".gz", ".bz2"] {
        if name.len() > suffix.len()
            && name
                .get(name.len() - suffix.len()..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
        {
            return &name[..name.len() - suffix.len()];
        }
    }
    name
}

/// The file name an archive member contributes to the queue: its last path segment without
/// one compression extension, sanitized for the file system, with a `{{password}}` marker
/// kept verbatim so the import reads the same password a direct upload of that member would.
pub fn member_file_name(member: &str) -> Option<String> {
    let base = member.rsplit(['/', '\\']).next().unwrap_or(member);
    let base = strip_compression(base);
    let (stem, password) = split_password(base);
    let stem = sanitize(stem)?;
    Some(match password {
        // A stem that already carries a marker of its own cannot take a second one: reading
        // the name back would take the first marker and swallow the rest, so the password
        // goes in the `password=` form, which parses back to the same value.
        Some(password) if stem.contains("{{") => format!("{stem} password={password}.nzb"),
        Some(password) => format!("{stem}{{{{{password}}}}}.nzb"),
        None => format!("{stem}.nzb"),
    })
}

/// The file name without directories, `.nzb` and password, and the password.
fn split_password(file_name: &str) -> (&str, Option<&str>) {
    let base = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    let base = strip_compression(base);
    let base = match base.len().checked_sub(4) {
        Some(cut)
            if base
                .get(cut..)
                .is_some_and(|e| e.eq_ignore_ascii_case(".nzb")) =>
        {
            &base[..cut]
        }
        _ => base,
    };
    let found = match base.find("{{") {
        Some(at) if base.ends_with("}}") && base.len() >= at + 4 => {
            Some((at, &base[at + 2..base.len() - 2]))
        }
        _ => base
            .to_ascii_lowercase()
            .find("password=")
            .map(|at| (at, &base[at + 9..])),
    };
    match found {
        Some((at, pw)) => (
            base[..at].trim_end_matches(|c: char| c == '-' || c.is_whitespace()),
            Some(pw).filter(|pw| !pw.is_empty()),
        ),
        None => (base, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rar(set: &str, volume: u32) -> Kind {
        Kind::Rar {
            set: set.into(),
            volume,
        }
    }

    #[test]
    fn classifies_volume_schemes() {
        assert_eq!(classify("a.part01.rar"), rar("a", 0));
        assert_eq!(classify("A.Part10.RAR"), rar("a", 9));
        assert_eq!(classify("a.rar"), rar("a", 0));
        assert_eq!(classify("a.r00"), rar("a", 1));
        assert_eq!(classify("a.r99"), rar("a", 100));
        assert_eq!(classify("A.S00"), rar("a", 101));
        assert_eq!(classify("a.t05"), rar("a", 206));
        assert_eq!(classify("a.z99"), rar("a", 900));
        assert_eq!(classify("a.s0"), Kind::Plain);
        assert_eq!(classify("a.s000"), Kind::Plain);
        assert_eq!(classify("a.sa0"), Kind::Plain);
        assert_eq!(
            classify("a.7z.002"),
            Kind::SevenZip {
                set: "a.7z".into(),
                volume: 1
            }
        );
        assert_eq!(
            classify("a.mkv.003"),
            Kind::Split {
                set: "a.mkv".into(),
                volume: 3
            }
        );
        assert_eq!(classify("a.bin.001"), Kind::Plain);
        assert_eq!(classify("a.vol00+01.par2"), Kind::Par2);
        assert_eq!(classify("file.vol-01.par"), Kind::Par2);
        assert_eq!(classify("name.vol00+01.PAR"), Kind::Par2);
        assert_eq!(classify("foo.par"), Kind::Plain);
        assert_eq!(classify("my.volume.par"), Kind::Plain);
        assert_eq!(classify("foo.volcano.par"), Kind::Plain);
        assert!(is_blocked("file.vol-01.par", &[]));
        assert!(!is_blocked("foo.par", &[]));
        assert_eq!(job_name("dir/a.b{{pw}}.NZB"), "a.b");
        assert_eq!(password("dir/a.b{{p w}}.NZB"), Some("p w"));
        assert_eq!(job_name("a.b - Password=s3cret.nzb"), "a.b");
        assert_eq!(password("a.b - Password=s3cret.nzb"), Some("s3cret"));
        assert_eq!(password("a.b{{}}.nzb"), None);
        for path in [
            r"dir{{tag}} suffix\batch{{placeholder-password}}.nzb",
            r"dir Password=placeholder-dir\batch Password=placeholder-password.nzb",
        ] {
            assert_eq!(password(path), Some("placeholder-password"));
            assert_eq!(job_name(path), "batch");
            assert_eq!(report_name(path), None);
        }
        assert_eq!(report_name(r"batch{{placeholder\password}}.nzb"), None);
        assert_eq!(
            report_name("batch Password=placeholder/password{{2024}}.nzb"),
            None
        );
        assert_eq!(
            report_name("dir/batch{{2024}} - password=placeholder-password.nzb").as_deref(),
            Some("batch")
        );
        assert_eq!(without_password("dir/a.b{{pw}}.NZB"), "a.b.nzb");
        assert_eq!(without_password("a{{2024}} - password=x.nzb"), "a.nzb");
        assert_eq!(
            password(&without_password("a{{2024}} - password=x.nzb")),
            None
        );
        assert_eq!(sanitize(".."), None);
    }

    #[test]
    fn member_names_keep_the_password_and_drop_the_compression_extension() {
        assert_eq!(
            member_file_name("sub/dir/rel{{p:w}}.nzb.gz").as_deref(),
            Some("rel{{p:w}}.nzb")
        );
        assert_eq!(member_file_name("a.NZB.BZ2").as_deref(), Some("a.nzb"));
        assert_eq!(
            member_file_name("dir/b - password=s3cret.nzb").as_deref(),
            Some("b{{s3cret}}.nzb")
        );
        assert_eq!(member_file_name("..nzb"), None);
        assert_eq!(job_name("rel{{p:w}}.nzb.gz"), "rel");
        assert_eq!(password("rel{{p:w}}.nzb.gz"), Some("p:w"));
        assert_eq!(job_name("a.nzb.bz2"), "a");
        assert_eq!(without_password("a{{pw}}.nzb.gz"), "a.nzb");
    }

    #[test]
    fn a_member_name_parses_back_to_the_password_it_carried() {
        // A stem that already holds a marker of its own keeps its password readable: a
        // second `{{…}}` marker would make the first one swallow the rest.
        let marked = member_file_name("a{{2024}} - password=x.nzb").unwrap();
        assert_eq!(marked, "a{{2024}} password=x.nzb");
        assert_eq!(password(&marked), Some("x"));
        for (member, expected) in [
            ("b - password=s3cret.nzb", Some("s3cret")),
            ("c{{p:w}}.nzb", Some("p:w")),
            ("d{{a:b}} - password=c.nzb", Some("c")),
            ("e.nzb", None),
        ] {
            let name = member_file_name(member).unwrap();
            assert_eq!(password(&name), expected, "{member} gave {name}");
        }
    }

    #[test]
    fn sanitizes_for_windows() {
        for (raw, safe) in [
            ("a:b?<c>|\"d\"*.mkv", "a_b__c___d__.mkv"),
            ("tab\there", "tab_here"),
            ("  x. . ", "x"),
            ("con.foo.txt", "_con.foo.txt"),
            ("Lpt1", "_Lpt1"),
            ("CONSOLE.txt", "CONSOLE.txt"),
        ] {
            assert_eq!(sanitize(raw).as_deref(), Some(safe), "{raw}");
        }
        let long = sanitize(&format!("a{}.mkv", "é".repeat(200))).unwrap();
        assert!(long.len() <= MAX_NAME && long.ends_with("é.mkv"), "{long}");
        assert_eq!(sanitize(". ."), None);

        // Cutting a long padded name must not expose a reserved stem or exceed MAX_NAME.
        let pad = " ".repeat(300);
        for (raw, safe) in [
            (format!("AUX{pad}.txt"), "_AUX.txt"),
            (format!("CON{pad}x"), "_CON"),
            ("CON   .txt".to_owned(), "_CON   .txt"),
        ] {
            assert_eq!(sanitize(&raw).as_deref(), Some(safe), "{raw:?}");
        }
        let at_limit = sanitize(&format!("CON.{}.txt", "a".repeat(222))).unwrap();
        assert_eq!(at_limit, format!("_CON.{}.txt", "a".repeat(221)));
        assert_eq!(at_limit.len(), MAX_NAME);
    }

    #[test]
    fn blocks_junk_and_extra_globs() {
        let extra = ["*.TXT".to_owned(), "cover?.jpg".to_owned()];
        for name in [
            "a.nfo",
            "setup.EXE",
            "x.unpack.tmp",
            "aunpack.mkv",
            "read.txt",
            "cover1.jpg",
        ] {
            assert!(is_blocked(name, &extra), "{name}");
        }
        for name in ["a.mkv", "cover12.jpg", "a.txt.srt"] {
            assert!(!is_blocked(name, &extra), "{name}");
        }
        assert!(glob("a*b*c", "aXbYbZc") && !glob("a*b", "ab c"));
        assert!(is_sample("show-SAMPLE") && is_sample("x.proof.y"));
        assert!(!is_sample("samples") && !is_sample("example"));
    }

    #[test]
    fn reads_the_episode_tags_of_a_pack() {
        let tag = |stem| pack_episode(stem).map(|t| (t.season, t.first, t.last));
        for (stem, expected) in [
            ("S01E02", (1, 2, 2)),
            ("s1e2", (1, 2, 2)),
            ("S01E02v2", (1, 2, 2)),
            ("S01E02E03", (1, 2, 3)),
            ("S01E02-E03", (1, 2, 3)),
            ("S01 - E02", (1, 2, 2)),
            ("S01.E02", (1, 2, 2)),
            ("1x02", (1, 2, 2)),
            ("01X102v2", (1, 102, 102)),
            ("generic 1x02 - part", (1, 2, 2)),
        ] {
            assert_eq!(tag(stem), Some(expected), "{stem}");
        }
        for stem in [
            "a1b2c3d4e5f6",
            "S01",
            "1920x1080",
            "720x480",
            "4x3",
            "k1x02",
            "1x02k",
            "0x1f",
        ] {
            assert_eq!(tag(stem), None, "{stem}");
        }
    }

    #[test]
    fn spots_obfuscated_stems() {
        for stem in [
            "b082fa0beaa644d3aa01045d5b8d0b36",
            "0675e29e9abfd2.f7d069dab0b853283cc1b069a25f82.6547",
            "abc.xyz.a4c567edbcbf27.BLA",
            "kj2Hq9xLp0Zr",
        ] {
            assert!(is_obfuscated(stem), "{stem}");
        }
        for stem in [
            "Great Distro",
            "this is a download",
            "Holiday 2020",
            "Testfile",
            "Some.Show.S01E02.1080p",
        ] {
            assert!(!is_obfuscated(stem), "{stem}");
        }
    }
}
