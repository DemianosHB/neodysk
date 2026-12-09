//! The season-pack split of the `/completed-symlinks` mirror (#326): the files of a
//! completed download that carry an `SxxExx` tag also show under their series and season,
//! named the way Sonarr parses them, so a season pack imports as its episodes.

use infinidysk_core::episode::{self, Placement};
use infinidysk_core::{ItemId, ItemKind};
use infinidysk_db::{Db, Item};

use crate::{Error, visible};

/// A file below a job folder, with the placement its name earned.
pub(crate) struct PackFile {
    pub(crate) item: Item,
    /// Path components below the job folder, the file name last.
    pub(crate) path: Vec<String>,
    /// Where it shows in the split; `None` keeps it in the release layout.
    pub(crate) placement: Option<Placement>,
}

/// The files of one completed download, split by their episode tags.
pub(crate) struct Split {
    files: Vec<PackFile>,
}

/// A child of a split folder.
pub(crate) enum Child<'a> {
    Dir(String),
    File(&'a PackFile),
}

impl Child<'_> {
    /// The name the split shows it under.
    pub(crate) fn name(&self) -> String {
        match self {
            Self::Dir(name) => name.clone(),
            Self::File(file) => file.name(),
        }
    }
}

impl PackFile {
    /// The name the split shows it under: its derived stem with the file's own extension.
    pub(crate) fn name(&self) -> String {
        match &self.placement {
            Some(placement) => shown(placement, &self.item.name),
            None => self.item.name.clone(),
        }
    }
}

/// The name a placement shows a file of `name` under, keeping the file's extension.
pub(crate) fn shown(placement: &Placement, name: &str) -> String {
    match name.rsplit_once('.') {
        Some((_, ext)) => format!("{}.{ext}", placement.stem),
        None => placement.stem.clone(),
    }
}

impl Split {
    /// The split of the download at `job`; `None` when no file below it carries an episode
    /// tag, and so its mirror stays the release layout. `keep` reports the folders and files
    /// an app deleted: a deleted file keeps its name in the layout, so that deleting one
    /// episode leaves the rest where they are, but shows no more.
    ///
    /// This walks the download's tree once, which is what listing one of its folders costs.
    pub(crate) async fn of(
        db: &Db,
        job: &Item,
        keep: impl Fn(&Item) -> bool,
    ) -> Result<Option<Self>, Error> {
        let mut walked: Vec<(Item, Vec<String>)> = Vec::new();
        let mut level = vec![(job.clone(), Vec::<String>::new())];
        while let Some((dir, prefix)) = level.pop() {
            for child in db.children(dir.id).await? {
                if !visible(&child) {
                    continue;
                }
                let mut path = prefix.clone();
                path.push(child.name.clone());
                if child.kind == ItemKind::Directory {
                    if keep(&child) {
                        level.push((child, path));
                    }
                } else {
                    walked.push((child, path));
                }
            }
        }
        let paths: Vec<&[String]> = walked.iter().map(|(_, path)| path.as_slice()).collect();
        let layout = episode::season_pack_layout(&paths);
        if layout.iter().all(Option::is_none) {
            return Ok(None);
        }
        let files = walked
            .into_iter()
            .zip(layout)
            .map(|((item, path), placement)| PackFile {
                item,
                path,
                placement,
            })
            .filter(|file| keep(&file.item))
            .collect();
        Ok(Some(Self { files }))
    }

    /// The folders and files the split shows in `dirs`, which starts empty at the job
    /// folder.
    pub(crate) fn children(&self, dirs: &[String]) -> Vec<Child<'_>> {
        let mut out: Vec<Child<'_>> = Vec::new();
        for file in &self.files {
            let Some(placement) = &file.placement else {
                continue;
            };
            if !placement.dirs.starts_with(dirs) {
                continue;
            }
            match placement.dirs.get(dirs.len()) {
                Some(next) if placement.dirs.len() > dirs.len() => {
                    if !out
                        .iter()
                        .any(|c| matches!(c, Child::Dir(name) if name == next))
                    {
                        out.push(Child::Dir(next.clone()));
                    }
                }
                _ => out.push(Child::File(file)),
            }
        }
        out.sort_by_key(Child::name);
        out
    }

    /// Where the split shows the item `id`, when it places it.
    pub(crate) fn placement_of(&self, id: ItemId) -> Option<&Placement> {
        self.files
            .iter()
            .find(|file| file.item.id == id)?
            .placement
            .as_ref()
    }

    /// Whether a file or folder at `path` below the job folder still shows in the release
    /// layout, which the split leaves for everything it does not place.
    pub(crate) fn keeps(&self, path: &[String]) -> bool {
        self.files.iter().any(|file| {
            file.placement.is_none() && file.path.len() >= path.len() && file.path.starts_with(path)
        })
    }
}
