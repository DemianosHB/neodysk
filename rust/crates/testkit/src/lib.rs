//! Test support: a loopback NNTP server, a loopback PostgreSQL login and a deterministic
//! yEnc corpus.
//!
//! Dev-dependency only. Never link this into the product binary.

mod corpus;
mod postgres;
mod server;

pub use corpus::{Article, Corpus, placed, post};
pub use postgres::{FakePostgres, Login};
pub use server::{Impairment, LoopbackServer};
