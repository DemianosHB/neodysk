#![no_main]

use infinidysk_nntpd::{Command, MAX_LINE, Target, message_id, parse};
use libfuzzer_sys::fuzz_target;

/// The article a parsed command names, if it names one.
fn target(command: &Command) -> Option<&Target> {
    match command {
        Command::Stat(t) | Command::Head(t) | Command::Body(t) | Command::Article(t) => Some(t),
        _ => None,
    }
}

// The listener's command parser reads whatever a client sends before it signs in. It
// must never panic, and what it accepts must hold together: a message id it hands on
// is a valid one, and spaces around the words change nothing.
fuzz_target!(|data: &[u8]| {
    // The session never passes more than a line's worth.
    let line = &data[..data.len().min(MAX_LINE)];
    let parsed = parse(line);
    if let Ok(command) = &parsed {
        if let Some(Target::Id(id)) = target(command) {
            assert!(message_id(id), "the parser accepted the message id {id:?}");
        }
    }
    if std::str::from_utf8(line).is_ok_and(|s| !s.chars().any(char::is_control)) {
        let mut padded = b"  ".to_vec();
        padded.extend_from_slice(line);
        padded.extend_from_slice(b"  ");
        assert_eq!(
            parse(&padded),
            parsed,
            "spaces around a command changed its meaning"
        );
    }
});
