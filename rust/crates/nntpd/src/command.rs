//! Parser for the commands a downstream client sends.
//!
//! Pure: it reads one line without its line ending and does no I/O. It never panics on
//! any input; the `nntp_listener_cmd` fuzz target holds it to that.

/// Longest command line accepted, line ending included (RFC 3977 section 3.1.1).
pub const MAX_LINE: usize = 512;
/// Longest message id accepted, brackets included (RFC 3977 section 3.6).
const MAX_ID: usize = 250;

/// The article a command names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// The article the connection last selected; always absent here.
    Current,
    Number(u64),
    /// A message id with its `<` `>`.
    Id(String),
}

/// What `LIST` was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    Active,
    Newsgroups,
    /// `LIST OVERVIEW.FMT`.
    OverviewFmt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Capabilities,
    ModeReader,
    Quit,
    StartTls,
    Help,
    AuthUser(String),
    AuthPass(String),
    Group(String),
    Listgroup(Option<String>),
    List(List),
    Stat(Target),
    Head(Target),
    Body(Target),
    Article(Target),
    Last,
    Next,
}

/// Why a line is no command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    /// Not a command this listener knows (500).
    Unknown,
    /// A known command with a wrong argument (501).
    Syntax,
    /// A command this listener refuses on purpose: it is read-only, so `POST` and the
    /// overview family answer 502 or 503.
    Forbidden,
}

/// Whether `id` is a message id: `<`, 1 to 248 printable ASCII characters other than
/// `<`, `>` and space, then `>`.
#[must_use]
pub fn message_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() >= 3
        && bytes.len() <= MAX_ID
        && bytes[0] == b'<'
        && bytes[bytes.len() - 1] == b'>'
        && bytes[1..bytes.len() - 1]
            .iter()
            .all(|b| (0x21..=0x7e).contains(b) && *b != b'<' && *b != b'>')
}

fn target(arg: Option<&str>) -> Result<Target, Reject> {
    match arg {
        None => Ok(Target::Current),
        Some(a) if a.starts_with('<') => {
            if message_id(a) {
                Ok(Target::Id(a.to_owned()))
            } else {
                Err(Reject::Syntax)
            }
        }
        Some(a) => a.parse().map(Target::Number).map_err(|_| Reject::Syntax),
    }
}

/// A group name: printable ASCII without space, at most 255 characters.
fn group(arg: &str) -> Result<String, Reject> {
    if !arg.is_empty() && arg.len() <= 255 && arg.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        Ok(arg.to_owned())
    } else {
        Err(Reject::Syntax)
    }
}

/// Parses one command line, without its `\r\n`.
///
/// # Errors
/// [`Reject`] says which reply the line earns.
pub fn parse(line: &[u8]) -> Result<Command, Reject> {
    let line = std::str::from_utf8(line).map_err(|_| Reject::Syntax)?;
    if line.chars().any(char::is_control) {
        return Err(Reject::Syntax);
    }
    let mut words = line.split(' ').filter(|w| !w.is_empty());
    let Some(verb) = words.next() else {
        return Err(Reject::Unknown);
    };
    let first = words.next();
    let second = words.next();
    let rest = words.next();
    let verb = verb.to_ascii_uppercase();
    let none = |c: Command| {
        if first.is_none() {
            Ok(c)
        } else {
            Err(Reject::Syntax)
        }
    };
    let with_target = |make: fn(Target) -> Command| {
        if second.is_some() {
            return Err(Reject::Syntax);
        }
        target(first).map(make)
    };
    match verb.as_str() {
        "CAPABILITIES" => Ok(Command::Capabilities),
        "QUIT" => none(Command::Quit),
        "STARTTLS" => none(Command::StartTls),
        "HELP" => Ok(Command::Help),
        "LAST" => none(Command::Last),
        "NEXT" => none(Command::Next),
        "MODE" => match first.map(str::to_ascii_uppercase).as_deref() {
            Some("READER") if second.is_none() => Ok(Command::ModeReader),
            _ => Err(Reject::Syntax),
        },
        "AUTHINFO" => {
            let kind = first.map(str::to_ascii_uppercase);
            // The secret may hold spaces' worth of nothing: tokens are one word.
            match (kind.as_deref(), second, rest) {
                (Some("USER"), Some(v), None) => Ok(Command::AuthUser(v.to_owned())),
                (Some("PASS"), Some(v), None) => Ok(Command::AuthPass(v.to_owned())),
                _ => Err(Reject::Syntax),
            }
        }
        "GROUP" => match (first, second) {
            (Some(g), None) => group(g).map(Command::Group),
            _ => Err(Reject::Syntax),
        },
        "LISTGROUP" => {
            if rest.is_some() {
                return Err(Reject::Syntax);
            }
            match first {
                None => Ok(Command::Listgroup(None)),
                Some(g) => group(g).map(|g| Command::Listgroup(Some(g))),
            }
        }
        "LIST" => {
            if rest.is_some() {
                return Err(Reject::Syntax);
            }
            match first.map(str::to_ascii_uppercase).as_deref() {
                None | Some("ACTIVE") => Ok(Command::List(List::Active)),
                Some("NEWSGROUPS") => Ok(Command::List(List::Newsgroups)),
                Some("OVERVIEW.FMT") if second.is_none() => Ok(Command::List(List::OverviewFmt)),
                _ => Err(Reject::Syntax),
            }
        }
        "STAT" => with_target(Command::Stat),
        "HEAD" => with_target(Command::Head),
        "BODY" => with_target(Command::Body),
        "ARTICLE" => with_target(Command::Article),
        "POST" | "IHAVE" | "XOVER" | "OVER" | "HDR" | "XHDR" | "NEWNEWS" | "NEWGROUPS" => {
            Err(Reject::Forbidden)
        }
        _ => Err(Reject::Unknown),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_parse_in_any_case() {
        assert_eq!(parse(b"quit"), Ok(Command::Quit));
        assert_eq!(parse(b"Mode Reader"), Ok(Command::ModeReader));
        assert_eq!(
            parse(b"body <a@b>"),
            Ok(Command::Body(Target::Id("<a@b>".into())))
        );
        assert_eq!(parse(b"STAT 12"), Ok(Command::Stat(Target::Number(12))));
        assert_eq!(parse(b"HEAD"), Ok(Command::Head(Target::Current)));
        assert_eq!(
            parse(b"AUTHINFO USER ndnntp_x"),
            Ok(Command::AuthUser("ndnntp_x".into()))
        );
        assert_eq!(parse(b"LIST"), Ok(Command::List(List::Active)));
    }

    #[test]
    fn bad_arguments_are_syntax_errors() {
        for line in [
            &b"BODY <a b>"[..],
            b"BODY <>",
            b"BODY <a@b> extra",
            b"BODY 1x",
            b"BODY -1",
            b"GROUP",
            b"GROUP a b",
            b"MODE STREAM",
            b"QUIT now",
            b"AUTHINFO USER",
            b"AUTHINFO SASL PLAIN",
            b"LIST FOO",
            b"BODY \xff",
            b"BODY <a@b>\x00",
        ] {
            assert_eq!(parse(line), Err(Reject::Syntax), "{line:?}");
        }
    }

    #[test]
    fn posting_and_overview_are_refused_and_garbage_is_unknown() {
        assert_eq!(parse(b"POST"), Err(Reject::Forbidden));
        assert_eq!(parse(b"ihave <a@b>"), Err(Reject::Forbidden));
        assert_eq!(parse(b"FROB"), Err(Reject::Unknown));
        assert_eq!(parse(b""), Err(Reject::Unknown));
        assert_eq!(parse(b"   "), Err(Reject::Unknown));
    }

    #[test]
    fn spaces_around_a_command_change_nothing() {
        for line in [
            "CAPABILITIES",
            "AUTHINFO USER ndnntp_x",
            "BODY <a@b>",
            "BODY <a b>",
            "STAT 7",
            "FROB",
            "",
        ] {
            assert_eq!(
                parse(format!("  {line}  ").as_bytes()),
                parse(line.as_bytes())
            );
        }
    }

    #[test]
    fn a_message_id_is_bounded() {
        assert!(message_id("<a@b>"));
        assert!(!message_id("<>"));
        assert!(!message_id(&format!("<{}>", "a".repeat(249))));
        assert!(message_id(&format!("<{}>", "a".repeat(248))));
    }
}
