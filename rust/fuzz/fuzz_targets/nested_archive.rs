#![no_main]

use libfuzzer_sys::fuzz_target;

use infinidysk_archive::nesting::{Chain, MAX_DEPTH, Refused};

// Walks the input as a crafted tree of archive member paths: each byte picks a path
// from a small alphabet (so repeats and loops are likely), and the walk opens it
// below the chain it is in, goes back up on `0xff`. The cap and the cycle guard must
// hold on every path, and the walk is bounded by the input.
fuzz_target!(|data: &[u8]| {
    let mut stack = vec![Chain::default()];
    for &byte in data {
        if byte == 0xff {
            if stack.len() > 1 {
                stack.pop();
            }
            continue;
        }
        let path = format!("{}:dir{}/set{}", byte >> 6, (byte >> 3) & 3, byte & 7);
        let chain = stack.last().expect("the root chain is never popped");
        match chain.enter(&path) {
            Ok(next) => {
                assert!(next.depth() <= MAX_DEPTH);
                assert_eq!(next.depth(), chain.depth() + 1);
                stack.push(next);
            }
            Err(Refused::TooDeep(p)) => {
                assert_eq!(chain.depth(), MAX_DEPTH);
                assert_eq!(p, path);
            }
            Err(Refused::Cycle(p)) => {
                assert_eq!(p, path);
                // The same path must refuse again, whatever else happened since.
                assert!(chain.enter(&path).is_err());
            }
        }
    }
});
