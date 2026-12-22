//! Runs a [`Source`] on its own thread, so a slow hub or a stuck CLI never holds up a key press.
//!
//! One thread, one job at a time, in the order asked: a snapshot asked for after an action
//! always shows that action's result.

use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use crate::source::{Action, Snapshot, Source, SourceError};

enum Job {
    Snapshot,
    Act(Action),
}

#[derive(Debug)]
// Passed once per refresh; boxing the snapshot would buy nothing.
#[allow(clippy::large_enum_variant)]
pub enum Answer {
    Snapshot(Result<Snapshot, SourceError>),
    Acted(Result<String, String>),
}

/// The thread is gone (it panicked); no answer will ever come.
#[derive(Debug, PartialEq, Eq)]
pub struct Stopped;

/// Dropping it abandons the thread: a job in progress runs on, its answer goes nowhere.
pub struct Worker {
    jobs: Sender<Job>,
    answers: Receiver<Answer>,
    outstanding: usize,
    since: Instant,
}

impl Worker {
    pub fn spawn(mut source: impl Source + Send + 'static) -> Self {
        let (jobs, todo) = mpsc::channel();
        let (tx, answers) = mpsc::channel();
        std::thread::spawn(move || {
            for job in todo {
                let answer = match job {
                    Job::Snapshot => Answer::Snapshot(source.snapshot()),
                    Job::Act(a) => Answer::Acted(source.act(&a)),
                };
                if tx.send(answer).is_err() {
                    return;
                }
            }
        });
        Self {
            jobs,
            answers,
            outstanding: 0,
            since: Instant::now(),
        }
    }

    fn send(&mut self, job: Job, now: Instant) {
        if self.outstanding == 0 {
            self.since = now;
        }
        self.outstanding += 1;
        // A dead thread shows up as `Stopped` on the next poll.
        let _ = self.jobs.send(job);
    }

    pub fn snapshot(&mut self, now: Instant) {
        self.send(Job::Snapshot, now);
    }

    pub fn act(&mut self, action: Action, now: Instant) {
        self.send(Job::Act(action), now);
    }

    pub fn busy(&self) -> bool {
        self.outstanding > 0
    }

    /// How long the job in progress has been running; `None` when idle.
    pub fn waiting(&self, now: Instant) -> Option<Duration> {
        self.busy()
            .then(|| now.saturating_duration_since(self.since))
    }

    /// The next finished job, if any. Never blocks.
    pub fn poll(&mut self, now: Instant) -> Result<Option<Answer>, Stopped> {
        match self.answers.try_recv() {
            Ok(a) => {
                self.outstanding -= 1;
                self.since = now;
                Ok(Some(a))
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(Stopped),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each job waits for a go from the test, so nothing here depends on timing.
    struct Gated {
        go: Receiver<()>,
        acted: usize,
    }

    impl Source for Gated {
        fn snapshot(&mut self) -> Result<Snapshot, SourceError> {
            self.go.recv().expect("gate");
            Ok(Snapshot {
                project: format!("after {} actions", self.acted),
                ..Snapshot::default()
            })
        }
        fn act(&mut self, action: &Action) -> Result<String, String> {
            self.go.recv().expect("gate");
            self.acted += 1;
            Ok(format!("did {}", action.id()))
        }
    }

    fn gated() -> (Sender<()>, Worker) {
        let (tx, go) = mpsc::channel();
        (tx, Worker::spawn(Gated { go, acted: 0 }))
    }

    fn next(w: &mut Worker) -> Result<Answer, Stopped> {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if let Some(a) = w.poll(Instant::now())? {
                return Ok(a);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("no answer in 10 s");
    }

    #[test]
    fn a_stuck_source_leaves_the_caller_free_and_shows_how_long() {
        let (go, mut w) = gated();
        let t0 = Instant::now();
        assert!(w.waiting(t0).is_none());
        w.snapshot(t0);
        assert!(w.poll(t0).unwrap().is_none(), "poll does not wait");
        assert!(w.busy());
        let later = t0 + Duration::from_secs(7);
        assert_eq!(w.waiting(later), Some(Duration::from_secs(7)));
        go.send(()).unwrap();
        assert!(matches!(next(&mut w), Ok(Answer::Snapshot(Ok(_)))));
        assert!(!w.busy());
    }

    #[test]
    fn a_snapshot_asked_for_after_an_action_sees_it() {
        let (go, mut w) = gated();
        let now = Instant::now();
        w.snapshot(now);
        w.act(Action::Start { id: "1.1".into() }, now);
        w.snapshot(now);
        for _ in 0..3 {
            go.send(()).unwrap();
        }
        let project = |a| match a {
            Ok(Answer::Snapshot(Ok(s))) => s.project,
            other => panic!("{other:?}"),
        };
        assert_eq!(project(next(&mut w)), "after 0 actions");
        assert!(matches!(next(&mut w), Ok(Answer::Acted(Ok(m))) if m == "did 1.1"));
        assert_eq!(project(next(&mut w)), "after 1 actions");
        assert!(!w.busy());
    }

    #[test]
    fn a_source_that_dies_is_reported_instead_of_waited_for() {
        let (go, mut w) = gated();
        w.snapshot(Instant::now());
        drop(go); // the source panics on its closed gate
        assert_eq!(next(&mut w).unwrap_err(), Stopped);
    }
}
