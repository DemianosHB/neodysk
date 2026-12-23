//! Benchmarks for archive member decoding against a plain (unpacked) file, all read
//! through the same vfs `Reader` over an unimpaired loopback provider, so the numbers
//! isolate the decode cost per delivered MB:
//!
//! `cargo run --release --locked -p infinidysk-bench -- --scenario archive- [--json archive.json]`
//!
//! Kinds: `plain` (multipart file), `deflate` (ZIP member), `lzma2` (7z member),
//! `rar` (packed RAR member, small fixture — its throughput is latency-bound, compare
//! `cpuMsPerMb`).

#![allow(clippy::unwrap_used)] // Fixture builders; panics are the assertions.
#![allow(clippy::cast_possible_truncation)] // The plaintext pattern wraps on purpose.

use std::error::Error;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;

use infinidysk_core::{
    ArchiveFile, ByteRange, Codec, FileMeta, FilePart, MultipartFile, Segment as MetaSegment,
    Segments,
};
use infinidysk_nntp::{Client, PrimaryHooks};
use infinidysk_testkit::{Article, LoopbackServer, post};
use infinidysk_vfs::open_with_client_window;
use simd_yenc::crc32;
use tokio::io::AsyncReadExt;
use tokio::runtime::Runtime;

use crate::{PLAIN, READ_SIZE, REPETITIONS, Timing, client, usage};

const ARTICLE: usize = 768 * crate::KIB;
const PLAINTEXT: usize = 32 * crate::MIB;
const READ_WINDOW: u64 = 8 * crate::MIB as u64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Plain,
    Deflate,
    Lzma2,
    Rar,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Deflate => "deflate",
            Self::Lzma2 => "lzma2",
            Self::Rar => "rar",
        }
    }

    fn scenario_name(self) -> String {
        match self {
            Self::Rar => "archive-rar-fixture".to_owned(),
            _ => format!("archive-{}-32mib-w4", self.name()),
        }
    }
}

const KINDS: &[Kind] = &[Kind::Plain, Kind::Deflate, Kind::Lzma2, Kind::Rar];

/// Deterministic, well-compressible plaintext so packed sizes differ realistically.
fn plaintext(len: usize) -> Vec<u8> {
    let mut data = vec![0u8; len];
    for (i, block) in data.chunks_mut(4096).enumerate() {
        let base = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for (j, b) in block.iter_mut().enumerate() {
            *b = (base.wrapping_add(j as u64) >> 13) as u8;
        }
    }
    data
}

fn segments_of(articles: &[Article], len: usize) -> Segments {
    Segments {
        items: articles
            .iter()
            .enumerate()
            .map(|(i, a)| MetaSegment {
                id: a.message_id.clone(),
                size: u32::try_from(ARTICLE.min(len - i * ARTICLE)).unwrap(),
                fallbacks: Vec::new(),
            })
            .collect(),
        sizes_trusted: true,
        ..Segments::default()
    }
}

/// A minimal single-file ZIP with one deflate member, as the queue tests build it.
/// Returns the archive and the member's compressed range inside it.
fn zip_deflate(name: &str, plain: &[u8]) -> (Vec<u8>, std::ops::Range<u64>) {
    use std::io::Write as _;
    let mut payload = Vec::new();
    let mut enc = flate2::write::DeflateEncoder::new(&mut payload, flate2::Compression::fast());
    enc.write_all(plain).unwrap();
    enc.finish().unwrap();
    let mut out = Vec::new();
    let mut cd = Vec::new();
    let local_offset = 0u32;
    out.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&8u16.to_le_bytes()); // deflate
    out.extend_from_slice(&[0; 8]);
    out.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&u32::try_from(plain.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(&payload);
    cd.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
    cd.extend_from_slice(&[0; 4]);
    cd.extend_from_slice(&0u16.to_le_bytes());
    cd.extend_from_slice(&8u16.to_le_bytes());
    cd.extend_from_slice(&[0; 8]);
    cd.extend_from_slice(&u32::try_from(payload.len()).unwrap().to_le_bytes());
    cd.extend_from_slice(&u32::try_from(plain.len()).unwrap().to_le_bytes());
    cd.extend_from_slice(&u16::try_from(name.len()).unwrap().to_le_bytes());
    cd.extend_from_slice(&[0; 6]);
    cd.extend_from_slice(&[0; 6]);
    cd.extend_from_slice(&local_offset.to_le_bytes());
    cd.extend_from_slice(name.as_bytes());
    let cd_offset = u32::try_from(out.len()).unwrap();
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&u32::try_from(cd.len()).unwrap().to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    let data = 30 + name.len()..30 + name.len() + payload.len();
    (out, data.start as u64..data.end as u64)
}

/// A single-file 7z archive with one LZMA2 folder, as the queue tests build it.
/// Returns the archive and the packed stream's range inside it (after the 32-byte
/// signature header).
fn sevenzip_lzma2(name: &str, plain: &[u8]) -> (Vec<u8>, std::ops::Range<u64>) {
    fn num(out: &mut Vec<u8>, v: usize) {
        let extra = (0..7).find(|&i| v < 1 << (7 * (i + 1))).unwrap();
        out.push((0xFF00u16 >> extra).to_le_bytes()[0] | v.to_le_bytes()[extra]);
        out.extend_from_slice(&v.to_le_bytes()[..extra]);
    }
    let packed = {
        use std::io::Write as _;
        let mut writer =
            lzma_rust2::Lzma2Writer::new(Vec::new(), lzma_rust2::Lzma2Options::with_preset(1));
        writer.write_all(plain).unwrap();
        writer.finish().unwrap()
    };
    let mut h = vec![0x01, 0x04, 0x06, 0x00, 0x01, 0x09];
    num(&mut h, packed.len());
    h.extend([
        0x00, 0x07, 0x0B, 0x01, 0x00, 0x01, 0x21, 0x21, 0x01, 0x14, 0x0C,
    ]);
    num(&mut h, plain.len());
    h.extend([0x00, 0x08, 0x0D, 0x01, 0x09, 0x00, 0x00, 0x05, 0x01, 0x11]);
    let names: Vec<u8> = name
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    num(&mut h, names.len() + 1);
    h.push(0x00);
    h.extend(names);
    h.extend([0x00, 0x00]);
    let mut start = (packed.len() as u64).to_le_bytes().to_vec();
    start.extend((h.len() as u64).to_le_bytes());
    start.extend(crc32(0, &h).to_le_bytes());
    let mut out = b"7z\xBC\xAF\x27\x1C\x00\x04".to_vec();
    out.extend(crc32(0, &start).to_le_bytes());
    out.extend(start);
    let range = 32..32 + packed.len() as u64;
    out.extend(packed);
    out.extend(h);
    (out, range)
}

/// The posted articles and the meta to read them with, per kind; `expected` is the
/// plaintext a correct decode must reproduce.
fn fixture(kind: Kind, plain: &[u8]) -> (Vec<Article>, FileMeta, Vec<u8>) {
    let whole = |articles: &[Article], posted: usize, data: std::ops::Range<u64>| FilePart {
        segments: segments_of(articles, posted),
        offset: 0,
        data: ByteRange {
            start: data.start,
            end: data.end,
        },
        split_after: false,
        proof: None,
    };
    match kind {
        Kind::Plain => {
            let articles = post("plain", "bench.bin", plain, ARTICLE);
            let meta = FileMeta::Multipart(MultipartFile {
                unverified: None,
                parts: vec![whole(&articles, plain.len(), 0..plain.len() as u64)],
                crypt: None,
            });
            (articles, meta, plain.to_vec())
        }
        Kind::Deflate => {
            let (zip, data) = zip_deflate("bench.bin", plain);
            let articles = post("zip", "bench.zip", &zip, ARTICLE);
            let meta = FileMeta::Archive(ArchiveFile {
                parts: vec![whole(&articles, zip.len(), data)],
                codec: Codec::Deflate,
                plain: plain.len() as u64,
            });
            (articles, meta, plain.to_vec())
        }
        Kind::Lzma2 => {
            let (seven, data) = sevenzip_lzma2("bench.bin", plain);
            let articles = post("7z", "bench.7z", &seven, ARTICLE);
            let meta = FileMeta::Archive(ArchiveFile {
                parts: vec![whole(&articles, seven.len(), data)],
                codec: Codec::Lzma2Dict(0x14),
                plain: plain.len() as u64,
            });
            (articles, meta, plain.to_vec())
        }
        Kind::Rar => {
            let path = format!(
                "{}/../archive/tests/fixtures/Rar4.packed.rar",
                env!("CARGO_MANIFEST_DIR")
            );
            let rar = std::fs::read(path).unwrap();
            let expected = {
                let mut archive =
                    unrar_rs::RarArchive::open(std::io::Cursor::new(rar.clone())).unwrap();
                let index = archive
                    .find_member_sanitized("BoatModernEnglish.wav")
                    .unwrap();
                let mut out = Vec::new();
                archive.by_index(index).unwrap().copy_to(&mut out).unwrap();
                out
            };
            let articles = post("rar", "release.part01.rar", &rar, ARTICLE);
            let meta = FileMeta::Archive(ArchiveFile {
                parts: vec![whole(&articles, rar.len(), 0..rar.len() as u64)],
                codec: Codec::Rar {
                    name: "BoatModernEnglish.wav".to_owned(),
                    password: None,
                },
                plain: expected.len() as u64,
            });
            (articles, meta, expected)
        }
    }
}

/// Whether `filter` selects any archive scenario.
pub fn matches(filter: &str) -> bool {
    KINDS.iter().any(|k| k.scenario_name().contains(filter))
}

pub fn run(
    filter: &str,
    json_path: Option<&str>,
    server_rt: &Runtime,
    client_rt: &Runtime,
    primary: Option<&PrimaryHooks>,
) -> Result<(), Box<dyn Error>> {
    let plain = plaintext(PLAINTEXT);
    let mut json = String::new();
    for kind in KINDS.iter().filter(|k| k.scenario_name().contains(filter)) {
        let name = kind.scenario_name();
        let (articles, meta, expected) = fixture(*kind, &plain);
        let posted = articles.iter().map(|a| a.wire.len()).sum::<usize>();
        let server = server_rt.block_on(LoopbackServer::start_impaired(articles, PLAIN))?;
        let scenario = crate::plain("x", 1, 1, 20, 4, 0, None);
        let client = client(&scenario, server.addr().port(), primary, client_rt)?;
        client_rt.block_on(async {
            // Warmup doubles as the correctness run.
            let (data, _) = read(&client, &meta, true).await?;
            if data != expected {
                return Err(format!("{name}: decoded bytes differ").into());
            }
            let mut total = Timing::default();
            for _ in 0..REPETITIONS {
                let cpu = usage::cpu();
                let (_, mut timing) = read(&client, &meta, false).await?;
                timing.cpu_ms_per_mb = usage::cpu_ms_since(cpu) / (expected.len() as f64 / 1e6);
                total.add(&timing);
            }
            total.divide(REPETITIONS);
            let packed = posted as f64;
            println!(
                "{name:<24} {:>6.2} MB/s wall={:.3}s to8MB={:.0}ms to64MB={:.0}ms gap={:.0}ms p05={:.1} p50={:.1} cpu={:.2}ms/MB rss={:.0}MB packed={:.1}MB match=true",
                total.throughput_mbps,
                total.wall_seconds,
                total.time_to_8mb_ms,
                total.time_to_64mb_ms,
                total.longest_read_gap_ms,
                total.p05_window_mbps,
                total.p50_window_mbps,
                total.cpu_ms_per_mb,
                usage::max_rss_bytes() as f64 / 1e6,
                packed / 1e6,
            );
            if !json.is_empty() {
                json.push(',');
            }
            let _ = write!(
                json,
                r#""{name}":{{"deterministic":{{"expectedBytes":{},"actualBytes":{},"sha256Match":true,"packedBytes":{}}},"timing":{{"wallSeconds":{:.3},"throughputMbps":{:.3},"timeTo8MbMs":{:.1},"timeTo64MbMs":{:.1},"longestReadGapMs":{:.1},"p05WindowThroughputMbps":{:.3},"p50WindowThroughputMbps":{:.3},"cpuMsPerMb":{:.3},"maxRssBytes":{}}}}}"#,
                expected.len(),
                expected.len(),
                posted,
                total.wall_seconds,
                total.throughput_mbps,
                total.time_to_8mb_ms,
                total.time_to_64mb_ms,
                total.longest_read_gap_ms,
                total.p05_window_mbps,
                total.p50_window_mbps,
                total.cpu_ms_per_mb,
                usage::max_rss_bytes(),
            );
            Ok::<_, Box<dyn Error>>(())
        })?;
        if let Some(path) = json_path {
            let report = format!(
                r#"{{"schemaVersion":1,"report":"archive-members","scenarios":{{{json}}}}}"#
            );
            crate::write_report(path, (report + "\n").as_bytes())?;
        }
    }
    Ok(())
}

/// Reads the whole member in player-sized chunks, recording when each chunk arrived.
async fn read(
    client: &Arc<Client>,
    meta: &FileMeta,
    keep: bool,
) -> Result<(Vec<u8>, Timing), Box<dyn Error>> {
    let start = Instant::now();
    let mut reader = open_with_client_window(meta, client, READ_WINDOW)?;
    let mut buf = vec![0; READ_SIZE];
    let (mut kept, mut points, mut total) = (Vec::new(), Vec::new(), 0_u64);
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        total += n as u64;
        points.push((start.elapsed(), total));
        if keep {
            kept.extend_from_slice(&buf[..n]);
        }
    }
    Ok((kept, Timing::from_points(&points, start.elapsed())))
}
