//! Direct play reads only the first two and the last volume of a long stored RAR5 set and
//! derives the ones between (#1217).

use super::*;

use infinidysk_core::MultipartFile;

const VOLUMES: usize = 40;
const ARTICLE: usize = 4 << 10;

fn set() -> Vec<(String, Vec<u8>)> {
    let video = mkv(VOLUMES * 3 * ARTICLE, 5);
    rar5_set("Clip.mkv", &video, VOLUMES)
        .into_iter()
        .enumerate()
        .map(|(i, v)| (format!("k3j9x0q2.part{:02}.rar", i + 1), v))
        .collect()
}

/// The inspection a direct play runs, and the BODY requests it made. `posted` can change
/// the NZB and articles first.
async fn inspect(
    xml: &[u8],
    articles: Vec<Article>,
    derive_volumes: bool,
) -> (MultipartFile, usize) {
    let server = LoopbackServer::start(articles).await.unwrap();
    let path = std::env::temp_dir().join(format!("infinidysk-queue-{}.sqlite", ItemId::new()));
    let (_queue, client) = queue_budgeted(&[&server], &path, 5, 32).await;
    let nzb = infinidysk_queue::nzb::parse(xml).unwrap();
    let rules = infinidysk_queue::import::Rules {
        check_percent: 0,
        derive_volumes,
        ..Default::default()
    };
    let imported = infinidysk_queue::import::import(
        &client,
        &nzb,
        "job",
        "tv",
        &rules,
        None,
        Arc::default(),
        None,
        None,
        false,
        &[],
        std::collections::HashSet::new(),
    )
    .await
    .unwrap();
    let infinidysk_queue::import::Imported::Files { outputs, .. } = imported else {
        panic!("a RAR set yields files");
    };
    let [output] = &outputs[..] else {
        panic!("one member, got {}", outputs.len());
    };
    let FileMeta::Multipart(member) = &output.meta else {
        panic!("a stored member is multipart");
    };
    (member.clone(), server.body_commands())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_stored_set_is_derived_from_its_first_volumes() {
    let files = set();
    let (xml, articles) = post_files(&files, ARTICLE);
    let (whole, read_whole) = inspect(&xml, articles.clone(), false).await;
    assert!(whole.unverified.is_none());
    assert!(read_whole >= 2 * VOLUMES, "{read_whole}");

    let (derived, read) = inspect(&xml, articles, true).await;
    assert!(read <= 6, "{read} bodies");
    // The same layout as the one every volume was read for.
    assert_eq!(derived.parts, whole.parts);
    let unverified = derived.unverified.expect("derived volumes need a check");
    assert_eq!(unverified.member, "Clip.mkv");
    assert_eq!(unverified.parts, 2..VOLUMES - 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_set_that_does_not_look_uniform_is_read_whole() {
    // A middle volume posted in other articles.
    let files = set();
    let mut articles = Vec::new();
    let mut posted = Vec::new();
    for (i, (name, v)) in files.iter().enumerate() {
        let article = if i == 7 { ARTICLE / 2 } else { ARTICLE };
        let parts = post(&format!("v{i}"), name, v, article);
        articles.extend(parts.iter().cloned());
        posted.push((name.clone(), parts, v.len(), article));
    }
    let xml = nzb(&posted
        .iter()
        .map(|(n, a, len, article)| (n.as_str(), a.as_slice(), *len, *article))
        .collect::<Vec<_>>());
    let (member, read) = inspect(&xml, articles, true).await;
    assert!(member.unverified.is_none());
    assert!(read >= 2 * VOLUMES, "{read}");

    // A large file under a random name may be the video itself.
    let mut with_other = set();
    with_other.push(("q7w3e9r1t5".to_owned(), mkv(VOLUMES * 3 * ARTICLE, 6)));
    let (xml, articles) = post_files(&with_other, ARTICLE);
    let server = LoopbackServer::start(articles).await.unwrap();
    let path = std::env::temp_dir().join(format!("infinidysk-queue-{}.sqlite", ItemId::new()));
    let (_queue, client) = queue_budgeted(&[&server], &path, 5, 32).await;
    let nzb = infinidysk_queue::nzb::parse(&xml).unwrap();
    let progress = Arc::new(infinidysk_queue::import::Progress::default());
    let rules = infinidysk_queue::import::Rules {
        check_percent: 0,
        derive_volumes: true,
        ..Default::default()
    };
    infinidysk_queue::import::import(
        &client,
        &nzb,
        "job",
        "tv",
        &rules,
        None,
        progress,
        None,
        None,
        false,
        &[],
        std::collections::HashSet::new(),
    )
    .await
    .unwrap();
    assert!(server.body_commands() >= 2 * VOLUMES);

    // A set of a few volumes gains nothing.
    let video = mkv(4 * 3 * ARTICLE, 5);
    let short: Vec<_> = rar5_set("Clip.mkv", &video, 4)
        .into_iter()
        .enumerate()
        .map(|(i, v)| (format!("k3j9x0q2.part{:02}.rar", i + 1), v))
        .collect();
    let (xml, articles) = post_files(&short, ARTICLE);
    assert!(inspect(&xml, articles, true).await.0.unverified.is_none());

    // RAR4 volumes carry their number only at their end.
    let video = mkv(VOLUMES * 3 * ARTICLE, 5);
    let rar4: Vec<_> = rar4_set(
        "Clip.mkv",
        &video,
        video.len().div_ceil(VOLUMES),
        0x30,
        false,
    )
    .into_iter()
    .enumerate()
    .map(|(i, v)| (format!("k3j9x0q2.part{:02}.rar", i + 1), v))
    .collect();
    let (xml, articles) = post_files(&rar4, ARTICLE);
    assert!(inspect(&xml, articles, true).await.0.unverified.is_none());
}
