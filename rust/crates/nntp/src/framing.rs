//! Sans-I/O framing of one NNTP article body.
//!
//! [`BodyFramer`] takes the bytes after the `222` status line, in chunks of any size, and
//! turns them into one decoded [`Body`]: the preamble up to `=ybegin`, the `=ypart` line,
//! the yEnc data, the `=yend` trailer, the CRC check and the placement check against the
//! caller's [`Expect`]. It reads no socket and owns no clock. The connection feeds it
//! whatever it has buffered and keeps every time limit (reply budgets, the progress
//! watchdog, bandwidth pacing); the framer only says which [`Section`] it is in, so the
//! connection knows which limit applies to the next read.
//!
//! The result does not depend on where the input is cut into chunks. The `nntp_body` fuzz
//! target holds the framer to that.

use simd_yenc::{DecodeEnd, DecoderState, crc32, decode_incremental};

use crate::article::{Body, DecodingBuffer, Expect, MAX_DECODED_LEN, Placement, crc_field, field};
use crate::{Error, Workload};

/// Longest header/status line accepted, `\r\n` included.
pub const MAX_LINE_LEN: usize = 64 * 1024;
/// Longest rest of a `=y…` line after the decoder consumed its `=y`. Together they stay
/// within [`MAX_LINE_LEN`], so a line split across reads is held to the same limit as one
/// read whole.
const CONTROL_LINE_MAX: usize = MAX_LINE_LEN - 2;
/// Extra capacity the decode buffer keeps, so a closing `\r\n=yend` fits without growing
/// it. Also the most it holds beyond [`MAX_DECODED_LEN`].
pub(crate) const DECODE_SLACK: usize = 64;
/// Least the decode buffer grows by when it is full.
const GROWTH_STEP: usize = 128 * 1024;

/// Where the framer is in the body. The connection applies a different time limit to each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    /// Skipping lines up to `=ybegin`.
    Preamble,
    /// After `=ybegin`, before the first byte of what follows.
    Begun,
    /// Decoding yEnc data.
    Data,
    /// Reading the rest of a `=y…` line.
    Control,
    /// Skipping lines up to the article terminator, to leave the connection in step.
    Drain,
}

/// What [`BodyFramer::advance`] reports besides how much input it took.
#[derive(Debug)]
pub enum Step {
    /// The input is used up; the body is not complete.
    More,
    /// The article is complete: [`BodyFramer::take_body`] has it.
    Done,
    /// The article failed. The input was read through the terminator where the failure
    /// allows it (a header or placement fault), so the connection is in step; after a
    /// length, line or decoder fault it is not and has to be dropped.
    Failed(Error),
}

/// What happens once a drain reaches the terminator.
enum Then {
    /// Fail with this error.
    Fail(Error),
    /// Run the checks that follow a `=yend` line.
    Finish,
}

enum State {
    Preamble,
    Data,
    Control,
    Drain(Then),
    Over,
}

/// Incremental framer of one article body. See the module docs.
#[allow(clippy::struct_excessive_bools)] // Independent facts about one article.
pub struct BodyFramer {
    expect: Option<Expect>,
    workload: Workload,
    state: State,
    /// The `=ybegin` and control line being read, `\n` included.
    line: Vec<u8>,
    /// Bytes of the current drained line so far, `\n` excluded.
    run: usize,
    /// The first two of them, to tell a lone `.` from other lines.
    head: [u8; 2],
    file_size: u64,
    part: Option<u32>,
    total: Option<u32>,
    offset: u64,
    expected: usize,
    /// A later part whose `=ypart` is missing: `offset` stays 0 until its length is known and
    /// [`implied_offset`](Self::implied_offset) can place it. A caller that expects a position
    /// gets no bytes before that.
    unplaced: bool,
    /// Whether the placement was checked against `expect`; a `=ypart` line is only seen by
    /// the decoder, so the check waits for it or the first byte.
    checked: bool,
    /// A misplaced article found mid-data: decoded to its end and discarded, so the
    /// connection stays in step without draining from inside an encoded line.
    wrong: bool,
    /// Whether the data state has been given input yet.
    fed: bool,
    data: DecodingBuffer,
    decoder: DecoderState,
    crc: u32,
    /// The `crc32`/`pcrc32` of `=yend`, once it is read.
    posted: Option<u32>,
    /// Decoded bytes already handed out by [`unsent`](Self::unsent).
    sent: usize,
    /// Decoded bytes that may be handed out: those up to the last decode that left the
    /// article where the caller expects it.
    ready: usize,
}

impl BodyFramer {
    /// A framer for the body behind a `222` status line, counting its decode buffer under
    /// `workload`. With `expect`, an article posted elsewhere fails as
    /// [`Error::Placement`].
    #[must_use]
    pub fn new(workload: Workload, expect: Option<Expect>) -> Self {
        Self {
            expect,
            workload,
            state: State::Preamble,
            line: Vec::new(),
            run: 0,
            head: [0; 2],
            file_size: 0,
            part: None,
            total: None,
            offset: 0,
            expected: 0,
            unplaced: false,
            checked: false,
            wrong: false,
            fed: false,
            data: DecodingBuffer::default(),
            decoder: DecoderState::default(),
            crc: 0,
            posted: None,
            sent: 0,
            ready: 0,
        }
    }

    /// Where the framer is, which says what the next read is waiting for.
    #[must_use]
    pub const fn section(&self) -> Section {
        match self.state {
            State::Preamble => Section::Preamble,
            State::Data if !self.fed => Section::Begun,
            State::Data | State::Over => Section::Data,
            State::Control => Section::Control,
            State::Drain(_) => Section::Drain,
        }
    }

    /// Whether the article is a misplaced one that is only decoded to its end.
    #[must_use]
    pub const fn is_discarding(&self) -> bool {
        self.wrong
    }

    /// The error for input that ends here: a line cut off mid-way is a protocol fault, the
    /// connection closing between lines or inside data is [`Error::Closed`].
    #[must_use]
    pub fn eof(&self) -> Error {
        let cut = match self.state {
            State::Preamble | State::Control => !self.line.is_empty(),
            State::Drain(_) => self.run > 0,
            State::Data | State::Over => false,
        };
        if cut { Error::Protocol } else { Error::Closed }
    }

    /// Decoded bytes the caller may publish now, with their offset in the body. Empty
    /// while the article is not known to be where the caller expects it.
    #[must_use]
    pub fn unsent(&self) -> Option<(usize, &[u8])> {
        let bytes = self.data.as_slice().get(self.sent..self.ready)?;
        (!bytes.is_empty()).then_some((self.sent, bytes))
    }

    /// Records that the bytes [`unsent`](Self::unsent) returned were published.
    pub fn mark_sent(&mut self) {
        self.sent = self.sent.max(self.ready.min(self.data.len()));
    }

    /// The finished article. Call it once, after [`Step::Done`].
    pub fn take_body(&mut self) -> Body {
        Body {
            data: self.data.take_bytes(),
            offset: self.offset,
            file_size: self.file_size,
            part: self.part,
            total: self.total,
            announced: self.expected as u64,
        }
    }

    /// Takes the next bytes of the body. Returns how many it used and what comes next. It
    /// uses all of `input` unless the article ends inside it: the bytes after the
    /// terminator belong to the next reply.
    pub fn advance(&mut self, input: &[u8]) -> (usize, Step) {
        let mut pos = 0;
        while pos < input.len() {
            let rest = &input[pos..];
            let step = match self.state {
                State::Preamble => self.preamble(rest, &mut pos),
                State::Data => self.data_input(rest, &mut pos),
                State::Control => self.control(rest, &mut pos),
                State::Drain(_) => self.drain(rest, &mut pos),
                State::Over => Some(Step::Failed(Error::Protocol)),
            };
            if let Some(step) = step {
                return (pos, step);
            }
        }
        if matches!(self.state, State::Data) && self.data.len() > MAX_DECODED_LEN {
            return (pos, self.fail(Error::TooLarge));
        }
        (pos, Step::More)
    }

    /// Ends the article with `error`, leaving the connection where it is.
    fn fail(&mut self, error: Error) -> Step {
        self.state = State::Over;
        Step::Failed(error)
    }

    /// Fails with `error` once the rest of the article is skipped.
    fn fail_drained(&mut self, error: Error) {
        self.line.clear();
        self.run = 0;
        self.state = State::Drain(Then::Fail(error));
    }

    fn wrong_offset(&self, offset: u64) -> bool {
        self.expect.is_some_and(|expect| expect.offset != offset)
    }

    fn misplaced(&self, offset: u64, len: usize) -> bool {
        self.expect
            .is_some_and(|expect| !expect.admits(offset, len as u64))
    }

    fn placement(&self, offset: u64, len: usize, decoded: Option<usize>) -> Error {
        Error::Placement(Box::new(Placement {
            offset,
            len: len as u64,
            decoded: decoded.map(|n| n as u64),
            file_size: self.file_size,
            part: self.part,
            total: self.total,
            provider: 0,
            providers: 1,
            agree: true,
        }))
    }

    /// The number and count of a part after the first, when they can be right.
    fn later_part(&self) -> Option<(u64, u64)> {
        let (part, total) = (self.part?, self.total?);
        (1 < part && part <= total).then(|| (part.into(), total.into()))
    }

    /// Where a later part that posted no `=ypart` starts, from its number and decoded
    /// length. The last part ends the file; one before it counts only when its length
    /// splits the file evenly.
    // ponytail: an uneven split or a missing `total=` has no answer. Those need the lengths
    // of all earlier parts, so a pass over the whole file.
    fn implied_offset(&self, len: usize) -> Option<u64> {
        let (part, total) = self.later_part()?;
        let len = len as u64;
        let last = self.file_size.checked_sub(len)?;
        if len == 0 || last == 0 {
            return None;
        }
        if part == total {
            return Some(last);
        }
        // No overflow: a `u32` times a length within the decoded limit.
        let even = (total - 1) * len < self.file_size && self.file_size <= total * len;
        even.then_some((part - 1) * len)
    }

    /// Whether the caller expects a position this article does not have yet.
    fn awaits_place(&self) -> bool {
        self.unplaced && self.expect.is_some()
    }

    /// Lines before `=ybegin`.
    fn preamble(&mut self, rest: &[u8], pos: &mut usize) -> Option<Step> {
        match take_line(&mut self.line, rest, MAX_LINE_LEN) {
            Err(error) => return Some(self.fail(error)),
            Ok(None) => *pos += rest.len(),
            Ok(Some(used)) => {
                *pos += used;
                if is_terminator(&self.line) {
                    return Some(self.fail(Error::Yenc("missing =ybegin")));
                }
                if self.line.starts_with(b"=ybegin ") {
                    let size = field::<u64>(&self.line, b"size");
                    self.part = field(&self.line, b"part");
                    self.total = field(&self.line, b"total");
                    self.line.clear();
                    let Some(size) = size else {
                        self.fail_drained(Error::Yenc("missing =ybegin size"));
                        return None;
                    };
                    self.file_size = size;
                    self.unplaced = self.later_part().is_some();
                    self.expected = usize::try_from(size).unwrap_or(usize::MAX);
                    self.state = State::Data;
                } else {
                    self.line.clear();
                }
            }
        }
        None
    }

    /// Room for the decoder: a buffer sized by the announced length, or a small one when
    /// the data starts with `=y`, since a `=ypart` line then gives the real length.
    fn make_room(&mut self, rest: &[u8]) {
        let len = self.data.len();
        if self.data.capacity() == 0 {
            let announced = if rest.first() == Some(&b'=') {
                0
            } else {
                self.expected.min(MAX_DECODED_LEN)
            };
            self.data = DecodingBuffer::with_capacity(announced + DECODE_SLACK, self.workload);
        } else if self.data.capacity() == len {
            // Grow geometrically, so a mis-announced body costs few reallocations, but
            // never past the limit: `reserve` alone could take a body near
            // `MAX_DECODED_LEN` to twice that before `TooLarge`.
            let room = len
                .saturating_mul(2)
                .max(len + GROWTH_STEP)
                .min(MAX_DECODED_LEN + DECODE_SLACK);
            self.data.reserve_exact(room - len);
        }
    }

    /// Decodes yEnc data up to its end, a `=y` line or the terminator.
    fn data_input(&mut self, rest: &[u8], pos: &mut usize) -> Option<Step> {
        self.fed = true;
        if self.data.len() > MAX_DECODED_LEN {
            return Some(self.fail(Error::TooLarge));
        }
        self.make_room(rest);
        let decoded = self.data.len();
        let decoder = &mut self.decoder;
        let (used, end) = self
            .data
            .with(|data| decode_incremental(rest, data, decoder));
        let crc = self.crc;
        self.crc = self.data.with(|data| crc32(crc, &data[decoded..]));
        *pos += used;
        if !self.checked && self.data.len() > decoded {
            self.checked = true;
            self.wrong = !self.unplaced && self.wrong_offset(self.offset);
        }
        if self.wrong {
            self.data.clear();
        } else if !self.awaits_place() && !self.misplaced(self.offset, self.expected) {
            self.ready = self.data.len();
        }
        match end {
            DecodeEnd::None if used == 0 => {
                Some(self.fail(Error::Yenc("decoder made no progress")))
            }
            DecodeEnd::None => None,
            DecodeEnd::Article => Some(self.article_end()),
            DecodeEnd::Control => {
                self.state = State::Control;
                self.line.clear();
                None
            }
        }
    }

    /// The terminator came without a `=yend` line: only the length shows the article is
    /// whole.
    fn article_end(&mut self) -> Step {
        let len = self.data.len();
        if len > MAX_DECODED_LEN {
            return self.fail(Error::TooLarge);
        }
        if self.wrong || (!self.checked && self.wrong_offset(self.offset)) {
            return self.fail(self.placement(self.offset, self.expected, None));
        }
        if len < self.expected {
            return self.fail(Error::Yenc("article ended before its announced size"));
        }
        if self.misplaced(self.offset, len) {
            return self.fail(self.placement(self.offset, self.expected, Some(len)));
        }
        self.state = State::Over;
        Step::Done
    }

    /// The rest of a `=y…` line; data resumes at a line start.
    fn control(&mut self, rest: &[u8], pos: &mut usize) -> Option<Step> {
        if self.data.len() > MAX_DECODED_LEN {
            return Some(self.fail(Error::TooLarge));
        }
        match take_line(&mut self.line, rest, CONTROL_LINE_MAX) {
            Err(error) => return Some(self.fail(error)),
            Ok(None) => {
                *pos += rest.len();
                return None;
            }
            Ok(Some(used)) => *pos += used,
        }
        self.decoder = DecoderState::default();
        self.state = State::Data;
        // Data before a late range line was posted at 0, and its length proves no position.
        if self.unplaced && self.checked && self.line.starts_with(b"part") {
            self.unplaced = false;
            self.wrong = self.wrong_offset(self.offset);
            if self.wrong {
                self.data.clear();
            }
        }
        if self.wrong {
            if self.line.starts_with(b"end") {
                self.fail_drained(self.placement(self.offset, self.expected, None));
            }
        } else if self.line.starts_with(b"part ") {
            self.part_line();
        } else if self.line.starts_with(b"end") {
            // `crc32` is of the whole file, so it only counts for an article that is the
            // whole file: without a part number, or part 1 of 1.
            let whole_file = self.offset == 0
                && self.expected as u64 == self.file_size
                && (self.part.is_none() || (self.part, self.total) == (Some(1), Some(1)));
            let part_crc = crc_field(&self.line, b"pcrc32");
            self.posted = if whole_file {
                part_crc.or_else(|| crc_field(&self.line, b"crc32"))
            } else {
                part_crc
            };
            self.run = 0;
            self.state = State::Drain(Then::Finish);
        }
        self.line.clear();
        None
    }

    /// A `=ypart` line, which sets where the article is and how long.
    fn part_line(&mut self) {
        match parse_ypart(&self.line) {
            Some((begin, len)) if self.wrong_offset(begin) => {
                self.fail_drained(self.placement(begin, len, None));
                return;
            }
            Some((begin, len)) => {
                (self.offset, self.expected) = (begin, len);
                self.unplaced = false;
                if self.data.is_empty() {
                    // Sized by the part, not by the whole file.
                    self.data = DecodingBuffer::default();
                }
            }
            None if !self.checked => {
                self.fail_drained(Error::Yenc("invalid =ypart"));
                return;
            }
            None => {}
        }
        self.checked = true;
    }

    /// Skips lines through the article terminator.
    fn drain(&mut self, rest: &[u8], pos: &mut usize) -> Option<Step> {
        match self.skip_lines(rest) {
            Err(error) => {
                *pos += rest.len();
                Some(self.fail(error))
            }
            Ok((used, false)) => {
                *pos += used;
                None
            }
            Ok((used, true)) => {
                *pos += used;
                let State::Drain(then) = std::mem::replace(&mut self.state, State::Over) else {
                    return Some(Step::Failed(Error::Protocol));
                };
                Some(match then {
                    Then::Fail(error) => Step::Failed(error),
                    Then::Finish => self.end_checks(),
                })
            }
        }
    }

    /// Uses `rest` up to the end of a terminator line, if it holds one.
    fn skip_lines(&mut self, rest: &[u8]) -> Result<(usize, bool), Error> {
        let mut used = 0;
        while used < rest.len() {
            let chunk = &rest[used..];
            let newline = chunk.iter().position(|&b| b == b'\n');
            let text = &chunk[..newline.unwrap_or(chunk.len())];
            for (at, &byte) in text
                .iter()
                .take(2usize.saturating_sub(self.run))
                .enumerate()
            {
                self.head[self.run + at] = byte;
            }
            self.run = self.run.saturating_add(text.len());
            if self.run >= MAX_LINE_LEN {
                return Err(Error::Protocol);
            }
            let Some(at) = newline else {
                return Ok((rest.len(), false));
            };
            used += at + 1;
            let terminator = match self.run {
                1 => self.head[0] == b'.',
                2 => self.head == *b".\r",
                _ => false,
            };
            self.run = 0;
            if terminator {
                return Ok((used, true));
            }
        }
        Ok((used, false))
    }

    /// The checks after a `=yend` line and the rest of the article are read.
    fn end_checks(&mut self) -> Step {
        let len = self.data.len();
        if len > MAX_DECODED_LEN {
            return self.fail(Error::TooLarge);
        }
        if !self.checked && self.wrong_offset(self.offset) {
            return self.fail(self.placement(self.offset, self.expected, None));
        }
        if let Some(expected) = self.posted
            && expected != self.crc
        {
            return self.fail(Error::CrcMismatch {
                expected,
                actual: self.crc,
            });
        }
        // A part that cannot be placed stays at 0, as posted. No later segment takes it
        // there, but a migrated file whose sizes are a guess still plays it.
        if self.unplaced
            && let Some(offset) = self.implied_offset(len)
        {
            (self.offset, self.expected) = (offset, len);
        }
        // SABnzbd keeps an article whose decoded length differs from its headers; only a
        // caller's layout makes that length wrong.
        if self.misplaced(self.offset, len) {
            return self.fail(self.placement(self.offset, self.expected, Some(len)));
        }
        Step::Done
    }
}

/// Appends `input` to `line` through its next `\n`. `Ok(Some(n))` means the line is whole
/// and `n` bytes of `input` were used; `Ok(None)` means all of `input` was taken and the
/// line goes on. A line whose text reaches `max` bytes without a `\n` fails as
/// [`Error::Protocol`].
fn take_line(line: &mut Vec<u8>, input: &[u8], max: usize) -> Result<Option<usize>, Error> {
    let end = input.iter().position(|&b| b == b'\n');
    let text = end.unwrap_or(input.len());
    if line.len().saturating_add(text) >= max {
        return Err(Error::Protocol);
    }
    if let Some(at) = end {
        line.extend_from_slice(&input[..=at]);
        return Ok(Some(at + 1));
    }
    line.extend_from_slice(input);
    Ok(None)
}

/// Whether `line` is the NNTP article terminator.
pub(crate) fn is_terminator(line: &[u8]) -> bool {
    matches!(line, b".\r\n" | b".\n")
}

/// `(offset, len)` from `=ypart begin=… end=…` (one-based, inclusive).
pub(crate) fn parse_ypart(line: &[u8]) -> Option<(u64, usize)> {
    let begin = field::<u64>(line, b"begin")?;
    let end = field::<u64>(line, b"end")?;
    let len = end.checked_sub(begin)?.checked_add(1)?;
    Some((begin.checked_sub(1)?, usize::try_from(len).ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How a body ended, however its input was cut up.
    #[derive(Debug, PartialEq, Eq)]
    enum Outcome {
        /// The decoded body (its `Debug` form) and how much input it took.
        Done(String, usize),
        Failed(String),
        Incomplete,
    }

    /// Feeds `input` in pieces of `cuts` bytes, as a connection would.
    fn run(input: &[u8], cuts: &[usize], expect: Option<Expect>) -> Outcome {
        let mut framer = BodyFramer::new(Workload::Stream, expect);
        let mut at = 0;
        let mut cuts = cuts.iter().copied().chain(std::iter::repeat(usize::MAX));
        while at < input.len() {
            let end = at.saturating_add(cuts.next().unwrap_or(usize::MAX).max(1));
            let end = end.min(input.len());
            let mut piece = &input[at..end];
            while !piece.is_empty() {
                let (used, step) = framer.advance(piece);
                at += used;
                piece = &piece[used..];
                match step {
                    Step::More => assert!(piece.is_empty(), "More with input left"),
                    Step::Done => return Outcome::Done(format!("{:?}", framer.take_body()), at),
                    Step::Failed(error) => return Outcome::Failed(format!("{error:?}")),
                }
            }
        }
        Outcome::Incomplete
    }

    /// The same outcome whole, byte by byte and cut in two at every point.
    #[track_caller]
    fn same_however_cut(input: &[u8], expect: Option<Expect>) -> Outcome {
        let whole = run(input, &[usize::MAX], expect);
        assert_eq!(run(input, &[1], expect), whole, "byte by byte");
        // Every point of a short input; a long one at about a hundred points and the ends.
        let step = (input.len() / 100).max(1);
        let ends = (1..4).chain(input.len().saturating_sub(4)..input.len());
        for cut in (1..input.len()).step_by(step).chain(ends) {
            if cut >= input.len() {
                continue;
            }
            let two = run(input, &[cut], expect);
            // A failure may leave the rest of the input unread; only a finished body
            // says how much input it took.
            assert_eq!(two, whole, "cut at {cut}");
        }
        whole
    }

    fn article(head: &str, data: &[u8], trailer: &str) -> Vec<u8> {
        [
            head.as_bytes(),
            &simd_yenc::encode(data, 128),
            b"\r\n",
            trailer.as_bytes(),
            b".\r\n",
        ]
        .concat()
    }

    fn crc(data: &[u8]) -> String {
        format!("{:08x}", crc32(0, data))
    }

    fn data() -> Vec<u8> {
        (0..=255u8).cycle().take(700).collect()
    }

    #[test]
    fn a_single_part_article_decodes_and_leaves_the_next_reply_unread() {
        let data = data();
        let mut input = article(
            "=ybegin line=128 size=700 name=x\r\n",
            &data,
            &format!("=yend size=700 crc32={}\r\n", crc(&data)),
        );
        let article_len = input.len();
        input.extend_from_slice(b"430 next reply\r\n");
        let Outcome::Done(body, used) = same_however_cut(&input, None) else {
            panic!("not done");
        };
        assert_eq!(used, article_len);
        assert!(body.contains("file_size: 700") && body.contains("announced: 700"));
    }

    #[test]
    fn a_multipart_article_takes_its_offset_and_length_from_ypart() {
        let data = data();
        let input = article(
            "=ybegin part=2 total=3 line=128 size=5000 name=x\r\n=ypart begin=1001 end=1700\r\n",
            &data,
            &format!("=yend size=700 part=2 pcrc32={}\r\n", crc(&data)),
        );
        let outcome = same_however_cut(&input, Some(Expect::exact(1000, 700)));
        let Outcome::Done(body, _) = outcome else {
            panic!("{outcome:?}");
        };
        assert!(body.contains("offset: 1000") && body.contains("announced: 700"));
    }

    #[test]
    fn junk_before_ybegin_is_skipped() {
        let data = data();
        let input = [
            b"X-Header: yes\r\n\r\n".as_slice(),
            &article("=ybegin line=128 size=700 name=x\r\n", &data, ""),
        ]
        .concat();
        assert!(matches!(same_however_cut(&input, None), Outcome::Done(..)));
    }

    #[test]
    fn faults_are_the_same_however_the_input_is_cut() {
        let data = data();
        let wrong_crc = article(
            "=ybegin line=128 size=700 name=x\r\n",
            &data,
            "=yend size=700 crc32=00000001\r\n",
        );
        let cases: [(&str, Vec<u8>, Option<Expect>, &str); 9] = [
            ("crc", wrong_crc, None, "CrcMismatch"),
            (
                "no ybegin",
                b"just text\r\n.\r\n".to_vec(),
                None,
                "Yenc(\"missing =ybegin\")",
            ),
            (
                "no size",
                b"=ybegin line=128 name=x\r\nabc\r\n.\r\n".to_vec(),
                None,
                "Yenc(\"missing =ybegin size\")",
            ),
            (
                "bad ypart",
                b"=ybegin part=1 line=128 size=9 name=x\r\n=ypart begin=x\r\nabc\r\n.\r\n".to_vec(),
                None,
                "Yenc(\"invalid =ypart\")",
            ),
            (
                "short",
                article("=ybegin line=128 size=9000 name=x\r\n", &data, ""),
                None,
                "Yenc(\"article ended before its announced size\")",
            ),
            (
                "elsewhere by ypart",
                article(
                    "=ybegin part=2 line=128 size=5000 name=x\r\n=ypart begin=1001 end=1700\r\n",
                    &data,
                    "",
                ),
                Some(Expect::exact(0, 700)),
                "Placement",
            ),
            (
                "elsewhere by data",
                article(
                    "=ybegin line=128 size=700 name=x\r\n",
                    &data,
                    "=yend size=700\r\n",
                ),
                Some(Expect::at(5)),
                "Placement",
            ),
            (
                "wrong length",
                article("=ybegin line=128 size=700 name=x\r\n", &data, ""),
                Some(Expect::exact(0, 699)),
                "Placement",
            ),
            (
                "cut off",
                b"=ybegin line=128 size=9 name=x\r\nab".to_vec(),
                None,
                "",
            ),
        ];
        for (name, input, expect, want) in cases {
            let outcome = same_however_cut(&input, expect);
            match outcome {
                Outcome::Failed(error) => assert!(error.contains(want), "{name}: {error}"),
                Outcome::Incomplete => assert_eq!(want, "", "{name}: incomplete"),
                Outcome::Done(..) => panic!("{name}: done"),
            }
        }
    }

    #[test]
    fn a_header_fault_reads_to_the_terminator_so_the_connection_stays_in_step() {
        let mut input = b"=ybegin line=128 name=x\r\nabc\r\n..\r\n.\r\n".to_vec();
        let tail = input.len();
        input.extend_from_slice(b"next");
        let mut framer = BodyFramer::new(Workload::Stream, None);
        let (used, step) = framer.advance(&input);
        assert_eq!(used, tail);
        assert!(matches!(step, Step::Failed(Error::Yenc(_))));
    }

    #[test]
    fn a_line_has_one_length_limit_whole_or_cut() {
        let long = |len: usize| {
            let mut line = b"=ybegin line=128 size=1 name=".to_vec();
            line.resize(len - 2, b'x');
            line.extend_from_slice(b"\r\n");
            [line, b"=yend size=1\r\n.\r\n".to_vec()].concat()
        };
        // Skipped as a preamble line, the longest one that fits is not a fault.
        let fits = [vec![b'x'; MAX_LINE_LEN - 2], b"\r\n".to_vec()].concat();
        let input = [fits, long(100), b".\r\n".to_vec()].concat();
        let _ = same_however_cut(&input, None);
        let too_long = [vec![b'x'; MAX_LINE_LEN - 1], b"\r\n".to_vec()].concat();
        assert!(matches!(
            same_however_cut(&too_long, None),
            Outcome::Failed(error) if error.contains("Protocol")
        ));
    }

    #[test]
    fn a_body_over_the_limit_fails_the_same_whole_or_cut() {
        let big = vec![7u8; MAX_DECODED_LEN + 10];
        let encoded = simd_yenc::encode(&big, 128);
        // The end of the body in the same read as the data, with a `=yend` line, with a
        // late `=ypart` line, and with only the terminator.
        let trailers: [&[u8]; 3] = [
            b"\r\n=yend size=1\r\n.\r\n",
            b"\r\n=ypart begin=1 end=5\r\nabc\r\n.\r\n",
            b"\r\n.\r\n",
        ];
        for trailer in trailers {
            let input = [
                b"=ybegin line=128 size=1 name=x\r\n".as_slice(),
                &encoded,
                trailer,
            ]
            .concat();
            let whole = run(&input, &[usize::MAX], None);
            assert!(
                matches!(&whole, Outcome::Failed(error) if error.contains("TooLarge")),
                "{whole:?}"
            );
            assert_eq!(run(&input, &[1 << 20], None), whole, "in 1 MiB pieces");
            assert_eq!(run(&input, &[4099], None), whole, "in odd pieces");
        }
    }

    #[test]
    fn the_section_says_which_limit_applies() {
        let mut framer = BodyFramer::new(Workload::Stream, None);
        assert_eq!(framer.section(), Section::Preamble);
        framer.advance(b"=ybegin line=128 size=9 name=x\r\n");
        assert_eq!(framer.section(), Section::Begun);
        framer.advance(b"abc");
        assert_eq!(framer.section(), Section::Data);
        framer.advance(b"\r\n=y");
        assert_eq!(framer.section(), Section::Control);
        framer.advance(b"end size=3\r\n");
        assert_eq!(framer.section(), Section::Drain);
        assert!(matches!(framer.eof(), Error::Closed));
        framer.advance(b"half");
        assert!(matches!(framer.eof(), Error::Protocol));
    }

    #[test]
    fn decoded_bytes_are_handed_out_once_and_only_where_the_article_belongs() {
        let mut framer = BodyFramer::new(Workload::Stream, Some(Expect::exact(0, 3)));
        framer.advance(b"=ybegin line=128 size=3 name=x\r\n");
        framer.advance(b"abc");
        let (at, bytes) = framer.unsent().expect("bytes");
        // yEnc: each byte is the plain one plus 42.
        assert_eq!(
            (at, bytes),
            (0, [b'a' - 42, b'b' - 42, b'c' - 42].as_slice())
        );
        framer.mark_sent();
        assert!(framer.unsent().is_none());

        let mut elsewhere = BodyFramer::new(Workload::Stream, Some(Expect::exact(5, 3)));
        elsewhere.advance(b"=ybegin line=128 size=3 name=x\r\nabc");
        assert!(elsewhere.is_discarding());
        assert!(elsewhere.unsent().is_none());
    }

    #[test]
    fn a_wide_crc_and_a_single_part_pcrc32_are_checked() {
        let data = data();
        let (good, bad) = (crc32(0, &data), crc32(0, &data) ^ 1);
        let first_of_two =
            "=ybegin part=1 total=2 line=128 size=1400 name=x\r\n=ypart begin=1 end=700\r\n";
        let single = "=ybegin line=128 size=700 name=x\r\n";
        let one_of_one =
            "=ybegin part=1 total=1 line=128 size=700 name=x\r\n=ypart begin=1 end=700\r\n";
        let last_of_two =
            "=ybegin part=2 total=2 line=128 size=1400 name=x\r\n=ypart begin=701 end=1400\r\n";
        let slice = "=ybegin line=128 size=1400 name=x\r\n=ypart begin=701 end=1400\r\n";
        // `(header, trailer, whether the article fails its CRC)`.
        let cases = [
            (first_of_two, format!("pcrc32=ffffffff{good:08x}"), false),
            (first_of_two, format!("pcrc32=ffffffff{bad:08x}"), true),
            (single, format!("pcrc32={good:08x}"), false),
            (single, format!("pcrc32={bad:08x}"), true),
            (one_of_one, format!("part=1 crc32={good:08x}"), false),
            (one_of_one, format!("part=1 crc32={bad:08x}"), true),
            // A whole-file `crc32` is never compared against one part.
            (last_of_two, format!("part=2 crc32={bad:08x}"), false),
            (slice, format!("crc32={bad:08x}"), false),
        ];
        for (head, trailer, mismatch) in cases {
            let input = article(head, &data, &format!("=yend size=700 {trailer}\r\n"));
            let outcome = same_however_cut(&input, None);
            match outcome {
                Outcome::Done(..) => assert!(!mismatch, "{head}{trailer}"),
                Outcome::Failed(error) => {
                    assert!(
                        mismatch && error.contains("CrcMismatch"),
                        "{head}{trailer}: {error}"
                    );
                }
                Outcome::Incomplete => panic!("{head}{trailer}: incomplete"),
            }
        }
    }

    #[test]
    fn a_later_part_without_ypart_is_placed_by_its_number() {
        // Numbers, file size, decoded length and the offset they give, if any.
        let cases = [
            // Three articles of 4, 4 and 2 bytes.
            ("part=2 total=3", 10, 4, Some(4)),
            ("part=3 total=3", 10, 2, Some(8)),
            // Not an even split, no part count, or numbers that cannot be right.
            ("part=2 total=3", 10, 3, None),
            ("part=2 total=3", 10, 5, None),
            ("part=2", 10, 4, None),
            ("part=4 total=3", 10, 4, None),
            // The whole file, whatever its number.
            ("part=2 total=2", 4, 4, None),
        ];
        for (number, size, len, offset) in cases {
            let data = vec![b'a'; len];
            let input = article(
                &format!("=ybegin {number} line=128 size={size} name=x\r\n"),
                &data,
                &format!("=yend size={len} pcrc32={}\r\n", crc(&data)),
            );
            // A reader that expects the part's place, or any other when it has none.
            let expect = Expect::exact(offset.unwrap_or(1), u32::try_from(len).unwrap());
            let mut framer = BodyFramer::new(Workload::Stream, Some(expect));
            for byte in &input {
                framer.advance(std::slice::from_ref(byte));
                assert!(framer.unsent().is_none(), "{number}: published unplaced");
            }
            match same_however_cut(&input, Some(expect)) {
                Outcome::Done(body, _) => {
                    let at = offset.expect(number);
                    assert!(body.contains(&format!("offset: {at},")), "{number}: {body}");
                }
                Outcome::Failed(error) => {
                    assert!(
                        offset.is_none() && error.contains("Placement"),
                        "{number}: {error}"
                    );
                }
                Outcome::Incomplete => panic!("{number}: incomplete"),
            }
            // Without a position to check against, the article is read as posted.
            let Outcome::Done(body, _) = same_however_cut(&input, None) else {
                panic!("{number}: not done");
            };
            let at = offset.unwrap_or(0);
            assert!(body.contains(&format!("offset: {at},")), "{number}: {body}");
        }
    }

    #[test]
    fn data_before_a_late_ypart_is_never_placed() {
        for late in [
            "=ypart begin=5 end=8\r\n",
            "=ypart begin=5 end=\r\n",
            "=ypart \r\n",
            "=ypart begin=5 end=\r\n=ypart begin=5 end=8\r\n",
        ] {
            // Four decoded bytes, the length of an even part 2, split by the late range.
            let input = format!(
                "=ybegin part=2 total=3 line=128 size=10 name=x\r\nK\r\n{late}LMN\r\n=yend size=4\r\n.\r\n"
            );
            let outcome = same_however_cut(input.as_bytes(), Some(Expect::exact(4, 4)));
            let Outcome::Failed(error) = outcome else {
                panic!("{late:?}: {outcome:?}");
            };
            assert!(error.contains("Placement"), "{late:?}: {error}");
        }
    }
}
