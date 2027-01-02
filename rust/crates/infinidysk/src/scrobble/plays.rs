//! #1381: one play out of the sessions of one file. A player opens several range requests,
//! reconnects after a seek and may read the end of a file before it starts, so the session
//! list is not the play. This is the pure part: samples in, at most one event out.

// Byte counts and milliseconds of one file are far below 2^52, where an f64 stays exact.
#![allow(clippy::cast_precision_loss)]

use std::collections::HashMap;

/// A play ends after this long without an open session.
pub const IDLE_MS: i64 = 2 * 60 * 1000;
/// A play is reported once this much of it has been played, or half of a shorter runtime.
const START_AFTER_MS: u64 = 2 * 60 * 1000;
/// A session with less than this served is a probe of a header or an index, not the read
/// that follows the playback.
const MIN_MAIN: u64 = 4 * 1024 * 1024;
/// Without a runtime, this many bytes stand for "more than a probe".
const NO_RUNTIME_BYTES: u64 = 64 * 1024 * 1024;
/// A read that starts past this is a look for the index at the end, unless it goes on
/// where the playback stood.
const INDEX_FROM: f64 = 0.95;
/// A look for the index is over within this; a read of the end that lasts longer, with
/// nothing else open, is the person watching the end.
const INDEX_LOOK_MS: i64 = 30_000;
/// A new read that starts this close to where the last one stood continues it.
const CONTINUES: f64 = 0.02;
/// The most a play without a runtime reports: below the 80 % a service marks as watched.
const UNKNOWN_RUNTIME_CAP: f64 = 0.79;

/// One session of the play's file as it stands.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub session: u64,
    pub opened_ms: i64,
    /// Set once the session has ended.
    pub closed_ms: Option<i64>,
    /// The read position in the file.
    pub pos: u64,
    /// Bytes the session has served, so it began at `pos - served`.
    pub served: u64,
    pub size: u64,
}

impl Sample {
    fn fraction(bytes: u64, size: u64) -> f64 {
        if size == 0 {
            return 0.0;
        }
        (bytes as f64 / size as f64).clamp(0.0, 1.0)
    }

    fn from(&self) -> f64 {
        Self::fraction(self.pos.saturating_sub(self.served), self.size)
    }

    fn to(&self) -> f64 {
        Self::fraction(self.pos, self.size)
    }
}

/// What to report. Progress is a percentage from 0 to 100.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    Start(f64),
    Stop(f64),
    /// The play is over and never was one: nothing to report.
    Nothing,
}

/// The read that the estimate follows, and where time was last measured from.
struct Anchor {
    session: u64,
    at_ms: i64,
    fraction: f64,
    /// The position the read had reached when it was last seen.
    reached: f64,
    /// The size of the file that read is of.
    size: u64,
}

#[derive(Default)]
pub struct Play {
    duration_ms: Option<u64>,
    anchor: Option<Anchor>,
    /// Bytes served by each session, the highest value seen.
    served: HashMap<u64, u64>,
    /// How long at least one read was open.
    played_ms: u64,
    last_tick_ms: Option<i64>,
    /// When a read was last open.
    last_open_ms: i64,
    /// The estimate, as a fraction of the file.
    progress: f64,
    started: bool,
    over: bool,
}

impl Play {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The runtime, once known.
    pub fn set_duration(&mut self, duration_ms: Option<u64>) {
        self.duration_ms = duration_ms.filter(|d| *d > 0);
    }

    #[must_use]
    pub const fn has_duration(&self) -> bool {
        self.duration_ms.is_some()
    }

    #[must_use]
    pub const fn is_over(&self) -> bool {
        self.over
    }

    #[must_use]
    pub fn percent(&self) -> f64 {
        self.progress * 100.0
    }

    /// Takes the sessions of the file as they are at `now_ms`: the open ones and those that
    /// closed since the last call.
    pub fn tick(&mut self, now_ms: i64, sessions: &[Sample]) -> Option<Event> {
        if self.over {
            return None;
        }
        let since = self.last_tick_ms.replace(now_ms);
        if sessions.is_empty() {
            if since.is_none() {
                self.last_open_ms = now_ms;
            }
            return (now_ms - self.last_open_ms >= IDLE_MS).then(|| self.finish());
        }
        // Time counts while a read was open, up to the moment the last one closed.
        let until = sessions
            .iter()
            .map(|s| s.closed_ms.unwrap_or(now_ms))
            .max()
            .unwrap_or(now_ms);
        let first = sessions.iter().map(|s| s.opened_ms).min().unwrap_or(until);
        let from = since.map_or(first, |t| t.max(first));
        self.played_ms += u64::try_from(until - from).unwrap_or(0);
        self.last_open_ms = until;
        for session in sessions {
            if !self.is_index_read(now_ms, session, sessions) {
                let seen = self.served.entry(session.session).or_insert(0);
                *seen = (*seen).max(session.served);
            }
        }
        self.follow(now_ms, sessions);
        if !self.started && self.is_playback() {
            self.started = true;
            return Some(Event::Start(self.percent()));
        }
        None
    }

    fn is_index_read(&self, now_ms: i64, session: &Sample, sessions: &[Sample]) -> bool {
        let goes_on = self.anchor.as_ref().is_some_and(|a| {
            a.session == session.session || (session.from() - a.reached).abs() <= CONTINUES
        });
        let beside_another = sessions
            .iter()
            .any(|s| s.closed_ms.is_none() && s.from() < INDEX_FROM);
        let short = session.closed_ms.unwrap_or(now_ms) - session.opened_ms < INDEX_LOOK_MS;
        session.from() >= INDEX_FROM && !goes_on && (beside_another || short)
    }

    /// Moves the estimate along the read that serves the most.
    fn follow(&mut self, now_ms: i64, sessions: &[Sample]) {
        let Some(main) = sessions
            .iter()
            .filter(|s| s.served >= MIN_MAIN && !self.is_index_read(now_ms, s, sessions))
            .max_by_key(|s| (s.served, s.session))
        else {
            return;
        };
        let anchor = match self.anchor.take() {
            Some(a) if a.session == main.session => a,
            // A reconnect that goes on where the last read stood keeps its clock.
            Some(a) if (main.from() - a.reached).abs() <= CONTINUES => Anchor {
                session: main.session,
                ..a
            },
            _ => Anchor {
                session: main.session,
                at_ms: main.opened_ms,
                fraction: main.from(),
                reached: main.from(),
                size: main.size,
            },
        };
        let time = main.closed_ms.unwrap_or(now_ms);
        let estimate = match self.duration_ms {
            Some(duration) => {
                let elapsed = u64::try_from(time - anchor.at_ms).unwrap_or(0);
                main.to()
                    .min(anchor.fraction + elapsed as f64 / duration as f64)
            }
            None => main.to().min(UNKNOWN_RUNTIME_CAP),
        };
        self.progress = estimate.clamp(0.0, 1.0);
        self.anchor = Some(Anchor {
            reached: main.to(),
            size: main.size,
            ..anchor
        });
    }

    /// Whether this is someone playing, not a scan, a probe or a download that ends at once.
    fn is_playback(&self) -> bool {
        let Some(anchor) = &self.anchor else {
            return false;
        };
        let served: u64 = self.served.values().sum();
        let need_ms = self
            .duration_ms
            .map_or(START_AFTER_MS, |d| START_AFTER_MS.min(d / 2));
        if self.played_ms < need_ms {
            return false;
        }
        match self.duration_ms {
            // More than the bytes those minutes of the film take.
            Some(duration) => {
                served as f64 >= anchor.size as f64 * need_ms as f64 / duration as f64
            }
            None => served >= NO_RUNTIME_BYTES,
        }
    }

    /// Ends the play now, as at a shutdown; `None` when it is over already.
    pub fn end(&mut self) -> Option<Event> {
        (!self.over).then(|| self.finish())
    }

    fn finish(&mut self) -> Event {
        self.over = true;
        if self.started {
            Event::Stop(self.percent())
        } else {
            Event::Nothing
        }
    }
}

#[cfg(test)]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
mod tests {
    use super::*;

    const GB: u64 = 1_000_000_000;
    const HOUR: u64 = 3_600_000;

    /// A read of `size` bytes from `from`, as fraction of a file, up to `to`, as of `now`.
    fn read(session: u64, opened: i64, from: f64, to: f64, size: u64) -> Sample {
        let at = |f: f64| (f * size as f64) as u64;
        Sample {
            session,
            opened_ms: opened,
            closed_ms: None,
            pos: at(to),
            served: at(to) - at(from),
            size,
        }
    }

    /// Feeds one steadily played session from `from` for `seconds`, starting at `start_ms`.
    fn play_for(
        play: &mut Play,
        session: u64,
        start_ms: i64,
        from: f64,
        seconds: i64,
    ) -> Vec<Event> {
        let mut out = Vec::new();
        for s in (5..=seconds).step_by(5) {
            let now = start_ms + s * 1000;
            let to = from + (s as f64 * 1000.0) / HOUR as f64;
            out.extend(play.tick(now, &[read(session, start_ms, from, to.min(1.0), GB)]));
        }
        out
    }

    fn idle(play: &mut Play, now: i64) -> Option<Event> {
        play.tick(now, &[])
    }

    fn movie() -> Play {
        let mut play = Play::new();
        play.set_duration(Some(HOUR));
        play
    }

    #[test]
    fn a_play_starts_after_two_minutes_and_stops_once_nothing_is_open() {
        let mut play = movie();
        let events = play_for(&mut play, 1, 0, 0.0, 600);
        assert!(matches!(events[..], [Event::Start(p)] if (2.0..6.0).contains(&p)));
        assert_eq!(
            idle(&mut play, 600_000 + 60_000),
            None,
            "still may reconnect"
        );
        let stop = idle(&mut play, 600_000 + 121_000);
        assert!(
            matches!(stop, Some(Event::Stop(p)) if (15.0..18.0).contains(&p)),
            "{stop:?}"
        );
        assert!(play.is_over());
    }

    #[test]
    fn a_library_scan_reading_start_and_end_is_no_play() {
        let mut play = movie();
        for tick in 1..10 {
            let now = tick * 5000;
            let head = read(1, 0, 0.0, 0.01, GB);
            let tail = read(2, 0, 0.99, 1.0, GB);
            assert_eq!(play.tick(now, &[head, tail]), None);
        }
        assert_eq!(idle(&mut play, 300_000), Some(Event::Nothing));
    }

    #[test]
    fn a_fast_download_of_the_whole_file_is_not_watched() {
        let mut play = movie();
        let mut events = Vec::new();
        for s in (5..=200).step_by(5) {
            let to = (f64::from(s) / 60.0).min(1.0);
            events.extend(play.tick(i64::from(s) * 1000, &[read(1, 0, 0.0, to, GB)]));
        }
        let Some(Event::Stop(p)) = idle(&mut play, 400_000) else {
            panic!("{events:?}");
        };
        assert!(p < 10.0, "{p}");
    }

    #[test]
    fn playing_to_the_end_passes_the_watched_mark() {
        let mut play = movie();
        let events = play_for(&mut play, 1, 0, 0.0, 3600);
        assert_eq!(events.len(), 1);
        let Some(Event::Stop(p)) = idle(&mut play, 3_600_000 + 130_000) else {
            panic!("no stop");
        };
        assert!(p > 95.0, "{p}");
    }

    #[test]
    fn a_second_range_for_the_end_does_not_move_the_position() {
        let mut play = movie();
        for s in (5..=600).step_by(5) {
            let main = read(1, 0, 0.0, s as f64 / 3600.0, GB);
            let tail = read(2, 0, 0.998, 1.0, GB);
            play.tick(s * 1000, &[main, tail]);
        }
        let Some(Event::Stop(p)) = idle(&mut play, 900_000) else {
            panic!("no stop");
        };
        assert!((15.0..18.0).contains(&p), "{p}");
    }

    #[test]
    fn a_big_read_of_the_end_while_the_start_is_slow_is_not_progress() {
        let mut play = movie();
        for s in (5..=300).step_by(5) {
            let main = read(1, 0, 0.0, 0.005, GB);
            let index = read(2, 0, 0.97, 1.0, GB);
            play.tick(s * 1000, &[main, index]);
        }
        let end = idle(&mut play, 600_000);
        assert!(
            matches!(end, Some(Event::Nothing | Event::Stop(0.0..5.0))),
            "{end:?}"
        );
    }

    #[test]
    fn watching_on_from_near_the_end_counts() {
        let mut play = movie();
        let events = play_for(&mut play, 1, 0, 0.96, 140);
        assert!(
            matches!(events[..], [Event::Start(p)] if p >= 95.0),
            "{events:?}"
        );

        let mut play = movie();
        play_for(&mut play, 1, 0, 0.0, 300);
        play_for(&mut play, 2, 300_000, 0.97, 60);
        let stop = idle(&mut play, 600_000);
        assert!(
            matches!(stop, Some(Event::Stop(p)) if p >= 97.0),
            "{stop:?}"
        );
    }

    #[test]
    fn a_seek_moves_the_progress_and_a_reconnect_does_not() {
        let mut play = movie();
        play_for(&mut play, 1, 0, 0.0, 300);
        // A reconnect of the same read, continuing where it was: the time keeps counting.
        play_for(&mut play, 2, 300_000, 300.0 / 3600.0, 300);
        // Jump to half of the film.
        play_for(&mut play, 3, 600_000, 0.5, 300);
        let Some(Event::Stop(p)) = idle(&mut play, 1_200_000) else {
            panic!("no stop");
        };
        assert!((55.0..60.0).contains(&p), "{p}");
    }

    #[test]
    fn a_failover_to_a_release_of_another_size_keeps_the_play() {
        let mut play = movie();
        play_for(&mut play, 1, 0, 0.0, 600);
        let mut events = Vec::new();
        for s in (5..=300).step_by(5) {
            let now = 600_000 + s * 1000;
            let to = (600 + s) as f64 / 3600.0;
            events.extend(play.tick(now, &[read(2, 600_000, 600.0 / 3600.0, to, 2 * GB)]));
        }
        assert!(events.is_empty(), "the start went out already: {events:?}");
        let Some(Event::Stop(p)) = idle(&mut play, 1_200_000) else {
            panic!("no stop");
        };
        assert!((22.0..26.0).contains(&p), "{p}");
    }

    #[test]
    fn without_a_runtime_nothing_is_marked_watched() {
        let mut play = Play::new();
        let events = play_for(&mut play, 1, 0, 0.0, 3600);
        assert!(matches!(events[..], [Event::Start(_)]));
        let Some(Event::Stop(p)) = idle(&mut play, 4_000_000) else {
            panic!("no stop");
        };
        assert!(p <= 79.0, "{p}");
    }
}
