//! `stored.7z.00*` and `headers-encrypted.7z` were made with `7zz a -mx0`
//! (`-v40000`, and `-mhe=on -p…`) from the `SharpCompress` MIT test files; the
//! other 7z fixtures are `SharpCompress` test archives.

use infinidysk_archive::crypt::{Cipher, Kdf};
use infinidysk_archive::sevenzip::{Entry, Reader, Solid, Step};
use infinidysk_archive::{Error, lzma};
use simd_yenc::crc32;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("fixture exists")
}

/// Hands the reader exactly the windows it asks for.
fn read(archive: &[u8]) -> Result<Vec<Entry>, Error> {
    read_with(Reader::new(), archive)
}

fn read_with(mut reader: Reader, archive: &[u8]) -> Result<Vec<Entry>, Error> {
    let (mut at, mut buf) = (0, &archive[..0]);
    loop {
        match reader.next(at, buf)? {
            Step::Need { offset, len } => {
                let start = usize::try_from(offset).expect("fits");
                let end = start + usize::try_from(len).expect("fits");
                assert!(end <= archive.len(), "asked past the end: {offset}+{len}");
                at = offset;
                buf = &archive[start..end];
            }
            Step::Key(_) => return Err(Error::WrongPassword),
            Step::Done(entries) => return Ok(entries),
        }
    }
}

/// The folder `solid` names, decoded whole: a solid folder's members only decode in order.
fn decode_folder(archive: &[u8], solid: &Solid) -> Vec<u8> {
    let start = usize::try_from(solid.range.start).expect("fits");
    let end = usize::try_from(solid.range.end).expect("fits");
    let out =
        lzma::decode(&solid.method, &archive[start..end], solid.size).expect("the folder decodes");
    assert_eq!(out.len() as u64, solid.size);
    out
}

#[test]
fn a_compressed_folder_maps_each_member_to_its_bytes() {
    let archive = fixture("7Zip.LZMA.7z");
    let entries = read(&archive).unwrap();
    let mapped: Vec<Entry> = entries.into_iter().filter(|e| e.solid.is_some()).collect();
    assert_eq!(mapped.len(), 2, "{mapped:?}");
    let solid = mapped[0].solid.as_ref().expect("filtered above");
    let plain = decode_folder(&archive, solid);
    let mut at = 0;
    for entry in &mapped {
        let solid = entry.solid.as_ref().expect("filtered above");
        assert_eq!(solid.range, mapped[0].solid.as_ref().expect("first").range);
        assert_eq!(solid.size, plain.len() as u64);
        assert_eq!(solid.at, at..at + entry.size, "{}", entry.name);
        let bytes = &plain[usize::try_from(solid.at.start).expect("fits")
            ..usize::try_from(solid.at.end).expect("fits")];
        assert_eq!(Some(crc32(0, bytes)), entry.crc32, "{}", entry.name);
        at += entry.size;
    }
    // The executable is compressed behind an extra x86 filter, a coder chain this crate
    // does not decode, so it maps no folder.
    assert!(entries_named(&archive, "exe/test.exe").solid.is_none());
}

fn entries_named(archive: &[u8], name: &str) -> Entry {
    read(archive)
        .expect("the archive reads")
        .into_iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("{name} is in the archive"))
}

#[test]
fn stored_split_set_maps_members_across_volumes() {
    let archive: Vec<u8> = (1..=3)
        .flat_map(|i| fixture(&format!("stored.7z.00{i}")))
        .collect();
    let entries = read(&archive).unwrap();
    let mut names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["exe/test.exe", "jpg/test.jpg", "тест.txt"]);
    let mut spans_volumes = false;
    for e in &entries {
        let data = e.data.clone().expect("stored");
        assert!(!e.encrypted);
        assert_eq!(data.end - data.start, e.size, "{e:?}");
        let bytes =
            &archive[usize::try_from(data.start).unwrap()..usize::try_from(data.end).unwrap()];
        assert_eq!(Some(crc32(0, bytes)), e.crc32, "{e:?}");
        spans_volumes |= data.start / 40_000 != (data.end - 1) / 40_000;
    }
    assert!(spans_volumes);
}

#[test]
fn compressed_members_have_no_range_and_encrypted_ones_a_key() {
    let lzma = read(&fixture("7Zip.LZMA.7z")).unwrap();
    assert!(!lzma.is_empty() && lzma.iter().all(|e| e.data.is_none() && !e.encrypted));
    let [aes] = read(&fixture("7Zip.Copy.Aes.7z"))
        .unwrap()
        .try_into()
        .expect("one entry");
    assert_eq!(
        (aes.name.as_str(), aes.size, aes.encrypted),
        ("payload.txt", 31, true)
    );
    assert!(aes.data.is_some() && aes.crypt.is_some());
    // `read` answers a key request with this error.
    assert_eq!(
        read(&fixture("headers-encrypted.7z")),
        Err(Error::WrongPassword)
    );
}

#[test]
fn empty_files_are_kept_and_directories_dropped() {
    let entries = read(&fixture("7Zip.EmptyStream.7z")).unwrap();
    let mut names: Vec<_> = entries.iter().map(|e| (e.name.as_str(), e.size)).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            ("000", 0),
            ("001", 0),
            ("NewFolder/A", 0),
            ("NewFolder/B", 0)
        ]
    );
}

#[test]
fn rejects_other_formats() {
    assert_eq!(read(&fixture("Rar5.none.rar")), Err(Error::Signature));
}

#[test]
fn rejects_nested_encoded_header() {
    // An encoded header whose one COPY-coded stream is this same header.
    let header = [
        0x17, 0x06, 0x00, 0x01, 0x09, 0x12, 0x00, 0x07, 0x0b, 0x01, 0x00, 0x01, 0x01, 0x00, 0x0c,
        0x12, 0x00, 0x00,
    ];
    let mut tail = Vec::new();
    tail.extend_from_slice(&0u64.to_le_bytes());
    tail.extend_from_slice(&(header.len() as u64).to_le_bytes());
    tail.extend_from_slice(&crc32(0, &header).to_le_bytes());
    let mut archive = b"7z\xbc\xaf\x27\x1c\x00\x04".to_vec();
    archive.extend_from_slice(&crc32(0, &tail).to_le_bytes());
    archive.extend_from_slice(&tail);
    archive.extend_from_slice(&header);
    assert!(matches!(
        read(&archive),
        Err(Error::Corrupt {
            reason: "nested encoded header",
            ..
        })
    ));
}

/// Appends `n` as a 7z number: the first byte's leading one bits count the extra bytes,
/// which follow little-endian; its remaining bits are the value's high bits.
fn number(out: &mut Vec<u8>, n: u64) {
    let bytes = n.to_le_bytes();
    for extra in 0..8 {
        let high = n >> (8 * extra);
        if high < 1 << (7 - extra) {
            let high = u8::try_from(high).expect("below 128");
            out.push(!(0xff >> extra) | high);
            out.extend_from_slice(&bytes[..extra]);
            return;
        }
    }
    out.push(0xff);
    out.extend_from_slice(&bytes);
}

/// A 7z archive whose encoded header is one folder over `packed`. With two coders, coder 0
/// consumes coder 1's output, as 7-Zip writes LZMA over AES. `unpack_sizes` has one entry
/// per coder; the first is the decoded header's size.
fn encoded_header_archive(
    coders: &[(&[u8], &[u8])],
    unpack_sizes: &[u64],
    crc: Option<u32>,
    packed: &[u8],
) -> Vec<u8> {
    let len = |n: usize| u64::try_from(n).expect("fits");
    let mut header = vec![0x17, 0x06]; // ENCODED_HEADER, PACK_INFO
    number(&mut header, 0); // pack position
    number(&mut header, 1); // packed streams
    header.push(0x09); // SIZE
    number(&mut header, len(packed.len()));
    header.extend_from_slice(&[0x00, 0x07, 0x0b]); // END, UNPACK_INFO, FOLDER
    number(&mut header, 1); // folders
    header.push(0x00); // not external
    number(&mut header, len(coders.len()));
    for (id, props) in coders {
        let flags = u8::try_from(id.len()).expect("short coder id");
        header.push(if props.is_empty() {
            flags
        } else {
            flags | 0x20
        });
        header.extend_from_slice(id);
        if !props.is_empty() {
            number(&mut header, len(props.len()));
            header.extend_from_slice(props);
        }
    }
    if coders.len() == 2 {
        number(&mut header, 0); // coder 0's input …
        number(&mut header, 1); // … is coder 1's output
    }
    header.push(0x0c); // UNPACK_SIZE
    for &size in unpack_sizes {
        number(&mut header, size);
    }
    if let Some(crc) = crc {
        header.extend_from_slice(&[0x0a, 0x01]); // CRC, all defined
        header.extend_from_slice(&crc.to_le_bytes());
    }
    header.extend_from_slice(&[0x00, 0x00]); // END UNPACK_INFO, END ENCODED_HEADER

    let mut tail = Vec::new();
    tail.extend_from_slice(&len(packed.len()).to_le_bytes());
    tail.extend_from_slice(&len(header.len()).to_le_bytes());
    tail.extend_from_slice(&crc32(0, &header).to_le_bytes());
    let mut archive = b"7z\xbc\xaf\x27\x1c\x00\x04".to_vec();
    archive.extend_from_slice(&crc32(0, &tail).to_le_bytes());
    archive.extend_from_slice(&tail);
    archive.extend_from_slice(packed);
    archive.extend_from_slice(&header);
    archive
}

const LZMA: &[u8] = &[0x03, 0x01, 0x01];
const LZMA2: &[u8] = &[0x21];
/// AES with `cycles = 0` and no salt or IV, so a test key derives instantly.
const AES: (&[u8], &[u8]) = (&[0x06, 0xf1, 0x07, 0x01], &[0x00]);

fn corrupt(reason: &'static str) -> impl Fn(&Result<Vec<Entry>, Error>) -> bool {
    move |result| matches!(result, Err(Error::Corrupt { reason: r, .. }) if *r == reason)
}

/// Like [`read`] on the whole archive, answering every key request with `password`.
fn read_encrypted(archive: &[u8], limit: usize, password: &str) -> Result<Vec<Entry>, Error> {
    let mut reader = Reader::with_limit(limit);
    loop {
        match reader.next(0, archive)? {
            Step::Need { offset, len } => panic!("whole archive given: {offset}+{len}"),
            Step::Key(kdf) => {
                let derived = kdf.derive(password)?;
                reader.add_key(kdf, derived);
            }
            Step::Done(entries) => return Ok(entries),
        }
    }
}

#[test]
fn number_round_trips_through_the_header_builder() {
    for (n, encoded) in [
        (0x7f, &[0x7f][..]),
        (0x80, &[0x80, 0x80][..]),
        (0x3fff, &[0xbf, 0xff][..]),
        (0x4000, &[0xc0, 0x00, 0x40][..]),
        (
            0x00ab_cdef_1234_5678,
            &[0xfe, 0x78, 0x56, 0x34, 0x12, 0xef, 0xcd, 0xab][..],
        ),
        (
            u64::MAX,
            &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff][..],
        ),
    ] {
        let mut out = Vec::new();
        number(&mut out, n);
        assert_eq!(out, encoded, "{n:#x}");
    }
}

#[test]
fn an_lzma2_header_decodes_and_stops_at_its_declared_size() {
    // An empty header (HEADER, END) in one uncompressed chunk, with the largest dictionary.
    let valid = encoded_header_archive(&[(LZMA2, &[40])], &[2], None, &[1, 0, 1, 1, 0, 0]);
    assert_eq!(read_with(Reader::with_limit(4096), &valid), Ok(Vec::new()));

    let bad_props = encoded_header_archive(&[(LZMA2, &[41])], &[2], None, &[0]);
    assert!(corrupt("LZMA2 properties")(&read(&bad_props)));

    // A 32-byte chunk and then an invalid control byte, while the folder declares 16 bytes:
    // the decoder stops at the 17th byte, before it reaches the bad one.
    let mut bomb = vec![1, 0, 0x1f];
    bomb.extend_from_slice(&[0; 32]);
    bomb.push(0x03);
    let archive = encoded_header_archive(&[(LZMA2, &[0])], &[16], None, &bomb);
    assert!(corrupt("decoded header mismatch")(&read(&archive)));
}

#[test]
fn with_limit_bounds_header_sizes_and_lzma_memory() {
    for name in ["7Zip.LZMA.7z", "7Zip.EmptyStream.7z"] {
        let result = read_with(Reader::with_limit(32), &fixture(name));
        assert!(corrupt("header size")(&result), "{name}: {result:?}");
    }

    // lc=8, lp=4 needs a 6 MiB probability model: past a 4 KB limit plus the decoder slack.
    let heavy = encoded_header_archive(&[(LZMA, &[224, 0, 0, 0, 0])], &[16], None, &[0; 8]);
    assert!(corrupt("header memory limit")(&read_with(
        Reader::with_limit(4096),
        &heavy
    )));
    assert!(corrupt("header does not decode")(&read(&heavy)));

    let bad_props = encoded_header_archive(&[(LZMA, &[225, 0, 0, 0, 0])], &[16], None, &[0; 8]);
    assert!(corrupt("LZMA properties")(&read(&bad_props)));

    // A 100 MB claim over 8 bytes of corrupt LZMA fails without reserving 100 MB.
    let huge = encoded_header_archive(
        &[(LZMA, &[93, 0, 0, 16, 0])],
        &[100_000_000],
        None,
        &[0xff; 8],
    );
    assert!(corrupt("header does not decode")(&read(&huge)));
    // The peak is the output plus the dictionary plus the model, and the dictionary never
    // exceeds the output. 200 MB with a 1 MiB dictionary fits the default 256 MiB limit and
    // fails in the decoder; with a dictionary of the same size as the output (the declared
    // 251 MB is cut to 200 MB) it needs 400 MB and is refused up front.
    let huger = encoded_header_archive(
        &[(LZMA, &[93, 0, 0, 0, 0x0f])],
        &[200_000_000],
        None,
        &[0xff; 8],
    );
    assert!(corrupt("header memory limit")(&read(&huger)));
}

/// A real LZMA2 stream of `plain`, so a few bytes can decode to many.
fn lzma2_stream(plain: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut writer =
        lzma_rust2::Lzma2Writer::new(Vec::new(), lzma_rust2::Lzma2Options::with_preset(1));
    writer
        .write_all(plain)
        .expect("writing into a Vec cannot fail");
    writer.finish().expect("finishing into a Vec cannot fail")
}

#[test]
fn with_limit_bounds_the_peak_of_a_crafted_lzma2_header() {
    // 8 MiB of zeros pack into a few hundred bytes.
    let bomb = lzma2_stream(&vec![0u8; 8 << 20]);
    assert!(bomb.len() < 4096);

    // Declared as 1 KiB, the decoder stops at the 1025th byte: the output is never grown
    // past what the header declared, however much the stream would expand to.
    let lying = encoded_header_archive(&[(LZMA2, &[40])], &[1024], None, &bomb);
    assert!(corrupt("decoded header mismatch")(&read_with(
        Reader::with_limit(1 << 20),
        &lying
    )));

    // Declared as the whole 8 MiB it is refused before any byte is decoded: the output, a
    // dictionary of its size and the model do not fit a 4 MiB limit plus the slack.
    let honest = encoded_header_archive(&[(LZMA2, &[40])], &[8 << 20], None, &bomb);
    assert!(corrupt("header size")(&read_with(
        Reader::with_limit(4 << 20),
        &honest
    )));
    // At 3 MiB the size passes a 3 MiB limit but twice the size does not.
    let heavy = encoded_header_archive(&[(LZMA2, &[40])], &[3 << 20], None, &bomb);
    assert!(corrupt("header memory limit")(&read_with(
        Reader::with_limit(3 << 20),
        &heavy
    )));
}

#[test]
fn encrypted_header_limits_are_not_reported_as_a_wrong_password() {
    // The packed bytes fit a 4 KB limit, the declared 8 KB header does not.
    let too_big = encoded_header_archive(
        &[(LZMA, &[93, 0, 0, 16, 0]), AES],
        &[8192, 16],
        None,
        &[0; 16],
    );
    assert!(corrupt("header size")(&read_encrypted(
        &too_big, 4096, "test"
    )));

    let too_heavy = encoded_header_archive(
        &[(LZMA, &[224, 0, 0, 0, 0]), AES],
        &[16, 16],
        None,
        &[0; 16],
    );
    assert!(corrupt("header memory limit")(&read_encrypted(
        &too_heavy, 4096, "test"
    )));

    let unaligned = encoded_header_archive(
        &[(LZMA, &[93, 0, 0, 16, 0]), AES],
        &[16, 15],
        None,
        &[0; 15],
    );
    assert!(corrupt("encrypted header size")(&read_encrypted(
        &unaligned, 4096, "test"
    )));

    // An AES output longer than its ciphertext is refused before any key is asked for
    // (`read_with` answers a key request with `WrongPassword`); one shorter is padding.
    let impossible = encoded_header_archive(
        &[(LZMA, &[93, 0, 0, 16, 0]), AES],
        &[16, 32],
        None,
        &[0; 16],
    );
    assert!(corrupt("encrypted header size")(&read_with(
        Reader::with_limit(4096),
        &impossible
    )));
    let padded =
        encoded_header_archive(&[(LZMA, &[93, 0, 0, 16, 0]), AES], &[16, 9], None, &[0; 16]);
    assert_eq!(
        read_with(Reader::with_limit(4096), &padded),
        Err(Error::WrongPassword)
    );

    // The decoder holds the output and a dictionary of its size: 1.8 MiB passes the 2 MiB
    // size limit but its 3.6 MiB peak does not fit the limit plus 1 MiB of slack.
    let peak = encoded_header_archive(&[(LZMA2, &[40])], &[1_800_000], None, &[0; 8]);
    assert!(corrupt("header memory limit")(&read_with(
        Reader::with_limit(2 << 20),
        &peak
    )));

    // Garbage cannot tell a wrong key from damage, with or without a folder CRC.
    for crc in [None, Some(0)] {
        let garbage =
            encoded_header_archive(&[(LZMA, &[93, 0, 0, 16, 0]), AES], &[16, 16], crc, &[0; 16]);
        assert_eq!(
            read_encrypted(&garbage, 4096, "test"),
            Err(Error::EncryptedHeader),
            "{crc:?}"
        );
    }
    let aes_7he = fixture("aes-7he.7z");
    assert_eq!(
        read_encrypted(&aes_7he, 256 << 20, "nope"),
        Err(Error::EncryptedHeader)
    );
}

#[test]
fn a_verified_encrypted_header_reports_its_own_index_limit() {
    // At 512 bytes the outer header still parses (it needs 448). A wrong key fails as an encrypted
    // header; the right key's CRC-verified inner header is too large to index, which is not
    // a password problem.
    let aes_7he = fixture("aes-7he.7z");
    assert_eq!(
        read_encrypted(&aes_7he, 512, "nope"),
        Err(Error::EncryptedHeader)
    );
    let result = read_encrypted(&aes_7he, 512, "test");
    assert!(corrupt("header too large to index")(&result), "{result:?}");
}

#[test]
fn a_header_without_a_checksum_is_ambiguous_until_it_parses() {
    const PASSWORD: &str = "placeholder-header";
    let packed = [0; 16];
    let mut garbage = packed;
    let kdf = Kdf::SevenZip {
        salt: Vec::new(),
        cycles: 0,
    };
    Cipher::new(&kdf.derive(PASSWORD).unwrap().key).decrypt(&mut [0; 16], &mut garbage);
    // One stored header block that decrypts to `garbage`, with and without its CRC. AES is
    // the folder's only coder.
    let parse = |crc| {
        let archive = encoded_header_archive(&[AES], &[16], crc, &packed);
        read_encrypted(&archive, 4096, PASSWORD)
    };
    assert_eq!(parse(None), Err(Error::EncryptedHeader));
    // A matching CRC proves the key, so the parse error stands.
    assert!(corrupt("not a header")(&parse(Some(crc32(0, &garbage)))));
}
