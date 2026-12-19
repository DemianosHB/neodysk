//! The S3-compatible bucket for PAR2 repairs, ported from upstream in layers (#987).
//!
//! This layer holds the version 1 object format only. Later layers add the catalog, the
//! upload and read-back flow, and the settings around them.

pub mod format;
