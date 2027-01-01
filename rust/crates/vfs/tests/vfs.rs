//! The tree and its readers over a loopback NNTP server.
#![allow(clippy::unwrap_used)] // Test helpers outside `#[test]` fns; panics are the assertions.

use std::io::SeekFrom;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use infinidysk_core::crypt::{Cipher, Crypt, Key};
use infinidysk_core::{
    BlobId, ByteRange, FileMeta, FilePart, ItemId, ItemKind, JobId, MultipartFile, NzbFile,
    Segment, Segments, blob,
};
use infinidysk_db::{
    Db, HealthState, HealthStatus, HistoryEntry, Item, JobStatus, ListingChange, QueueEntry,
    Recheck,
};
use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
use infinidysk_stream::{Budget, Cache, Fault};
use infinidysk_testkit::{Article, Corpus, LoopbackServer, post};
use infinidysk_vfs::{Delivery, Kind, Node, Origin, Tracing, Vfs};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const ARTICLE: usize = 4096;

fn segments(articles: &[Article], len: usize) -> Segments {
    Segments {
        items: articles
            .iter()
            .enumerate()
            .map(|(i, a)| Segment {
                id: a.message_id.clone(),
                size: u32::try_from(ARTICLE.min(len - i * ARTICLE)).unwrap(),
                fallbacks: Vec::new(),
            })
            .collect(),
        sizes_trusted: true,
        ..Segments::default()
    }
}

fn file(parent: &Item, name: &str, meta: &FileMeta, blobs: &mut Vec<(BlobId, Vec<u8>)>) -> Item {
    let kind = match meta {
        FileMeta::Nzb(_) => ItemKind::NzbFile,
        FileMeta::Multipart(_) | FileMeta::Archive(_) | FileMeta::Sliced(_) => ItemKind::Multipart,
    };
    let mut item = Item::child(parent, name, kind).unwrap();
    let id = BlobId::new();
    item.size = Some(meta.size());
    item.meta_blob = Some(id);
    blobs.push((id, blob::encode_meta(meta).unwrap()));
    item
}

fn origin() -> Origin {
    Origin {
        delivery: Delivery::WebDav,
        client: "test".into(),
        player: None,
    }
}

async fn read_all(vfs: &Vfs, node: &Node) -> Vec<u8> {
    let mut out = Vec::new();
    vfs.open(node, origin())
        .await
        .unwrap()
        .unwrap()
        .read_to_end(&mut out)
        .await
        .unwrap();
    out
}

/// Reads from `start` to the end of a fresh handle with single `read` calls of odd
/// sizes, so short reads land across segment, part and cipher block boundaries.
async fn read_odd(vfs: &Vfs, node: &Node, start: usize, expected: &[u8]) {
    let mut reader = vfs.open(node, origin()).await.unwrap().unwrap();
    reader.seek(SeekFrom::Start(start as u64)).await.unwrap();
    let mut got = Vec::new();
    for size in [1, 7, 4095, 16, 4097, 33, 15].into_iter().cycle() {
        let mut buf = vec![0; size];
        let n = reader.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    assert!(got == expected[start..], "odd reads from {start}");
}

async fn names(vfs: &Vfs, path: &str) -> Vec<String> {
    let node = vfs.lookup(path).await.unwrap().unwrap();
    vfs.list(&node)
        .await
        .unwrap()
        .iter()
        .map(Node::name)
        .collect()
}

#[tokio::test]
async fn serves_content_links_ids_and_queued_nzbs() {
    let plain = Corpus::generate(1025, 5, ARTICLE).data[..5 * ARTICLE - 100].to_vec();
    let vol1 = Corpus::generate(7, 3, ARTICLE).data[..3 * ARTICLE - 10].to_vec();
    let vol2 = Corpus::generate(8, 4, ARTICLE).data[..4 * ARTICLE - 20].to_vec();
    let (a_plain, a_vol1, a_vol2) = (
        post("plain", "a.mkv", &plain, ARTICLE),
        post("vol1", "b.part1.rar", &vol1, ARTICLE),
        post("vol2", "b.part2.rar", &vol2, ARTICLE),
    );
    let server = LoopbackServer::start([a_plain.clone(), a_vol1.clone(), a_vol2.clone()].concat())
        .await
        .unwrap();

    // The member is vol1[37..len-5] then vol2[ARTICLE+5..len-3]; the second part's
    // segments start at the volume's second article.
    let member = [
        &vol1[37..vol1.len() - 5],
        &vol2[ARTICLE + 5..vol2.len() - 3],
    ]
    .concat();
    let plain_meta = FileMeta::Nzb(NzbFile {
        segments: segments(&a_plain, plain.len()),
        proof: None,
    });
    let mut tail = segments(&a_vol2, vol2.len());
    tail.items.remove(0);
    let member_meta = FileMeta::Multipart(MultipartFile {
        unverified: None,
        parts: vec![
            FilePart {
                segments: segments(&a_vol1, vol1.len()),
                offset: 0,
                data: ByteRange {
                    start: 37,
                    end: vol1.len() as u64 - 5,
                },
                split_after: true,
                proof: None,
            },
            FilePart {
                segments: tail,
                offset: ARTICLE as u64,
                data: ByteRange {
                    start: ARTICLE as u64 + 5,
                    end: vol2.len() as u64 - 3,
                },
                split_after: false,
                proof: None,
            },
        ],
        crypt: None,
    });
    // The same bytes read as AES ciphertext: whole blocks, trimmed to `size`.
    assert_eq!(member.len() % 16, 0);
    let crypt = Crypt {
        key: Key::Aes256([9; 32]),
        iv: [3; 16],
        size: member.len() as u64 - 7,
    };
    let mut decrypted = member.clone();
    Cipher::new(&crypt.key).decrypt(&mut crypt.iv.clone(), &mut decrypted);
    decrypted.truncate(member.len() - 7);
    let FileMeta::Multipart(member_file) = &member_meta else {
        unreachable!()
    };
    let encrypted_meta = FileMeta::Multipart(MultipartFile {
        unverified: None,
        parts: member_file.parts.clone(),
        crypt: Some(crypt),
    });

    let path = std::env::temp_dir().join(format!("infinidysk-vfs-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let job = Item::child(&tv, "job", ItemKind::Directory).unwrap();
    let sub = Item::child(&job, "sub", ItemKind::Directory).unwrap();
    let pending = Item::child(&tv, "pending", ItemKind::Directory).unwrap();
    let mut blobs = Vec::new();
    let a = file(&job, "a.mkv", &plain_meta, &mut blobs);
    let b = file(&sub, "b.mkv", &member_meta, &mut blobs);
    let e = file(&job, "e.mkv", &encrypted_meta, &mut blobs);
    let mut holed = segments(&a_plain, plain.len());
    holed.items[1].id = "gone@test".into();
    let c = file(
        &job,
        "c.mkv",
        &FileMeta::Nzb(NzbFile {
            segments: holed,
            proof: None,
        }),
        &mut blobs,
    );
    let blob_refs: Vec<(BlobId, &[u8])> = blobs.iter().map(|(id, b)| (*id, b.as_slice())).collect();
    db.insert(&[tv.clone(), pending], &[]).await.unwrap();
    let history = HistoryEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "job.nzb".into(),
        job_name: "job".into(),
        category: "tv".into(),
        status: JobStatus::Completed,
        total_bytes: 0,
        download_seconds: 0,
        fail_message: None,
        download_dir: Some(job.id),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    };
    db.add_history(
        &history,
        &[job, sub, a.clone(), b.clone(), c.clone(), e],
        &blob_refs,
    )
    .await
    .unwrap();
    let xml = b"<nzb></nzb>".to_vec();
    let queued = QueueEntry {
        id: JobId::new(),
        created_at: 2,
        file_name: "next.nzb".into(),
        job_name: "next".into(),
        category: "tv".into(),
        priority: 0,
        post_processing: 3,
        nzb_blob: BlobId::new(),
        nzb_size: xml.len() as u64,
        total_bytes: 0,
        paused: false,
        retry_at: None,
        attempts: 0,
        stuck_count: 0,
        last_error: None,
        content_hash: None,
        indexer_name: None,
        content_group_key: None,
    };
    db.enqueue(&queued, &blob::encode_nzb(&xml).unwrap())
        .await
        .unwrap();

    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let config = PoolConfig {
        max_connections: 4,
        pipeline_depth: 4,
        idle_timeout: Duration::from_secs(5),
        min_connections: 0,
    };
    let pool = Pool::new(endpoint, config, Downloads::new(32)).unwrap();
    let client = Client::new([Provider {
        pool,
        key: String::new(),
        name: String::new(),
        priority: 0,
        backbone: None,
    }]);
    let faults = Arc::new(Mutex::new(Vec::new()));
    let vfs = Vfs::new(
        db.clone(),
        Arc::new(client),
        Budget::new(1 << 20),
        1 << 20,
        "/mnt/dysk/",
    )
    .with_repair_publisher()
    .with_cache(Arc::new(Cache::new(true, 1 << 20)))
    .with_report({
        let faults = Arc::clone(&faults);
        Arc::new(move |id, _version, index, fault| faults.lock().unwrap().push((id, index, fault)))
    });

    assert_eq!(
        names(&vfs, "/").await,
        [".ids", "README", "completed-symlinks", "content", "nzbs"]
    );
    assert_eq!(names(&vfs, "/content/tv").await, ["job", "pending"]);

    let node = vfs.lookup("/content/tv/job/a.mkv").await.unwrap().unwrap();
    assert_eq!((node.kind(), node.size()), (Kind::File, plain.len() as u64));
    let mut analysis = vfs.open_analysis(&a).await.unwrap();
    let mut analyzed = vec![0; 1];
    analysis.read_exact(&mut analyzed).await.unwrap();
    assert!(
        server.body_commands() <= 2,
        "analysis keeps the minimum window"
    );
    assert!(vfs.sessions().open().is_empty(), "analysis has no session");
    analysis.read_to_end(&mut analyzed).await.unwrap();
    assert!(analyzed == plain, "strict analysis bytes");
    drop(analysis);
    let fetched = server.body_commands();
    assert!(read_all(&vfs, &node).await == plain, "plain sequential");
    assert_eq!(
        server.body_commands(),
        fetched,
        "analysis warms shared cache"
    );
    let mut analyzed_again = Vec::new();
    vfs.open_analysis(&a)
        .await
        .unwrap()
        .read_to_end(&mut analyzed_again)
        .await
        .unwrap();
    assert!(analyzed_again == plain, "cached analysis bytes");
    {
        let mut handle = vfs.open(&node, origin()).await.unwrap().unwrap();
        let mut byte = [0];
        handle.read_exact(&mut byte).await.unwrap();
        assert_eq!(byte, plain[..1]);
        let fence = vfs.read_fence(a.id);
        let mut writer = fence.write().await;
        writer.block();
        drop(writer);
        assert_eq!(
            handle.read(&mut byte).await.unwrap_err().to_string(),
            "repair publication needs reconciliation"
        );
        fence
            .write()
            .await
            .retire()
            .unwrap()
            .acknowledge_after(async { Ok(()) })
            .await
            .unwrap();
        handle.read_exact(&mut byte).await.unwrap();
        assert_eq!(byte, plain[1..2]);
    }
    assert_eq!(
        server.body_commands(),
        fetched,
        "analysis reuses shared cache"
    );

    let node = vfs
        .lookup("content/tv/job/sub/b.mkv")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(node.size(), member.len() as u64);
    assert!(
        read_all(&vfs, &node).await == member,
        "multipart sequential"
    );
    vfs.sessions().set_tracing(Some(Tracing {
        until: std::time::Instant::now() + Duration::from_secs(60),
        capacity: 10_000,
    }));
    let mut reader = vfs.open(&node, origin()).await.unwrap().unwrap();
    let split = vol1.len() - 5 - 37;
    for (pos, len) in [
        (split - 3, 10),
        (5, 100),
        (split + 100, 50),
        (member.len() - 7, 7),
    ] {
        reader.seek(SeekFrom::Start(pos as u64)).await.unwrap();
        let mut buf = vec![0; len];
        reader.read_exact(&mut buf).await.unwrap();
        assert!(buf == member[pos..pos + len], "multipart read at {pos}");
    }
    assert_eq!(reader.read(&mut [0; 4]).await.unwrap(), 0, "end of file");
    // The open read is listed until closed; its trace outlives it.
    let open = vfs.sessions().open();
    assert_eq!(open.len(), 1);
    assert_eq!(
        (open[0].served(), open[0].pos()),
        (167, member.len() as u64)
    );
    drop(reader);
    assert!(vfs.sessions().open().is_empty());
    let traced = vfs.sessions().traced();
    let summary = traced[0].trace.as_ref().unwrap().summary();
    assert_eq!((traced.len(), summary.seeks), (1, 4));
    assert!(summary.served >= 4, "{summary:?}");

    let node = vfs.lookup("/content/tv/job/e.mkv").await.unwrap().unwrap();
    assert_eq!(node.size(), decrypted.len() as u64);
    assert!(
        read_all(&vfs, &node).await == decrypted,
        "encrypted sequential"
    );
    let mut reader = vfs.open(&node, origin()).await.unwrap().unwrap();
    for (pos, len) in [
        (split - 3, 10),
        (5, 100),
        (16, 16),
        (17, 40),
        (split + 100, 50),
        (decrypted.len() - 9, 9),
    ] {
        reader.seek(SeekFrom::Start(pos as u64)).await.unwrap();
        let mut buf = vec![0; len];
        reader.read_exact(&mut buf).await.unwrap();
        assert!(buf == decrypted[pos..pos + len], "encrypted read at {pos}");
    }
    assert_eq!(reader.read(&mut [0; 4]).await.unwrap(), 0, "end of file");
    drop(reader);
    let member_node = vfs
        .lookup("/content/tv/job/sub/b.mkv")
        .await
        .unwrap()
        .unwrap();
    for start in [0, 5, split - 3] {
        read_odd(&vfs, &member_node, start, &member).await;
        read_odd(&vfs, &node, start, &decrypted).await;
    }

    assert_eq!(
        names(&vfs, "/completed-symlinks/tv").await,
        ["job"],
        "only completed"
    );
    assert_eq!(
        vfs.lookup("/completed-symlinks/tv/pending").await.unwrap(),
        None
    );
    assert_eq!(
        names(&vfs, "/completed-symlinks/tv/job").await,
        ["a.mkv", "c.mkv", "e.mkv", "sub"]
    );
    let link = vfs
        .lookup("/completed-symlinks/tv/job/sub/b.mkv")
        .await
        .unwrap()
        .unwrap();
    let id = b.id.to_string();
    let shards: String = id.chars().take(5).flat_map(|c| [c, '/']).collect();
    let target = format!("/mnt/dysk/.ids/{shards}{id}");
    assert_eq!(link.kind(), Kind::Symlink);
    assert_eq!(
        String::from_utf8(read_all(&vfs, &link).await).unwrap(),
        target
    );

    let by_id = vfs
        .lookup(&target["/mnt/dysk".len()..])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_id, Node::IdFile(b.clone()));
    assert!(names(&vfs, &format!("/.ids/{shards}")).await.contains(&id));
    assert_eq!(names(&vfs, "/.ids/0").await.len(), 16);
    assert_eq!(
        vfs.lookup("/.ids/0/1").await.unwrap(),
        Some(Node::Shard("01".into()))
    );
    assert_eq!(
        vfs.lookup(&format!("/.ids/0/0/0/0/0/{id}")).await.unwrap(),
        None,
        "wrong shard"
    );

    assert_eq!(names(&vfs, "/nzbs").await, ["tv"]);
    let nzb = vfs.lookup("/nzbs/tv/next.nzb").await.unwrap().unwrap();
    assert_eq!(read_all(&vfs, &nzb).await, xml);
    assert_eq!(vfs.lookup("/content/../content").await.unwrap(), None);

    // A missing article plays as zeros and is reported once.
    vfs.set_gap_tolerance(false);
    let node = vfs.lookup("/content/tv/job/c.mkv").await.unwrap().unwrap();
    let mut expected = plain.clone();
    expected[ARTICLE..2 * ARTICLE].fill(0);
    assert!(read_all(&vfs, &node).await == expected, "zero-filled hole");
    assert_eq!(*faults.lock().unwrap(), [(c.id, 1, Fault::Missing)]);
    // A second open fills the hole it found without asking providers again.
    assert!(read_all(&vfs, &node).await == expected, "known hole");
    assert_eq!(faults.lock().unwrap().len(), 1);
    assert!(
        vfs.open_analysis(&c)
            .await
            .unwrap()
            .read_to_end(&mut Vec::new())
            .await
            .is_err(),
        "analysis never accepts playback filler"
    );
    assert_eq!(
        faults.lock().unwrap().len(),
        1,
        "analysis reports no faults"
    );
    // Updated metadata replaces what earlier opens of the file cached.
    let a_node = vfs.lookup("/content/tv/job/a.mkv").await.unwrap().unwrap();
    let mut moved = segments(&a_plain, plain.len());
    moved.items[2].id = "moved@test".into();
    let moved = FileMeta::Nzb(NzbFile {
        segments: moved,
        proof: None,
    });
    db.update_blob(a.meta_blob.unwrap(), &blob::encode_meta(&moved).unwrap())
        .await
        .unwrap();
    let mut updated = plain.clone();
    updated[2 * ARTICLE..3 * ARTICLE].fill(0);
    assert!(read_all(&vfs, &a_node).await == updated, "updated metadata");
    // Under the health caps, one of a few segments is too much of the file.
    vfs.set_gap_tolerance(true);
    let mut handle = vfs.open(&node, origin()).await.unwrap().unwrap();
    assert!(handle.read_to_end(&mut Vec::new()).await.is_err());

    // Hidden files vanish from every view of the tree.
    let status = HealthStatus {
        state: HealthState::Hidden,
        ..HealthStatus::default()
    };
    db.set_health(b.id, &status, Recheck::None).await.unwrap();
    assert_eq!(names(&vfs, "/content/tv/job/sub").await, [""; 0]);
    assert_eq!(vfs.lookup("/content/tv/job/sub/b.mkv").await.unwrap(), None);
    assert_eq!(
        vfs.lookup("/completed-symlinks/tv/job/sub/b.mkv")
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        vfs.lookup(&target["/mnt/dysk".len()..]).await.unwrap(),
        None
    );
    assert!(!names(&vfs, &format!("/.ids/{shards}")).await.contains(&id));
}

fn completed(job: &Item) -> HistoryEntry {
    HistoryEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: format!("{}.nzb", job.name),
        job_name: job.name.clone(),
        category: "tv".into(),
        status: JobStatus::Completed,
        total_bytes: 0,
        download_seconds: 0,
        fail_message: None,
        download_dir: Some(job.id),
        nzb_blob: None,
        storage: None,
        indexer_name: None,
        external_id: None,
    }
}

#[tokio::test]
async fn a_season_pack_shows_under_its_series_and_season() {
    let path = std::env::temp_dir().join(format!("infinidysk-vfs-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let job = Item::child(&tv, "Show.S01.1080p", ItemKind::Directory).unwrap();
    let season = Item::child(&job, "Season 01", ItemKind::Directory).unwrap();
    let e01 = Item::child(&season, "Show.Name.S01E01.1080p.mkv", ItemKind::NzbFile).unwrap();
    let e02 = Item::child(&season, "Show.Name.S01E02.1080p.mkv", ItemKind::NzbFile).unwrap();
    let srt = Item::child(&season, "Show.Name.S01E01.en.srt", ItemKind::NzbFile).unwrap();
    let cover = Item::child(&season, "cover.jpg", ItemKind::NzbFile).unwrap();
    let single = Item::child(&tv, "Single.S02E03.1080p", ItemKind::Directory).unwrap();
    let one = Item::child(&single, "Single.Show.S02E03.1080p.mkv", ItemKind::NzbFile).unwrap();
    db.insert(std::slice::from_ref(&tv), &[]).await.unwrap();
    db.add_history(
        &completed(&job),
        &[
            job.clone(),
            season.clone(),
            e01.clone(),
            e02.clone(),
            srt.clone(),
            cover.clone(),
        ],
        &[],
    )
    .await
    .unwrap();
    db.add_history(&completed(&single), &[single.clone(), one.clone()], &[])
        .await
        .unwrap();
    let vfs = Vfs::new(
        db.clone(),
        Arc::new(Client::new([])),
        Budget::new(1),
        0,
        "/mnt",
    );
    let pack = "/completed-symlinks/tv/Show.S01.1080p";
    let show = "/completed-symlinks/tv/Show.S01.1080p/Show Name/Season 01";

    assert_eq!(
        names(&vfs, pack).await,
        ["Show Name", "Season 01"],
        "the split, plus the release folder that still holds what it leaves alone"
    );
    assert_eq!(
        names(&vfs, &format!("{pack}/Season 01")).await,
        ["cover.jpg"]
    );
    assert_eq!(
        names(&vfs, &format!("{pack}/Show Name")).await,
        ["Season 01"]
    );
    assert_eq!(
        names(&vfs, show).await,
        [
            "Show Name S01E01.en.srt",
            "Show Name S01E01.mkv",
            "Show Name S01E02.mkv",
        ]
    );
    assert_eq!(
        vfs.lookup(&format!("{pack}/Season 01/Show.Name.S01E01.1080p.mkv"))
            .await
            .unwrap()
            .map(|node| node.name()),
        Some("Show.Name.S01E01.1080p.mkv".to_owned()),
        "a path an app already holds keeps answering while no listing shows it"
    );

    let episode = vfs
        .lookup(&format!("{show}/Show Name S01E01.mkv"))
        .await
        .unwrap()
        .unwrap();
    let target = vfs.id_link(e01.id);
    assert_eq!(episode.kind(), Kind::Symlink);
    assert_eq!(episode.size(), target.len() as u64);
    assert_eq!(
        String::from_utf8(read_all(&vfs, &episode).await).unwrap(),
        target
    );
    assert_eq!(
        vfs.link_path(&e01).await.unwrap(),
        format!("/mnt{show}/Show Name S01E01.mkv"),
        "the explorer reports where the file shows"
    );
    assert_eq!(
        vfs.link_path(&cover).await.unwrap(),
        format!("/mnt{pack}/Season 01/cover.jpg")
    );
    assert_eq!(
        names(&vfs, "/completed-symlinks/tv/Single.S02E03.1080p").await,
        ["Single.Show.S02E03.1080p.mkv"],
        "a release of one episode keeps today's layout"
    );

    // The setting off shows the release layout again.
    vfs.set_season_pack_split(false);
    assert_eq!(names(&vfs, pack).await, ["Season 01"]);
    assert_eq!(
        vfs.lookup(&format!("{pack}/Show Name/Season 01/Show Name S01E01.mkv"))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        vfs.lookup(&format!("{show}/Show Name S01E01.mkv"))
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        vfs.link_path(&e01).await.unwrap(),
        format!("/mnt{pack}/Season 01/Show.Name.S01E01.1080p.mkv")
    );
    vfs.set_season_pack_split(true);

    // An app that deleted an episode takes it out of both layouts.
    assert!(vfs.delete_link(&episode).await);
    assert_eq!(
        names(&vfs, show).await,
        ["Show Name S01E01.en.srt", "Show Name S01E02.mkv"]
    );
    assert_eq!(
        vfs.lookup(&format!("{pack}/Season 01/Show.Name.S01E01.1080p.mkv"))
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn deleted_completed_links_hide_without_changing_what_is_stored() {
    let path = std::env::temp_dir().join(format!("infinidysk-vfs-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let job = Item::child(&tv, "job", ItemKind::Directory).unwrap();
    let sub = Item::child(&job, "sub", ItemKind::Directory).unwrap();
    let a = Item::child(&job, "a.mkv", ItemKind::NzbFile).unwrap();
    let b = Item::child(&job, "b.mkv", ItemKind::NzbFile).unwrap();
    let c = Item::child(&sub, "c.mkv", ItemKind::NzbFile).unwrap();
    let other = Item::child(&tv, "other", ItemKind::Directory).unwrap();
    db.insert(std::slice::from_ref(&tv), &[]).await.unwrap();
    let history = completed(&job);
    db.add_history(&history, &[job.clone(), sub, a.clone(), b, c], &[])
        .await
        .unwrap();
    db.add_history(&completed(&other), std::slice::from_ref(&other), &[])
        .await
        .unwrap();
    let start = || {
        Vfs::new(
            db.clone(),
            Arc::new(Client::new([])),
            Budget::new(1),
            0,
            "/mnt",
        )
    };
    let vfs = start();
    let mut listings = db.subscribe_listings();
    let mut hidden = || match listings.try_recv() {
        Ok(ListingChange::Link(path)) => Some(path),
        Ok(other) => panic!("unexpected {other:?}"),
        Err(_) => None,
    };
    let node = |path: &'static str| {
        let vfs = &vfs;
        async move { vfs.lookup(path).await.unwrap() }
    };

    // Moving a link out: the app links the new path, then deletes the old one.
    let link = node("/completed-symlinks/tv/job/a.mkv").await.unwrap();
    assert!(vfs.delete_link(&link).await);
    assert_eq!(hidden().as_deref(), Some("/content/tv/job/a.mkv"));
    assert_eq!(hidden(), None);
    assert_eq!(node("/completed-symlinks/tv/job/a.mkv").await, None);
    assert_eq!(
        names(&vfs, "/completed-symlinks/tv/job").await,
        ["b.mkv", "sub"]
    );
    assert!(node("/content/tv/job/a.mkv").await.is_some());
    let target = vfs.id_link(a.id);
    assert!(vfs.lookup(&target["/mnt".len()..]).await.unwrap().is_some());

    // Then the job folder; everything below it goes with it.
    let folder = node("/completed-symlinks/tv/job").await.unwrap();
    assert!(vfs.delete_link(&folder).await);
    assert_eq!(hidden().as_deref(), Some("/content/tv/job"));
    assert_eq!(node("/completed-symlinks/tv/job").await, None);
    assert_eq!(node("/completed-symlinks/tv/job/b.mkv").await, None);
    assert_eq!(node("/completed-symlinks//tv/job/sub/c.mkv").await, None);
    assert_eq!(names(&vfs, "/completed-symlinks/tv").await, ["other"]);
    assert!(node("/content/tv/job/sub/c.mkv").await.is_some());
    assert!(db.history_entry(history.id).await.unwrap().is_some());

    // Only a download's links and folders can go.
    for path in [
        "/completed-symlinks/tv",
        "/completed-symlinks",
        "/content/tv/other",
    ] {
        assert!(!vfs.delete_link(&node(path).await.unwrap()).await, "{path}");
    }
    assert_eq!(hidden(), None, "a refused delete hides nothing");
    assert!(node("/completed-symlinks/tv").await.is_some());

    // A restart shows them again, until the history row goes.
    let restarted = start();
    assert_eq!(
        names(&restarted, "/completed-symlinks/tv").await,
        ["job", "other"]
    );
    assert!(
        restarted
            .lookup("/completed-symlinks/tv/job/a.mkv")
            .await
            .unwrap()
            .is_some()
    );
    db.delete_history(&[history.id]).await.unwrap();
    assert_eq!(names(&restarted, "/completed-symlinks/tv").await, ["other"]);
    assert_eq!(
        restarted
            .lookup("/completed-symlinks/tv/job")
            .await
            .unwrap(),
        None
    );

    // The hides lift when the history row goes: a later download under the same folder
    // shows again on the same instance, the hide does not get stuck. The watcher lifts
    // asynchronously and announces each path that shows again, so wait for the
    // announcements instead of reading the tree first; their order is arbitrary.
    db.add_history(&completed(&job), &[], &[]).await.unwrap();
    let mut lifted = [
        next_link(&mut listings).await,
        next_link(&mut listings).await,
    ];
    lifted.sort();
    assert_eq!(lifted, ["/content/tv/job", "/content/tv/job/a.mkv"]);
    assert!(
        vfs.lookup("/completed-symlinks/tv/job/a.mkv")
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        names(&vfs, "/completed-symlinks/tv").await,
        ["job", "other"]
    );
}

/// Two releases of one logical file: release A's later articles are missing from the
/// server, release B carries the full bytes. A running read of A swaps to B mid-stream
/// at its cursor and the player sees a continuous file (#61).
#[tokio::test]
async fn a_running_stream_swaps_to_another_release_mid_stream() {
    let data_a = vec![b'A'; 3 * ARTICLE];
    let data_b = vec![b'B'; 3 * ARTICLE];
    let arts_a = post("a", "rel-a", &data_a, ARTICLE);
    let arts_b = post("b", "rel-b", &data_b, ARTICLE);
    // The server has A's first article only; the rest of A is gone (430).
    let server = LoopbackServer::start([arts_a[0].clone()].into_iter().chain(arts_b.clone()))
        .await
        .unwrap();

    let path = std::env::temp_dir().join(format!("infinidysk-vfs-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let job = Item::child(&tv, "job", ItemKind::Directory).unwrap();
    let meta_a = FileMeta::Nzb(NzbFile {
        segments: segments(&arts_a, data_a.len()),
        proof: None,
    });
    let meta_b = FileMeta::Nzb(NzbFile {
        segments: segments(&arts_b, data_b.len()),
        proof: None,
    });
    let mut blobs = Vec::new();
    let a = file(&job, "a.mkv", &meta_a, &mut blobs);
    let b = file(&job, "b.mkv", &meta_b, &mut blobs);
    let blobs: Vec<(BlobId, &[u8])> = blobs
        .iter()
        .map(|(id, data)| (*id, data.as_slice()))
        .collect();
    db.insert(&[tv, job, a.clone(), b.clone()], &blobs)
        .await
        .unwrap();

    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let pool = Pool::new(
        endpoint,
        PoolConfig {
            max_connections: 4,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        },
        Downloads::new(32),
    )
    .unwrap();
    let client = Client::new([Provider {
        pool,
        key: String::new(),
        name: String::new(),
        priority: 0,
        backbone: None,
    }]);
    let vfs = Vfs::new(
        db.clone(),
        Arc::new(client),
        Budget::new(1 << 20),
        1 << 20,
        "/mnt/dysk/",
    )
    .with_repair_publisher();

    let node_a = vfs.lookup("/content/tv/job/a.mkv").await.unwrap().unwrap();
    let mut handle = vfs.open(&node_a, origin()).await.unwrap().unwrap();
    let mut head = vec![0; ARTICLE];
    handle.read_exact(&mut head).await.unwrap();
    assert_eq!(head, data_a[..ARTICLE], "served release A before the swap");
    assert_eq!(
        vfs.read_position(a.id),
        Some(ARTICLE as u64),
        "the failover can read where the reader stands (#742)"
    );

    assert!(vfs.failover_to(a.id, b.id), "the open stream has an inbox");
    let mut rest = Vec::new();
    handle.read_to_end(&mut rest).await.unwrap();
    assert_eq!(
        rest,
        data_b[ARTICLE..],
        "after the swap the same handle continues with release B at its cursor"
    );
    assert_eq!(
        handle.stream_position().await.unwrap(),
        (3 * ARTICLE) as u64
    );

    // Nobody reads the old item anymore: no inbox, no swap.
    drop(handle);
    assert!(!vfs.failover_to(a.id, b.id));
}

/// The next deleted completed link or folder that hid or shows again.
async fn next_link(listings: &mut tokio::sync::broadcast::Receiver<ListingChange>) -> String {
    loop {
        match tokio::time::timeout(Duration::from_secs(10), listings.recv()).await {
            Ok(Ok(ListingChange::Link(path))) => return path,
            Ok(Ok(_)) => {}
            other => panic!("no link change: {other:?}"),
        }
    }
}

#[tokio::test]
async fn deleted_completed_links_stay_hidden_until_their_history_goes() {
    let path = std::env::temp_dir().join(format!("infinidysk-vfs-{}.sqlite", ItemId::new()));
    let db = Db::connect(&format!("sqlite:{}", path.display()))
        .await
        .unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let job = Item::child(&tv, "job", ItemKind::Directory).unwrap();
    let a = Item::child(&job, "a.mkv", ItemKind::NzbFile).unwrap();
    let b = Item::child(&job, "b.mkv", ItemKind::NzbFile).unwrap();
    let other = Item::child(&tv, "other", ItemKind::Directory).unwrap();
    let c = Item::child(&other, "c.mkv", ItemKind::NzbFile).unwrap();
    db.insert(std::slice::from_ref(&tv), &[]).await.unwrap();
    db.add_history(&completed(&job), &[job.clone(), a, b], &[])
        .await
        .unwrap();
    let other_history = completed(&other);
    db.add_history(&other_history, &[other, c], &[])
        .await
        .unwrap();
    let vfs = Vfs::new(
        db.clone(),
        Arc::new(Client::new([])),
        Budget::new(1),
        0,
        "/mnt",
    );
    let mut listings = db.subscribe_listings();
    for (link, content) in [
        ("/completed-symlinks/tv/job/a.mkv", "/content/tv/job/a.mkv"),
        (
            "/completed-symlinks/tv/other/c.mkv",
            "/content/tv/other/c.mkv",
        ),
    ] {
        let node = vfs.lookup(link).await.unwrap().unwrap();
        assert!(vfs.delete_link(&node).await);
        assert_eq!(next_link(&mut listings).await, content);
    }

    // One job's history row goes: only its link shows again. The same check found the
    // other job still in history, so its link stays hidden however long its import takes.
    db.delete_history(&[other_history.id]).await.unwrap();
    assert_eq!(next_link(&mut listings).await, "/content/tv/other/c.mkv");
    assert_eq!(
        vfs.lookup("/completed-symlinks/tv/job/a.mkv")
            .await
            .unwrap(),
        None
    );
    assert_eq!(names(&vfs, "/completed-symlinks/tv/job").await, ["b.mkv"]);

    // The job comes back as a new download into the same folder: its links show again.
    let again = HistoryEntry {
        id: JobId::new(),
        ..completed(&job)
    };
    db.add_history(&again, &[], &[]).await.unwrap();
    assert_eq!(next_link(&mut listings).await, "/content/tv/job/a.mkv");
    assert!(
        vfs.lookup("/completed-symlinks/tv/job/a.mkv")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn legacy_paths_resolve_lookup_only_with_usage_counting_and_native_precedence() {
    use std::sync::atomic::{AtomicU64, Ordering};

    let data = Corpus::generate(1025, 2, ARTICLE).data;
    let articles = post("legacy", "1.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let pool = Pool::new(
        endpoint,
        PoolConfig {
            max_connections: 2,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        },
        Downloads::new(4),
    )
    .unwrap();
    let client = Arc::new(Client::new([Provider {
        pool,
        key: "p".into(),
        name: "p".into(),
        priority: 0,
        backbone: None,
    }]));

    let db = Db::connect("sqlite::memory:").await.unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let tv = Item::child(&content, "tv", ItemKind::Directory).unwrap();
    let release = Item::child(&tv, "1", ItemKind::Directory).unwrap();
    let meta = FileMeta::Nzb(NzbFile {
        segments: segments(&articles, data.len()),
        proof: None,
    });
    let mut blobs = Vec::new();
    let mut media = file(&release, "1.mkv", &meta, &mut blobs);
    // A fixed id shows that the native `/.ids` path keeps working beside `legacy_paths`.
    let preserved: ItemId = "0190a6f2-0c3e-7d4b-8a1f-123456789abc".parse().unwrap();
    media.id = preserved;

    let blob_refs: Vec<(BlobId, &[u8])> = blobs.iter().map(|(id, b)| (*id, b.as_slice())).collect();
    db.import_items_with_legacy_paths(
        &[
            (tv, HealthStatus::default()),
            (release, HealthStatus::default()),
            (media.clone(), HealthStatus::default()),
        ],
        &blob_refs,
        &[
            ("tv/1/inner/1.mkv".to_owned(), media.id),
            // These two start with a native root: `lookup` never resolves them, but
            // `lookup_legacy_stream` does, for `/api/files/stream`.
            ("content/4/14.mkv".to_owned(), media.id),
            ("README/1.mkv".to_owned(), media.id),
        ],
    )
    .await
    .unwrap();

    let vfs = Vfs::new(db.clone(), client, Budget::new(1 << 20), 1 << 20, "/mnt");

    // Flag off: neither the paths nor their synthetic folders resolve.
    assert!(!vfs.legacy_paths_enabled());
    assert_eq!(vfs.lookup("/tv").await.unwrap(), None);
    assert_eq!(vfs.lookup("/tv/1/inner/1.mkv").await.unwrap(), None);
    let ids_node = vfs
        .lookup(&format!("/{}", preserved.ids_path()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read_all(&vfs, &ids_node).await, data);

    let uses = Arc::new(AtomicU64::new(0));
    vfs.set_legacy_paths(Some(Arc::clone(&uses)));
    assert!(vfs.legacy_paths_enabled());

    // Listings never show legacy roots.
    let root_names = names(&vfs, "/").await;
    assert!(!root_names.contains(&"tv".to_owned()), "{root_names:?}");

    // Synthetic folders resolve at any depth, list empty and do not count as uses.
    for (path, expected_name) in [("/tv", "tv"), ("/tv/1", "1"), ("/tv/1/inner", "inner")] {
        let dir = vfs.lookup(path).await.unwrap().unwrap();
        assert_eq!(dir, Node::LegacyDir(expected_name.to_owned()));
        assert_eq!(dir.kind(), Kind::Dir);
        assert_eq!(vfs.list(&dir).await.unwrap(), Vec::<Node>::new());
    }
    assert_eq!(uses.load(Ordering::Relaxed), 0);

    // The leaf resolves, counts one use and streams the exact bytes.
    let leaf = vfs.lookup("/tv/1/inner/1.mkv").await.unwrap().unwrap();
    assert!(matches!(leaf, Node::LegacyFile(_)));
    assert_eq!(leaf.kind(), Kind::File);
    assert_eq!(leaf.size(), data.len() as u64);
    assert_eq!(uses.load(Ordering::Relaxed), 1);
    assert_eq!(read_all(&vfs, &leaf).await, data);

    // Native roots win over colliding legacy paths.
    assert_eq!(vfs.lookup("/content/4/14.mkv").await.unwrap(), None);
    assert_eq!(vfs.lookup("/README").await.unwrap(), Some(Node::Readme));
    assert_eq!(vfs.lookup("/README/1.mkv").await.unwrap(), None);
    // The stream lookup reaches them and leaves the symlink counter alone.
    let stream_node = vfs
        .lookup_legacy_stream("/content/4/14.mkv")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read_all(&vfs, &stream_node).await, data);
    assert_eq!(uses.load(Ordering::Relaxed), 1);
    // A NUL byte or a relative step never resolves.
    assert_eq!(vfs.lookup_legacy_stream("/tv/\0/x").await.unwrap(), None);
    assert_eq!(
        vfs.lookup_legacy_stream("/tv/../tv/1/inner/1.mkv")
            .await
            .unwrap(),
        None
    );
    assert_eq!(vfs.lookup_legacy_stream("/").await.unwrap(), None);

    // Deleting the item cascades its paths, moves `legacy_epoch` and drops the folders.
    db.delete_item(media.id).await.unwrap();
    assert_eq!(vfs.lookup("/tv/1/inner/1.mkv").await.unwrap(), None);
    assert_eq!(vfs.lookup("/tv/1/inner").await.unwrap(), None);
    assert_eq!(vfs.lookup("/tv").await.unwrap(), None);

    // Turning the flag off disables the fallback live.
    vfs.set_legacy_paths(None);
    assert!(!vfs.legacy_paths_enabled());
}

#[tokio::test]
async fn forwarded_results_are_served_read_only_from_the_external_folder() {
    let base = std::env::temp_dir().join(format!("infinidysk-fwd-{}", ItemId::new()));
    let root = base.join("done");
    let job_dir = root.join("tv").join("Show.S01");
    std::fs::create_dir_all(job_dir.join("Sub")).unwrap();
    std::fs::write(job_dir.join("a.mkv"), b"0123456789").unwrap();
    std::fs::write(job_dir.join("Sub").join("b.srt"), b"sub").unwrap();
    std::fs::write(base.join("secret.txt"), b"secret").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(base.join("secret.txt"), job_dir.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(&base, job_dir.join("up")).unwrap();
    }

    let db = Db::connect("sqlite::memory:").await.unwrap();
    let mut history = HistoryEntry {
        id: JobId::new(),
        created_at: 1,
        file_name: "Show.S01.nzb".into(),
        job_name: "Show.S01".into(),
        category: "tv".into(),
        status: JobStatus::Completed,
        total_bytes: 0,
        download_seconds: 0,
        fail_message: None,
        download_dir: None,
        nzb_blob: None,
        storage: Some(job_dir.display().to_string()),
        indexer_name: None,
        external_id: Some("ext1".into()),
    };
    db.add_history(&history, &[], &[]).await.unwrap();
    // A job outside the folder is never served.
    history.id = JobId::new();
    history.job_name = "Escape".into();
    history.storage = Some(base.display().to_string());
    db.add_history(&history, &[], &[]).await.unwrap();

    let vfs = Vfs::new(
        db.clone(),
        Arc::new(Client::new([])),
        Budget::new(1),
        0,
        "/mnt",
    );
    assert!(
        vfs.lookup("/forwarded").await.unwrap().is_none(),
        "off by default"
    );
    assert!(!names(&vfs, "/").await.contains(&"forwarded".to_owned()));

    vfs.set_external_root(Some(root.clone()));
    assert!(names(&vfs, "/").await.contains(&"forwarded".to_owned()));
    assert_eq!(names(&vfs, "/forwarded").await, ["tv"]);
    assert_eq!(names(&vfs, "/forwarded/tv").await, ["Show.S01"]);
    assert_eq!(
        names(&vfs, "/forwarded/tv/Show.S01").await,
        ["Sub", "a.mkv"],
        "symlinks are not listed"
    );
    let file = vfs
        .lookup("/forwarded/tv/Show.S01/a.mkv")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((file.kind(), file.size()), (Kind::File, 10));
    assert_eq!(read_all(&vfs, &file).await, b"0123456789");
    read_odd(&vfs, &file, 3, b"0123456789").await;
    let nested = vfs
        .lookup("/forwarded/tv/Show.S01/Sub/b.srt")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(read_all(&vfs, &nested).await, b"sub");

    for path in [
        "/forwarded/tv/Escape",
        "/forwarded/tv/Escape/secret.txt",
        "/forwarded/tv/Show.S01/link.txt",
        "/forwarded/tv/Show.S01/up/secret.txt",
        "/forwarded/tv/Show.S01/../../../secret.txt",
        "/forwarded/other",
        "/forwarded/tv/Missing",
    ] {
        assert!(vfs.lookup(path).await.unwrap().is_none(), "{path}");
    }

    vfs.set_external_root(None);
    assert!(vfs.lookup("/forwarded/tv").await.unwrap().is_none());
    std::fs::remove_dir_all(&base).unwrap();
}

#[tokio::test]
async fn fuse_reads_wait_for_whole_articles_while_webdav_streams_partial_bytes() {
    use infinidysk_testkit::Impairment;

    const SIZE: usize = 256 * 1024;
    let corpus = Corpus::generate(1025, 1, SIZE);
    let key = b"pcrc32=";
    let wire = &corpus.articles[0].wire;
    let at = wire.windows(key.len()).rposition(|w| w == key).unwrap() + key.len();
    let good = &wire[at..at + 8];
    let other = Corpus::generate(7, 1, SIZE).articles[0].wire.clone();
    let other_at = other.windows(key.len()).rposition(|w| w == key).unwrap() + key.len();
    let mut first = corpus.articles.clone();
    first[0].wire = [&other[..other_at], good, &other[other_at + 8..]].concat();

    let slow = Impairment {
        bandwidth: Some(SIZE as u64),
        ..Impairment::default()
    };
    let primary = LoopbackServer::start_impaired(first, slow).await.unwrap();
    let backup = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();

    let make_client = || {
        let downloads = Downloads::new(8);
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        let pool_for = |server: &LoopbackServer| {
            let endpoint = Endpoint::new(
                "127.0.0.1",
                server.addr().port(),
                TlsMode::Plain,
                None,
                Duration::from_secs(5),
            )
            .unwrap();
            Pool::new(endpoint, config, Arc::clone(&downloads)).unwrap()
        };
        Arc::new(Client::new([
            Provider {
                pool: pool_for(&primary),
                key: "primary".into(),
                name: String::new(),
                priority: 0,
                backbone: None,
            },
            Provider {
                pool: pool_for(&backup),
                key: "backup".into(),
                name: String::new(),
                priority: 1,
                backbone: None,
            },
        ]))
    };

    let meta = FileMeta::Nzb(NzbFile {
        segments: Segments {
            items: vec![Segment {
                id: corpus.articles[0].message_id.clone(),
                size: u32::try_from(SIZE).unwrap(),
                fallbacks: Vec::new(),
            }],
            sizes_trusted: true,
            ..Segments::default()
        },
        proof: None,
    });

    // Give FUSE and WebDAV independent cold caches so the first run cannot hide the second.
    for delivery in [Delivery::Fuse, Delivery::WebDav] {
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
        let mut blobs = Vec::new();
        let item = file(&content, "clip.mkv", &meta, &mut blobs);
        let blob_refs: Vec<(BlobId, &[u8])> =
            blobs.iter().map(|(id, b)| (*id, b.as_slice())).collect();
        db.insert(std::slice::from_ref(&item), &blob_refs)
            .await
            .unwrap();
        let vfs = Vfs::new(
            db,
            make_client(),
            Budget::new(4 * SIZE),
            SIZE as u64,
            "/mnt",
        )
        .with_cache(Arc::new(Cache::new(true, 4 * SIZE as u64)));
        let node = Node::Item(item);
        let mut handle = vfs
            .open(
                &node,
                Origin {
                    delivery,
                    client: "test".into(),
                    player: None,
                },
            )
            .await
            .unwrap()
            .unwrap();
        let mut head = vec![0; 1024];
        let n = handle.read(&mut head).await.unwrap();
        assert!(n > 0);
        let mut rest = Vec::new();
        if delivery == Delivery::Fuse {
            handle.read_to_end(&mut rest).await.unwrap();
            assert_eq!([&head[..n], &rest[..]].concat(), corpus.data);
            drop(handle);
        } else {
            let error = handle.read_to_end(&mut rest).await.unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            drop(handle);
        }
    }
}

#[tokio::test]
async fn fuse_repair_reload_preserves_whole_article_reads() {
    let corpus = Corpus::generate(1025, 2, ARTICLE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let pool = Pool::new(
        endpoint,
        PoolConfig {
            max_connections: 2,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        },
        Downloads::new(8),
    )
    .unwrap();
    let client = Arc::new(Client::new([Provider {
        pool,
        key: "p".into(),
        name: String::new(),
        priority: 0,
        backbone: None,
    }]));

    let db = Db::connect("sqlite::memory:").await.unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let nzb = BlobId::new();
    let meta = FileMeta::Nzb(NzbFile {
        segments: segments(&corpus.articles, corpus.data.len()),
        proof: None,
    });
    let mut blobs = vec![(nzb, b"nzb".to_vec())];
    let mut item = file(&content, "reloaded.mkv", &meta, &mut blobs);
    item.nzb_blob = Some(nzb);
    let blob_refs: Vec<(BlobId, &[u8])> = blobs.iter().map(|(id, b)| (*id, b.as_slice())).collect();
    db.insert(std::slice::from_ref(&item), &blob_refs)
        .await
        .unwrap();

    let vfs = Vfs::new(db, client, Budget::new(1 << 20), 0, "/mnt").with_repair_publisher();
    let node = Node::Item(item);
    let mut handle = vfs
        .open(
            &node,
            Origin {
                delivery: Delivery::Fuse,
                client: "test".into(),
                player: None,
            },
        )
        .await
        .unwrap()
        .unwrap();
    let mut first = vec![0; ARTICLE];
    handle.read_exact(&mut first).await.unwrap();
    assert_eq!(first, corpus.data[..ARTICLE]);

    // Retire the open reader so LiveReader reloads through Opened::build on the next read.
    let publication = vfs.begin_publication(nzb, &[]).unwrap();
    let mut writers = publication.writers().await;
    infinidysk_vfs::WriteLease::arm(&mut writers)
        .retire()
        .unwrap()
        .acknowledge_after(async { Ok(()) })
        .await
        .unwrap();
    drop(writers);
    drop(publication);

    let (arrived, release) = server.hold_trailer(&corpus.articles[1].message_id);
    let mut chunk = vec![0; 64];
    let n = {
        let mut read = std::pin::pin!(handle.read(&mut chunk));
        tokio::select! {
            result = &mut read => panic!("reloaded FUSE read returned before trailer release: {result:?}"),
            arrived = tokio::time::timeout(Duration::from_secs(5), arrived) => {
                arrived.expect("reloaded FUSE reader sent data lines").unwrap();
            }
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut read)
                .await
                .is_err(),
            "reloaded FUSE reader must still wait for the trailer"
        );
        let _ = release.send(());
        tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .expect("reloaded FUSE read finishes after trailer release")
            .unwrap()
    };
    let mut rest = chunk[..n].to_vec();
    handle.read_to_end(&mut rest).await.unwrap();
    assert_eq!(rest, corpus.data[ARTICLE..]);
    drop(handle);
}

async fn read_unpublished(meta: &FileMeta, client: &Arc<Client>) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut reader = infinidysk_vfs::open_with_client(meta, client).unwrap();
    reader.read_to_end(&mut out).await?;
    Ok(out)
}

/// A derived volume (#1217) is served only if its own headers hold what was derived. A
/// volume that does not condemns the layout; a fetch that fails says nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_derived_volume_that_does_not_check_out_is_not_served() {
    use infinidysk_core::Unverified;

    const SIZE: usize = 8 * 1024;
    let corpus = Corpus::generate(31, 1, SIZE);
    let server = LoopbackServer::start(corpus.articles.clone())
        .await
        .unwrap();
    let client_for = |port: u16| {
        let downloads = Downloads::new(4);
        let config = PoolConfig {
            max_connections: 2,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        let endpoint = Endpoint::new(
            "127.0.0.1",
            port,
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        Arc::new(Client::new([Provider {
            pool: Pool::new(endpoint, config, downloads).unwrap(),
            key: "primary".into(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]))
    };
    let layout = |id: &str| {
        let unverified = Arc::new(Unverified::new("generic.mkv".into(), 0..1));
        let part = FilePart {
            segments: Segments {
                items: vec![Segment {
                    id: id.to_owned(),
                    size: u32::try_from(SIZE).unwrap(),
                    fallbacks: Vec::new(),
                }],
                sizes_trusted: true,
                ..Segments::default()
            },
            offset: 0,
            data: ByteRange { start: 0, end: 100 },
            split_after: false,
            proof: None,
        };
        let meta = FileMeta::Multipart(MultipartFile {
            parts: vec![part],
            crypt: None,
            unverified: Some(Arc::clone(&unverified)),
        });
        (meta, unverified)
    };
    let client = client_for(server.addr().port());

    // An article that is not a RAR volume, and one no provider has.
    for id in [corpus.articles[0].message_id.as_str(), "gone@x"] {
        let (meta, unverified) = layout(id);
        assert!(read_unpublished(&meta, &client).await.is_err(), "{id}");
        assert!(unverified.failed(), "{id}");
        assert!(
            read_unpublished(&meta, &client).await.is_err(),
            "{id} again"
        );
    }

    // Nothing listens here: the volume may well be right.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let (meta, unverified) = layout(&corpus.articles[0].message_id);
    assert!(read_unpublished(&meta, &client_for(closed)).await.is_err());
    assert!(!unverified.failed());
    assert!(unverified.needs_check(0));
}

/// #1373 through the path playback takes: the reader `Vfs::open` builds.
#[tokio::test]
async fn an_opened_matroska_file_serves_a_missing_article_as_void_elements() {
    use infinidysk_core::mkv_voids;

    fn el(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let size = u32::try_from(payload.len()).unwrap() | 0x1000_0000;
        [id, &size.to_be_bytes(), payload].concat()
    }
    let mut data = el(&[0x1A, 0x45, 0xDF, 0xA3], &[0x55; 20]);
    // Long enough that one article stays under the damage cap.
    for c in 0..80_u8 {
        let mut children = el(&[0xE7], &[c]);
        for b in 0..6_u8 {
            let mut block = vec![0x81, 0, b, 0x80];
            block.extend([0x42; 700]);
            children.extend(el(&[0xA3], &block));
        }
        data.extend(el(&[0x1F, 0x43, 0xB6, 0x75], &children));
    }
    let gap = 3 * ARTICLE..4 * ARTICLE;

    let articles = post("voids", "1.mkv", &data, ARTICLE);
    let server = LoopbackServer::start(articles.clone()).await.unwrap();
    let endpoint = Endpoint::new(
        "127.0.0.1",
        server.addr().port(),
        TlsMode::Plain,
        None,
        Duration::from_secs(5),
    )
    .unwrap();
    let pool = Pool::new(
        endpoint,
        PoolConfig {
            max_connections: 2,
            pipeline_depth: 2,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        },
        Downloads::new(4),
    )
    .unwrap();
    let client = Arc::new(Client::new([Provider {
        pool,
        key: "p".into(),
        name: "p".into(),
        priority: 0,
        backbone: None,
    }]));

    let db = Db::connect("sqlite::memory:").await.unwrap();
    let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
    let release = Item::child(&content, "r", ItemKind::Directory).unwrap();
    let mut holed = segments(&articles, data.len());
    holed.items[3].id = "gone@test".into();
    let meta = FileMeta::Nzb(NzbFile {
        segments: holed,
        proof: None,
    });
    let mut blobs = Vec::new();
    let media = file(&release, "1.mkv", &meta, &mut blobs);
    let blob_refs: Vec<(BlobId, &[u8])> = blobs.iter().map(|(id, b)| (*id, b.as_slice())).collect();
    db.import_items_with_legacy_paths(
        &[
            (release, HealthStatus::default()),
            (media, HealthStatus::default()),
        ],
        &blob_refs,
        &[],
    )
    .await
    .unwrap();

    let vfs = Vfs::new(db, client, Budget::new(1 << 20), 1 << 20, "/mnt");
    let node = vfs.lookup("/content/r/1.mkv").await.unwrap().unwrap();

    let cluster = mkv_voids::last_cluster(&data[..gap.start]).unwrap();
    let planned = mkv_voids::plan(&data[cluster..gap.start], ARTICLE, &data[gap.end..]).unwrap();
    assert!(planned.contains(&0xEC));
    let mut expected = data.clone();
    expected[gap].copy_from_slice(&planned);
    assert_eq!(read_all(&vfs, &node).await, expected);
}
