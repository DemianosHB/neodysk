//! The read-only `/forwarded` tree (#571): the files an external `SABnzbd` downloaded for
//! jobs `NeoDysk` forwarded to it, served straight from that `SABnzbd`'s completed folder.
//!
//! Layout: `/forwarded/<category>/<job>/<files as they are on disk>`. The first two
//! levels come from the history; below the job folder it is the real file system. Nothing
//! outside the configured completed folder is ever reachable: every path is checked
//! against the canonical root, and symlinks are skipped.

use std::path::{Path, PathBuf};
use std::sync::PoisonError;

use crate::reader::Reader;
use crate::{Error, Handle, Node, Vfs};

/// One entry of the `/forwarded` tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct External {
    /// The path in the virtual file system.
    pub path: String,
    pub name: String,
    pub dir: bool,
    /// The file or folder on disk; `None` for the two virtual levels above a job.
    pub local: Option<PathBuf>,
    pub size: u64,
    /// Unix milliseconds; 0 when unknown.
    pub modified: i64,
}

/// The top folder of the tree.
pub const TOP: &str = "forwarded";

fn virtual_dir(path: String, name: &str) -> Node {
    Node::External(External {
        path,
        name: name.to_owned(),
        dir: true,
        local: None,
        size: 0,
        modified: 0,
    })
}

/// A node for `local`, when it is a regular file or folder (a symlink is neither).
async fn node_for(path: String, name: &str, local: PathBuf) -> Option<Node> {
    let meta = tokio::fs::symlink_metadata(&local).await.ok()?;
    if !(meta.is_dir() || meta.is_file()) {
        return None;
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0));
    Some(Node::External(External {
        path,
        name: name.to_owned(),
        dir: meta.is_dir(),
        size: if meta.is_file() { meta.len() } else { 0 },
        modified,
        local: Some(local),
    }))
}

/// `path` canonicalized, if it is inside `root` (itself canonical).
async fn inside(root: &Path, path: &Path) -> Option<PathBuf> {
    let real = tokio::fs::canonicalize(path).await.ok()?;
    real.starts_with(root).then_some(real)
}

impl Vfs {
    /// Serves the files below `root` (the external SABnzbd's completed folder as this
    /// machine sees it) under `/forwarded`, or hides the tree with `None`.
    pub fn set_external_root(&self, root: Option<PathBuf>) {
        *self
            .external
            .write()
            .unwrap_or_else(PoisonError::into_inner) = root;
    }

    fn external_root(&self) -> Option<PathBuf> {
        self.external
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether `/forwarded` exists.
    pub(crate) fn external_enabled(&self) -> bool {
        self.external_root().is_some()
    }

    /// The job folder of `category`/`job`, canonical and inside the root.
    async fn external_job(&self, category: &str, job: &str) -> Result<Option<PathBuf>, Error> {
        let Some(root) = self.external_root() else {
            return Ok(None);
        };
        let Ok(root) = tokio::fs::canonicalize(&root).await else {
            return Ok(None);
        };
        let results = self.db.forwarded_results().await?;
        let Some(found) = results
            .iter()
            .find(|r| r.category == category && r.job_name == job)
        else {
            return Ok(None);
        };
        Ok(inside(&root, Path::new(&found.storage)).await)
    }

    /// The node at `/forwarded/<rest>`.
    pub(crate) async fn lookup_external(&self, rest: &[&str]) -> Result<Option<Node>, Error> {
        if !self.external_enabled() {
            return Ok(None);
        }
        Ok(match rest {
            [] => Some(virtual_dir(format!("/{TOP}"), TOP)),
            [category] => {
                let known = self
                    .db
                    .forwarded_results()
                    .await?
                    .iter()
                    .any(|r| r.category == *category);
                known.then(|| virtual_dir(format!("/{TOP}/{category}"), category))
            }
            [category, job, below @ ..] => {
                let Some(base) = self.external_job(category, job).await? else {
                    return Ok(None);
                };
                let mut local = base.clone();
                let mut path = format!("/{TOP}/{category}/{job}");
                for part in below {
                    local.push(part);
                    path.push('/');
                    path.push_str(part);
                }
                // Walking part by part would also catch symlinks on the way; a symlink
                // anywhere resolves outside `base` or is refused by `node_for`.
                if !below.is_empty() && inside(&base, &local).await.is_none() {
                    return Ok(None);
                }
                let name = below.last().copied().unwrap_or(job);
                if below.is_empty() {
                    return Ok(node_for(path, name, local).await.filter(is_dir));
                }
                if tokio::fs::canonicalize(&local).await.ok().as_deref() != Some(&local) {
                    // The path went through a symlink.
                    return Ok(None);
                }
                node_for(path, name, local).await
            }
        })
    }

    /// The children of an external folder.
    pub(crate) async fn list_external(&self, dir: &External) -> Result<Vec<Node>, Error> {
        let mut out = Vec::new();
        if dir.local.is_none() {
            let results = self.db.forwarded_results().await?;
            if dir.path == format!("/{TOP}") {
                let mut seen: Vec<&str> = Vec::new();
                for r in &results {
                    if !seen.contains(&r.category.as_str()) {
                        seen.push(&r.category);
                        out.push(virtual_dir(format!("/{TOP}/{}", r.category), &r.category));
                    }
                }
            } else {
                let category = dir.name.as_str();
                let mut seen: Vec<&str> = Vec::new();
                for r in results.iter().filter(|r| r.category == category) {
                    if seen.contains(&r.job_name.as_str()) {
                        continue;
                    }
                    seen.push(&r.job_name);
                    let path = format!("/{TOP}/{category}/{}", r.job_name);
                    if let Some(node) = self.lookup_external_path(&path).await? {
                        out.push(node);
                    }
                }
            }
            return Ok(out);
        }
        let Some(local) = &dir.local else {
            return Ok(out);
        };
        let Ok(mut read) = tokio::fs::read_dir(local).await else {
            return Ok(out);
        };
        let Some(base) = tokio::fs::canonicalize(local).await.ok() else {
            return Ok(out);
        };
        while let Ok(Some(entry)) = read.next_entry().await {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let child = base.join(&name);
            if let Some(node) = node_for(format!("{}/{name}", dir.path), &name, child).await {
                out.push(node);
            }
        }
        out.sort_by_key(Node::name);
        Ok(out)
    }

    async fn lookup_external_path(&self, path: &str) -> Result<Option<Node>, Error> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        match parts.split_first() {
            Some((_, rest)) => self.lookup_external(rest).await,
            None => Ok(None),
        }
    }

    /// Opens an external file for reading.
    pub(crate) async fn open_external(&self, file: &External) -> Result<Option<Handle>, Error> {
        let Some(local) = file.local.as_ref().filter(|_| !file.dir) else {
            return Ok(None);
        };
        // Check again at open time: the folder may have changed since the lookup.
        let Some(root) = self.external_root() else {
            return Ok(None);
        };
        let Ok(root) = tokio::fs::canonicalize(&root).await else {
            return Ok(None);
        };
        if inside(&root, local).await.as_deref() != Some(local.as_path()) {
            return Ok(None);
        }
        let Ok(opened) = tokio::fs::File::open(local).await else {
            return Ok(None);
        };
        Ok(Some(Handle::new(Reader::Local(opened), None)))
    }
}

fn is_dir(node: &Node) -> bool {
    matches!(node, Node::External(e) if e.dir)
}
