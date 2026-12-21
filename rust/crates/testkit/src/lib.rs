//! Test support: a loopback NNTP server, a loopback PostgreSQL login and a deterministic
//! yEnc corpus. A simulation build (`--cfg turmoil`) runs the servers on turmoil's network
//! and adds the shared simulation helpers in `sim`.
//!
//! Dev-dependency only. Never link this into the product binary.

mod corpus;
mod matroska;
mod net;
mod postgres;
mod server;
#[cfg(turmoil)]
pub mod sim;

pub use corpus::{Article, Corpus, placed, post};
pub use matroska::{SAMPLE_SRT, mkv_with_cues, sample_media_info, sample_mkv, sample_mkv_padded};
pub use postgres::{FakePostgres, Login};
pub use server::{Impairment, LoopbackServer, self_signed_server_config_for};
