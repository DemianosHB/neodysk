#![no_main]

use infinidysk_nntp::framing::{BodyFramer, Step};
use infinidysk_nntp::{Expect, Workload};
use libfuzzer_sys::fuzz_target;

/// How a body ended, however its input was cut up.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    /// The decoded body (its `Debug` form) and how much input it took.
    Done(String, usize),
    Failed(String),
    Incomplete,
}

/// Feeds `input` to a framer in pieces of `chunk` bytes, as a connection would.
fn run(input: &[u8], chunk: usize, expect: Option<Expect>) -> Outcome {
    let mut framer = BodyFramer::new(Workload::Stream, expect);
    let mut at = 0;
    while at < input.len() {
        let mut piece = &input[at..input.len().min(at.saturating_add(chunk))];
        at += piece.len();
        while !piece.is_empty() {
            let (used, step) = framer.advance(piece);
            piece = &piece[used..];
            match step {
                Step::More => assert!(piece.is_empty(), "the framer left input unread"),
                Step::Done => {
                    // Whatever the piece left over belongs to the next reply.
                    let took = at - piece.len();
                    return Outcome::Done(format!("{:?}", framer.take_body()), took);
                }
                Step::Failed(error) => return Outcome::Failed(format!("{error:?}")),
            }
        }
    }
    Outcome::Incomplete
}

// The first byte picks what the caller expects of the article, the second the chunk
// size of the split run; the rest is what a provider sent after its `222` status line.
// Cutting that input anywhere must not change how the body ends.
fuzz_target!(|data: &[u8]| {
    let [mode, chunk, input @ ..] = data else {
        return;
    };
    let expect = match mode % 4 {
        0 => None,
        1 => Some(Expect::at(0)),
        2 => Some(Expect::exact(0, 700)),
        _ => Some(Expect::at_least(1000, 1)),
    };
    let chunk = usize::from(*chunk).max(1);
    let whole = run(input, usize::MAX, expect);
    assert_eq!(run(input, chunk, expect), whole, "chunk {chunk}");
    assert_eq!(run(input, 1, expect), whole, "byte by byte");
});
