//! A long stored RAR5 set read at its first two and last volume only (#1217): direct play
//! does not wait for a read of every volume. The volumes between are derived from the
//! second one, and a reader checks each against its own headers before serving it. Any
//! doubt ends here without a result, and the whole set is inspected.

use std::sync::Arc;

use infinidysk_archive::{Format, rar};
use infinidysk_core::{FileMeta, MultipartFile, Unverified, media};

use super::{
    Error, Job, NameSource, Origin, Output, Probes, Volume, blocked, header, layout, missing,
    path_of, posted_volume, scan_rar, suspects,
};
use crate::names::{self, Kind};
use crate::nzb::{self, Nzb};

/// A shorter set gains too little.
const MIN_VOLUMES: usize = 5;
/// From volume 128 on a RAR5 volume number takes another header byte, which the size of
/// the second volume does not foresee.
const MAX_VOLUMES: usize = 128;

/// A volume with its headers read.
type Scanned = (Volume, rar::Volume, Vec<rar::Entry>, Option<Format>);

/// The stored video member of the set `nzb` posts, or `None` when it has to be inspected
/// whole.
pub(super) async fn outputs(job: &Arc<Job>, nzb: &Nzb) -> Option<Vec<Output>> {
    let volumes = volumes(nzb)?;
    let (first, second, last) = tokio::join!(
        read(job, volumes[0]),
        read(job, volumes[1]),
        read(job, volumes[volumes.len() - 1]),
    );
    match (first, second, last) {
        (Ok(first), Ok(second), Ok(last)) => {
            member(job, &volumes, &first, &second, &last).map(|output| vec![output])
        }
        (first, second, last) => {
            let error = [first.err(), second.err(), last.err()]
                .into_iter()
                .flatten()
                .next();
            tracing::debug!(
                reason = error.map(|e| e.to_string()),
                "could not derive a set from its first volumes"
            );
            None
        }
    }
}

/// The NZB's volumes in order, when it posts one regular set whose middle volumes look
/// like the second one, and no other media.
fn volumes(nzb: &Nzb) -> Option<Vec<&nzb::File>> {
    let mut set = None;
    let mut volumes = std::collections::BTreeMap::new();
    let mut largest_other = 0;
    for file in &nzb.files {
        match names::classify(file.name()) {
            Kind::Rar { set: name, volume } => {
                if *set.get_or_insert_with(|| name.clone()) != name
                    || volumes.insert(volume, file).is_some()
                {
                    return None;
                }
            }
            Kind::Par2 => {}
            Kind::Plain if media::kind(file.name()).is_none() => {
                largest_other = largest_other.max(file.bytes());
            }
            _ => return None,
        }
    }
    if !(MIN_VOLUMES..=MAX_VOLUMES).contains(&volumes.len())
        || !volumes.keys().zip(0..).all(|(&number, at)| number == at)
    {
        return None;
    }
    let volumes: Vec<_> = volumes.into_values().collect();
    let model = volumes[1];
    // A large file of an unknown kind may be the video itself under a random name.
    if largest_other > model.bytes() / 4 {
        return None;
    }
    let uniform = volumes[1..volumes.len() - 1].iter().all(|file| {
        let mut ids = std::collections::HashSet::new();
        !file.gap
            && file.segments.len() == model.segments.len()
            && file.bytes().abs_diff(model.bytes()) <= model.bytes() / 50
            && file.segments.iter().all(|s| ids.insert(s.id.as_str()))
    });
    uniform.then_some(volumes)
}

/// Places one posted volume and reads its headers.
async fn read(job: &Arc<Job>, file: &nzb::File) -> Result<Scanned, Error> {
    let name = file.name().to_owned();
    let Some(head) = file.segments.first() else {
        return Err(missing(&name));
    };
    let next = file
        .segments
        .get(1)
        .filter(|segment| segment.id != head.id)
        .map(|segment| segment.id.clone());
    let (first, _) = header(job, head.id.clone(), next, 0, false).await?;
    let Some(first) = first else {
        return Err(missing(&name));
    };
    let ids = file.segments.iter().map(|s| s.id.clone()).collect();
    let probes = Probes {
        pairs: suspects(&file.segments),
        disputed: Vec::new(),
    };
    let volume = layout(
        job,
        name,
        (ids, &probes),
        first,
        (None, None),
        (file.gap, false),
        true,
    )
    .await?;
    scan_rar(job, volume, None).await
}

/// The one member the three volumes agree on, when its packed sizes add up to its size.
fn member(
    job: &Job,
    volumes: &[&nzb::File],
    (first, first_header, first_entries, first_format): &Scanned,
    (second, second_header, second_entries, second_format): &Scanned,
    (last, last_header, last_entries, last_format): &Scanned,
) -> Option<Output> {
    let count = volumes.len();
    if [first_format, second_format, last_format] != [&Some(Format::Rar5); 3]
        || first_header.solid
        || !first_header.first
        || second_header.number != Some(1)
        || last_header.number != u32::try_from(count - 1).ok()
    {
        return None;
    }
    let ([head], [middle], Some((tail, rest))) = (
        &first_entries[..],
        &second_entries[..],
        last_entries.split_first(),
    ) else {
        return None;
    };
    let plain = |e: &rar::Entry| e.stored && !e.encrypted && !e.solid && e.name == head.name;
    if ![head, middle, tail].into_iter().all(plain)
        || head.split_before
        || !head.split_after
        || !middle.split_before
        || !middle.split_after
        || !tail.split_before
        || tail.split_after
        || rest.iter().any(|e| media::kind(&e.name).is_some())
        || media::kind(&head.name) != Some(media::Kind::Video)
        || blocked(job, &head.name)
        // Every volume holds a piece: a part's place in the list is its volume number.
        || [head, middle, tail].iter().any(|e| e.data.is_empty())
    {
        return None;
    }
    let len = |e: &rar::Entry| e.data.end - e.data.start;
    let between = u64::try_from(count - 2).ok()?;
    let total = len(middle)
        .checked_mul(between)?
        .checked_add(len(head) + len(tail))?;
    // The headers of the whole set have to add up to the member.
    if head.size != Some(total) {
        return None;
    }
    let sizes: Vec<u64> = second
        .parts
        .first()?
        .segments
        .items
        .iter()
        .map(|s| u64::from(s.size))
        .collect();
    let mut parts = first.part(head.data.clone(), true).ok()?;
    parts.extend(second.part(middle.data.clone(), true).ok()?);
    for file in &volumes[2..count - 1] {
        let ids = file.segments.iter().map(|s| s.id.clone());
        let volume = posted_volume(
            file.name().to_owned(),
            ids.zip(sizes.iter().copied()).collect(),
            true,
            None,
        );
        parts.extend(volume.part(middle.data.clone(), true).ok()?);
    }
    parts.extend(last.part(tail.data.clone(), false).ok()?);
    let path = path_of(&head.name);
    (!path.is_empty()).then(|| Output {
        path,
        meta: FileMeta::Multipart(MultipartFile {
            parts,
            crypt: None,
            unverified: Some(Arc::new(Unverified::new(head.name.clone(), 2..count - 1))),
        }),
        origin: Origin {
            source: NameSource::ArchiveHeader,
            set: None,
        },
    })
}
