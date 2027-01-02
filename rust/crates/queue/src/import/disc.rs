//! Disc folders (#1380), published as one file with the disc's other files left out: the
//! main title, or the episodes of a series disc, of a Blu-ray as `.m2ts`, and the largest
//! title set of a DVD as `.mpg`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use infinidysk_core::episode::{episode_code, episode_tag, names_season};
use infinidysk_core::mpls::{self, Playlist};
use infinidysk_core::{FileMeta, MultipartFile};

use super::{Error, Job, Output, Volume, join_all};
use crate::names;

/// The most playlists read; discs with decoys list a few hundred.
const MAX_PLAYLISTS: usize = 2000;
/// Bytes of the first clip read to tell whether it is scrambled: 512 packets.
const PROBE: u64 = 512 * PACKET as u64;
const PACKET: usize = 192;

fn extension(name: &str) -> Option<(&str, String)> {
    name.rsplit_once('.')
        .map(|(stem, ext)| (stem, ext.to_ascii_lowercase()))
}

pub(super) fn is_playlist(output: &Output) -> bool {
    output
        .path
        .last()
        .and_then(|n| extension(n))
        .is_some_and(|(_, e)| e == "mpls")
}

fn same(path: &[String], other: &[&str]) -> bool {
    path.len() == other.len()
        && path
            .iter()
            .zip(other)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

/// Where a disc lies: the folder above `BDMV`, or the one folder of a disc posted without
/// its tree.
#[derive(Clone, PartialEq, Eq)]
struct Root {
    dirs: Vec<String>,
    tree: bool,
}

impl Root {
    fn of(playlist: &[String]) -> Self {
        let dirs = &playlist[..playlist.len().saturating_sub(1)];
        match dirs {
            [above @ .., bdmv, list]
                if bdmv.eq_ignore_ascii_case("BDMV") && list.eq_ignore_ascii_case("PLAYLIST") =>
            {
                Self {
                    dirs: above.to_vec(),
                    tree: true,
                }
            }
            _ => Self {
                dirs: dirs.to_vec(),
                tree: false,
            },
        }
    }

    /// `path` below this root, when it is below it.
    fn below<'a>(&self, path: &'a [String]) -> Option<&'a [String]> {
        let (head, rest) = path.split_at_checked(self.dirs.len())?;
        head.iter()
            .zip(&self.dirs)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
            .then_some(rest)
    }

    /// The clip number of `path`, when it is one of this disc's clips.
    fn clip<'a>(&self, path: &'a [String]) -> Option<&'a str> {
        let rest = self.below(path)?;
        let (name, dirs) = rest.split_last()?;
        let (stem, ext) = extension(name)?;
        let stream: &[&str] = if self.tree { &["BDMV", "STREAM"] } else { &[] };
        (ext == "m2ts" && same(dirs, stream)).then_some(stem)
    }

    /// Whether `path` is part of the disc and not to be published.
    fn owns(&self, path: &[String]) -> bool {
        let Some(rest) = self.below(path) else {
            return false;
        };
        if self.tree {
            rest.first().is_some_and(|d| {
                ["BDMV", "AACS", "CERTIFICATE"]
                    .iter()
                    .any(|k| d.eq_ignore_ascii_case(k))
            })
        } else {
            rest.len() == 1
                && extension(&rest[0]).is_some_and(|(_, e)| {
                    [
                        "m2ts", "mpls", "clpi", "bdmv", "bdjo", "jar", "inf", "crt", "ssif",
                    ]
                    .contains(&e.as_str())
                })
        }
    }
}

/// Bytes of the first `VOB` of a title set read to tell whether it is scrambled.
const DVD_PROBE: u64 = 1024 * 1024;
const SECTOR: usize = 2048;

/// The title set and part of `VTS_nn_m.VOB`, `m` from 1 to 9; part 0 is the set's menu.
fn title_part(name: &str) -> Option<(u8, u8)> {
    let (stem, ext) = extension(name)?;
    let stem = stem.to_ascii_lowercase();
    let (set, part) = stem.strip_prefix("vts_")?.split_once('_')?;
    let digits = |s: &str, len| s.len() == len && s.bytes().all(|b| b.is_ascii_digit());
    if ext != "vob" || !digits(set, 2) || !digits(part, 1) {
        return None;
    }
    Some((set.parse().ok()?, part.parse().ok().filter(|&p| p > 0)?))
}

/// Whether `output` needs the whole set read before the disc can be judged.
pub(super) fn is_disc_file(output: &Output) -> bool {
    is_playlist(output) || output.path.last().is_some_and(|n| title_part(n).is_some())
}

/// Whether a program stream sector holds a scrambled video, audio or private packet.
fn css_scrambled(sector: &[u8]) -> bool {
    let Some([0, 0, 1, 0xBA, ..]) = sector.get(..4) else {
        return false;
    };
    let Some(stuffing) = sector.get(13) else {
        return false;
    };
    let at = 14 + usize::from(stuffing & 7);
    matches!(
        sector.get(at..at + 7),
        Some([0, 0, 1, 0xBD | 0xC0..=0xEF, _, _, flags])
            if flags & 0xC0 == 0x80 && flags & 0x30 != 0
    )
}

/// `outputs` with a DVD folder replaced by its largest title set. Unchanged without one
/// whose parts are all there.
async fn dvd(job: &Arc<Job>, outputs: Vec<Output>, release: &str) -> Result<Vec<Output>, Error> {
    // The disc is the folder of its VOB files.
    let folder = |path: &[String]| {
        path[..path.len().saturating_sub(1)]
            .iter()
            .map(|d| d.to_ascii_lowercase())
            .collect::<Vec<_>>()
    };
    let mut sets: BTreeMap<(Vec<String>, u8), BTreeMap<u8, usize>> = BTreeMap::new();
    for (i, o) in outputs.iter().enumerate() {
        if let Some((set, part)) = o.path.last().and_then(|n| title_part(n)) {
            sets.entry((folder(&o.path), set))
                .or_default()
                .insert(part, i);
        }
    }
    let Some(disc) = sets.keys().next().map(|(dirs, _)| dirs.clone()) else {
        return Ok(outputs);
    };
    // A title set holds a series' episodes one after another, and its loose files would play
    // as whichever episode was asked for.
    let series =
        || Error::Unsupported("The episodes of a series on DVD cannot be told apart.".to_owned());
    // ponytail (#353): one disc per release, as for Blu-ray.
    if sets.keys().any(|(dirs, _)| *dirs != disc) {
        return if names_season(release) {
            Err(series())
        } else {
            Ok(outputs)
        };
    }
    let size = |parts: &BTreeMap<u8, usize>| -> u64 {
        parts.values().map(|&i| outputs[i].meta.size()).sum()
    };
    let Some(parts) = sets
        .values()
        // Parts count up from 1 without a gap.
        .filter(|p| p.keys().copied().eq((1..).take(p.len())))
        .max_by_key(|p| size(p))
    else {
        return if names_season(release) {
            Err(series())
        } else {
            Ok(outputs)
        };
    };
    let files: Vec<&Output> = parts.values().map(|&i| &outputs[i]).collect();

    let first = Volume::of("vob".to_owned(), &files[0].meta);
    let probe = first
        .read(job, 0, DVD_PROBE.min(files[0].meta.size()))
        .await?;
    if probe.chunks(SECTOR).any(css_scrambled) {
        return Err(Error::Unsupported(
            "Encrypted discs cannot be played.".to_owned(),
        ));
    }
    if names_season(release) {
        return Err(series());
    }

    let (meta, origin) = joined(&files).ok_or_else(unplayable)?;
    let stem = names::sanitize(release).unwrap_or_else(|| "disc".to_owned());
    let mut published = vec![Output {
        path: vec![format!("{stem}.mpg")],
        meta,
        origin,
    }];
    // The disc's folder, and `AUDIO_TS` beside it.
    let in_tree = disc.last().is_some_and(|d| d == "video_ts");
    published.extend(outputs.into_iter().filter(|o| {
        let dirs = folder(&o.path);
        let name = o
            .path
            .last()
            .map_or_else(String::new, |n| n.to_ascii_lowercase());
        let disc_file =
            extension(&name).is_some_and(|(_, e)| ["vob", "ifo", "bup"].contains(&e.as_str()));
        let beside = in_tree
            && dirs.len() == disc.len()
            && dirs[..dirs.len() - 1] == disc[..disc.len() - 1]
            && dirs.last().is_some_and(|d| d == "audio_ts");
        !(beside || dirs == disc && (in_tree || disc_file))
    }));
    Ok(published)
}

fn unplayable() -> Error {
    Error::Unsupported(
        "This disc splits a title into clips that cannot be played as one file.".to_owned(),
    )
}

/// `outputs` with a Blu-ray folder replaced by what to play from it. Unchanged without a
/// usable playlist, so the largest video is still found.
pub(super) async fn collapse(
    job: &Arc<Job>,
    outputs: Vec<Output>,
    release: &str,
) -> Result<Vec<Output>, Error> {
    let mut roots: Vec<Root> = outputs
        .iter()
        .filter(|o| is_playlist(o))
        .map(|o| Root::of(&o.path))
        .collect();
    // A tree also holds a backup of its playlists.
    if roots.iter().any(|r| r.tree) {
        roots.retain(|r| r.tree);
    }
    let Some(root) = roots.first().cloned() else {
        return Box::pin(dvd(job, outputs, release)).await;
    };
    // ponytail (#353): one disc per release; a set of discs keeps its files.
    if roots.iter().any(|r| *r != root) {
        return Ok(outputs);
    }
    let clips: HashMap<String, usize> = outputs
        .iter()
        .enumerate()
        .filter_map(|(i, o)| Some((root.clip(&o.path)?.to_owned(), i)))
        .collect();
    let sizes: HashMap<String, u64> = clips
        .iter()
        .map(|(clip, &i)| (clip.clone(), outputs[i].meta.size()))
        .collect();
    let (playlists, complete) = read_playlists(job, &outputs, &root).await?;
    // A playlist left out could have been the main title, or an episode before these.
    let main = mpls::main_title(&playlists, &sizes).filter(|_| complete || names_season(release));

    // Also without a title: a disc left as it is would still play its largest clip.
    // Posted without its folders, a disc shows no `AACS`, so the clip is always read.
    let protected = !root.tree
        || outputs.iter().any(|o| {
            root.below(&o.path)
                .and_then(<[String]>::first)
                .is_some_and(|d| d.eq_ignore_ascii_case("AACS"))
        });
    let probed = match main {
        Some(main) => main.items.first().map(|i| &i.clip),
        None => sizes.iter().max_by_key(|(_, size)| **size).map(|(c, _)| c),
    };
    if protected && let Some(&at) = probed.and_then(|clip| clips.get(clip)) {
        let volume = Volume::of("clip".to_owned(), &outputs[at].meta);
        let data = volume
            .read(job, 0, PROBE.min(outputs[at].meta.size()))
            .await?;
        if data.chunks(PACKET).any(scrambled) {
            return Err(Error::Unsupported(
                "Encrypted discs cannot be played.".to_owned(),
            ));
        }
    }
    let Some(main) = main else {
        // A season's loose clips would play as whichever episode was asked for.
        if names_season(release) {
            return Err(Error::Unsupported(
                "The episodes on this disc cannot be told apart.".to_owned(),
            ));
        }
        return Ok(outputs);
    };

    let stem = names::sanitize(release).unwrap_or_else(|| "disc".to_owned());
    let mut titles: Vec<(String, &Playlist)> = vec![(format!("{stem}.m2ts"), main)];
    if names_season(release) {
        // Numbering takes at least two titles of similar length.
        let Some(episodes) =
            mpls::series(&playlists, &sizes).filter(|found| complete && found.len() >= 2)
        else {
            return Err(Error::Unsupported(
                "The episodes on this disc cannot be told apart.".to_owned(),
            ));
        };
        let Some(tag) = episode_tag(release) else {
            return Err(Error::Unsupported(
                "This disc holds episodes and the release name does not say which is first."
                    .to_owned(),
            ));
        };
        titles = (tag.first..)
            .zip(episodes)
            .map(|(n, p)| (format!("{}.m2ts", episode_code(tag.season, n)), p))
            .collect();
    }

    let mut published = Vec::new();
    for (name, playlist) in titles {
        if !mpls::seamless(&playlist.items) {
            return Err(unplayable());
        }
        let parts: Vec<&Output> = playlist
            .items
            .iter()
            .filter_map(|i| clips.get(&i.clip).map(|&at| &outputs[at]))
            .collect();
        let (meta, origin) = joined(&parts).ok_or_else(unplayable)?;
        published.push(Output {
            path: vec![name],
            meta,
            origin,
        });
    }
    published.extend(outputs.into_iter().filter(|o| !root.owns(&o.path)));
    Ok(published)
}

/// The playlists that parse, and whether those are all the disc has. A read that fails is an error: without that playlist another,
/// wrong one could look like the main title.
async fn read_playlists(
    job: &Arc<Job>,
    outputs: &[Output],
    root: &Root,
) -> Result<(Vec<Playlist>, bool), Error> {
    let of_disc = outputs
        .iter()
        .filter(|o| is_playlist(o) && Root::of(&o.path) == *root)
        .count();
    let lists: Vec<(u32, Volume, u64)> = outputs
        .iter()
        .filter(|o| is_playlist(o) && Root::of(&o.path) == *root)
        .filter_map(|o| {
            let (stem, _) = extension(o.path.last()?)?;
            let size = o.meta.size();
            (size <= mpls::MAX_BYTES).then(|| {
                (
                    stem.parse().ok(),
                    Volume::of(stem.to_owned(), &o.meta),
                    size,
                )
            })
        })
        .filter_map(|(number, volume, size)| Some((number?, volume, size)))
        .take(MAX_PLAYLISTS)
        .collect();
    let reads = lists.into_iter().map(|(number, volume, size)| {
        let job = Arc::clone(job);
        async move {
            let data = volume.read(&job, 0, size).await?;
            Ok(mpls::parse(&data).map(|items| Playlist { number, items }))
        }
    });
    let read: Result<Vec<Option<Playlist>>, Error> = join_all(reads).await.into_iter().collect();
    let read: Vec<Playlist> = read?.into_iter().flatten().collect();
    let complete = read.len() == of_disc;
    Ok((read, complete))
}

/// Transport scrambling bits of the first packet of an `.m2ts` (4 bytes of arrival time,
/// then the TS header).
fn scrambled(packet: &[u8]) -> bool {
    matches!(packet.get(4..8), Some([0x47, _, _, flags]) if flags & 0xC0 != 0)
}

/// The clips as one file: a single clip as it is, several stitched together. `None` for
/// clips that only read on their own (compressed or encrypted members).
fn joined(clips: &[&Output]) -> Option<(FileMeta, super::Origin)> {
    let [first, rest @ ..] = clips else {
        return None;
    };
    if rest.is_empty() {
        return Some((first.meta.clone(), first.origin));
    }
    let mut parts = Vec::new();
    for clip in clips {
        match &clip.meta {
            FileMeta::Nzb(_) => parts.extend(Volume::of(String::new(), &clip.meta).parts),
            FileMeta::Multipart(m) if m.crypt.is_none() && m.unverified.is_none() => {
                parts.extend(m.parts.clone());
            }
            _ => return None,
        }
    }
    let meta = FileMeta::Multipart(MultipartFile {
        parts,
        crypt: None,
        unverified: None,
    });
    Some((meta, first.origin))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_a_scrambled_packet_and_the_disc_a_file_belongs_to() {
        assert!(scrambled(&[0, 0, 0, 0, 0x47, 0, 0, 0x90]));
        assert!(!scrambled(&[0, 0, 0, 0, 0x47, 0, 0, 0x10]));
        assert!(!scrambled(&[0x47]));
        let path = |p: &str| p.split('/').map(str::to_owned).collect::<Vec<_>>();
        let root = Root::of(&path("a/BDMV/PLAYLIST/00000.mpls"));
        assert_eq!(root.clip(&path("a/bdmv/stream/00001.M2TS")), Some("00001"));
        assert_eq!(root.clip(&path("a/BDMV/STREAM/SSIF/00001.ssif")), None);
        assert!(root.owns(&path("a/BDMV/BACKUP/x.bdmv")) && root.owns(&path("a/AACS/k.inf")));
        assert!(!root.owns(&path("a/notes.txt")) && !root.owns(&path("b/BDMV/x")));
    }

    #[test]
    fn knows_the_parts_of_a_title_set_and_a_scrambled_sector() {
        assert_eq!(title_part("VTS_02_3.VOB"), Some((2, 3)));
        for name in [
            "VTS_02_0.VOB",
            "VIDEO_TS.VOB",
            "VTS_2_1.VOB",
            "VTS_02_1.IFO",
        ] {
            assert_eq!(title_part(name), None, "{name}");
        }
        let mut sector = vec![0; SECTOR];
        sector[..4].copy_from_slice(&[0, 0, 1, 0xBA]);
        sector[14..21].copy_from_slice(&[0, 0, 1, 0xE0, 7, 0xEC, 0x81]);
        assert!(!css_scrambled(&sector));
        sector[20] = 0xB1;
        assert!(css_scrambled(&sector));
        assert!(!css_scrambled(&sector[..10]));
    }
}
