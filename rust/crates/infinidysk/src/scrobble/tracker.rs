//! #1381: the plays in progress, one per access link and title, and what is due to be said
//! about them.

use std::collections::HashMap;

use uuid::Uuid;

use super::plays::{Event, Play, Sample};
use super::send::Action;

/// One read of a file, as the tracker looks at it.
pub trait Source: Send {
    fn sample(&self) -> Sample;
}

/// Whose play it is.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub access_id: Uuid,
    /// `{type}:{id}` of the title.
    pub content: String,
}

/// Something to tell the service about one play.
#[derive(Clone, Debug)]
pub struct Due {
    pub access_id: Uuid,
    pub content: String,
    pub action: Action,
    pub progress: f64,
}

struct Tracked {
    play: Play,
    reads: Vec<Box<dyn Source>>,
}

#[derive(Default)]
pub struct Tracker {
    plays: HashMap<Key, Tracked>,
}

impl Tracker {
    #[must_use]
    pub fn contains(&self, key: &Key) -> bool {
        self.plays.contains_key(key)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.plays.is_empty()
    }

    /// Adds a read to the play of `key`, starting one if there is none.
    pub fn open(&mut self, key: Key, read: Box<dyn Source>) {
        self.plays
            .entry(key)
            .or_insert_with(|| Tracked {
                play: Play::new(),
                reads: Vec::new(),
            })
            .reads
            .push(read);
    }

    pub fn set_duration(&mut self, key: &Key, duration_ms: Option<u64>) {
        if let Some(tracked) = self.plays.get_mut(key) {
            tracked.play.set_duration(duration_ms);
        }
    }

    /// Looks at every read and returns what has become due.
    pub fn tick(&mut self, now_ms: i64) -> Vec<Due> {
        let mut due = Vec::new();
        self.plays.retain(|key, tracked| {
            let samples: Vec<Sample> = tracked.reads.iter().map(|r| r.sample()).collect();
            let event = tracked.play.tick(now_ms, &samples);
            // A closed read was counted in this tick; it has nothing more to say.
            let mut open = samples.iter().map(|s| s.closed_ms.is_none());
            tracked.reads.retain(|_| open.next().unwrap_or(false));
            if let Some(event) = event {
                due.extend(say(key, event));
            }
            !tracked.play.is_over()
        });
        due
    }

    /// Ends every play, for a shutdown.
    pub fn stop_all(&mut self, now_ms: i64) -> Vec<Due> {
        let mut due = self.tick(now_ms);
        for (key, mut tracked) in self.plays.drain() {
            due.extend(tracked.play.end().and_then(|event| say(&key, event)));
        }
        due
    }
}

fn say(key: &Key, event: Event) -> Option<Due> {
    let (action, progress) = match event {
        Event::Start(p) => (Action::Start, p),
        Event::Stop(p) => (Action::Stop, p),
        Event::Nothing => return None,
    };
    Some(Due {
        access_id: key.access_id,
        content: key.content.clone(),
        action,
        progress,
    })
}

#[cfg(test)]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    const SIZE: u64 = 1_000_000_000;
    const HOUR: u64 = 3_600_000;

    /// A read that has played up to `to` of the file.
    #[derive(Default)]
    struct Fake {
        opened: i64,
        closed: Mutex<Option<i64>>,
        to: Mutex<f64>,
        session: u64,
    }

    impl Source for Arc<Fake> {
        fn sample(&self) -> Sample {
            let pos = (*self.to.lock().unwrap() * SIZE as f64) as u64;
            Sample {
                session: self.session,
                opened_ms: self.opened,
                closed_ms: *self.closed.lock().unwrap(),
                pos,
                served: pos,
                size: SIZE,
            }
        }
    }

    fn key(person: Uuid) -> Key {
        Key {
            access_id: person,
            content: "movie:tt0000001".to_owned(),
        }
    }

    /// Plays `reads` for `seconds`, one tick every five.
    fn run(tracker: &mut Tracker, reads: &[&Arc<Fake>], from: i64, seconds: i64) -> Vec<Due> {
        let mut out = Vec::new();
        for s in (5..=seconds).step_by(5) {
            let now = from + s * 1000;
            for read in reads {
                *read.to.lock().unwrap() = s as f64 * 1000.0 / HOUR as f64;
            }
            out.extend(tracker.tick(now));
        }
        out
    }

    fn open(tracker: &mut Tracker, person: Uuid, session: u64) -> Arc<Fake> {
        let read = Arc::new(Fake {
            session,
            ..Fake::default()
        });
        tracker.open(key(person), Box::new(Arc::clone(&read)));
        tracker.set_duration(&key(person), Some(HOUR));
        read
    }

    #[test]
    fn two_people_with_their_own_links_are_two_plays() {
        let mut tracker = Tracker::default();
        let (anna, ben) = (Uuid::new_v4(), Uuid::new_v4());
        let first = open(&mut tracker, anna, 1);
        let second = open(&mut tracker, ben, 2);
        let due = run(&mut tracker, &[&first, &second], 0, 300);
        assert_eq!(due.len(), 2);
        let mut people: Vec<Uuid> = due.iter().map(|d| d.access_id).collect();
        people.sort_unstable();
        let mut expected = vec![anna, ben];
        expected.sort_unstable();
        assert_eq!(people, expected);
        assert!(due.iter().all(|d| d.action == Action::Start));
    }

    #[test]
    fn two_reads_of_one_title_are_one_play_that_stops_once() {
        let mut tracker = Tracker::default();
        let person = Uuid::new_v4();
        let first = open(&mut tracker, person, 1);
        let second = open(&mut tracker, person, 2);
        assert_eq!(run(&mut tracker, &[&first, &second], 0, 300).len(), 1);
        *first.closed.lock().unwrap() = Some(300_000);
        *second.closed.lock().unwrap() = Some(300_000);
        assert!(tracker.tick(305_000).is_empty());
        let due = tracker.tick(305_000 + 120_000);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].action, Action::Stop);
        assert!(tracker.is_empty());
    }

    #[test]
    fn shutting_down_stops_what_had_started_and_drops_the_rest() {
        let mut tracker = Tracker::default();
        let person = Uuid::new_v4();
        let started = open(&mut tracker, person, 1);
        run(&mut tracker, &[&started], 0, 300);
        open(&mut tracker, Uuid::new_v4(), 2);
        let due = tracker.stop_all(301_000);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].access_id, person);
        assert_eq!(due[0].action, Action::Stop);
        assert!(tracker.is_empty());
    }
}
