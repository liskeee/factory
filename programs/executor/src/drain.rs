// The drain of the executor: from a stop on it takes no new work, and it ends once nothing is in hand.

use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use contracts::{
    EXECUTOR_DRAINING, EXECUTOR_STOPPED, ExecutorSession, ExecutorView, Failure, Response,
    write_message,
};
use rustix::process::Pid;

// how often a session that waits for its place looks whether its engine still waits for it
const LOOK: Duration = Duration::from_millis(100);

pub struct Drain {
    state: PathBuf,
    // The connections of the requests to stop whose clients are still there. A stop and a resume of the owner hold them
    // over their change of the file, and take the table only after it, so that no greeting waits for the disk.
    stops: Mutex<Vec<Arc<UnixStream>>>,
    held: Mutex<Held>,
    changed: Condvar,
}

#[derive(Default)]
struct Held {
    // what the end of the executor waits for, with its session where it runs one, in the order in which it came
    in_hand: BTreeMap<u64, Option<Session>>,
    next: u64,
    // the owner stopped this executor, until he resumes it
    stopped: bool,
    // The end signal came. No resume takes that back, since the service manager waits for the end without a limit.
    signalled: bool,
}

struct Session {
    work: String,
    step: String,
    harness: String,
    // the process of the engine that ordered it
    engine: Pid,
    since: Instant,
}

// Something in hand, which is let go as this drops, also where the thread that has it dies.
pub struct InHand<'a> {
    drain: &'a Drain,
    id: u64,
}

impl Drain {
    pub fn new(state: &Path) -> Drain {
        Drain {
            state: state.into(),
            stops: Mutex::default(),
            held: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn stops(&self) -> MutexGuard<'_, Vec<Arc<UnixStream>>> {
        self.stops
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // Once the executor ends this waits for good, so nothing is taken that the exit would cut.
    pub fn take(&self) -> InHand<'_> {
        let mut held = self.held();
        let id = held.next;
        held.next += 1;
        held.in_hand.insert(id, None);
        InHand { drain: self, id }
    }

    // The code for which no new work is taken. A connection that is in hand before it asks is either refused here or
    // waited for by a drain that begins after it.
    pub fn refuses_work(&self) -> Option<&'static str> {
        let held = self.held();
        if contracts::stopped_by_owner(&self.state) {
            return Some(EXECUTOR_STOPPED);
        }
        (held.stopped || held.signalled).then_some(EXECUTOR_DRAINING)
    }

    // The stop of the owner: gives how many sessions still run. Its connection is told of a resume until `forget`.
    pub fn stop(&self, connection: &Arc<UnixStream>) -> Result<u32, Failure> {
        let mut stops = self.stops();
        contracts::keep_stop_intent(&self.state)?;
        stops.push(Arc::clone(connection));
        let mut held = self.held();
        held.stopped = true;
        self.changed.notify_all();
        Ok(held.in_hand.values().flatten().count() as u32)
    }

    // the client of the stop has gone
    pub fn forget(&self, connection: &Arc<UnixStream>) {
        self.stops().retain(|stop| !Arc::ptr_eq(stop, connection));
    }

    pub fn resume(&self) -> Result<(), Failure> {
        let mut stops = self.stops();
        contracts::end_stop_intent(&self.state)?;
        let mut held = self.held();
        held.stopped = false;
        if !held.signalled {
            for stop in stops.drain(..) {
                let resumed = Failure {
                    code: "executor-resumed".into(),
                    description: "the executor was resumed before its sessions had ended, so it goes on and takes work".into(),
                    retry_safe: true,
                    problems: Vec::new(),
                };
                let resumed = Response::Refused(resumed.into());
                // one that is about to go reads nothing any more
                let _ = write_message(&mut &*stop, &resumed);
            }
        }
        Ok(())
    }

    // the stop of the service manager, which sends it at every shutdown too, so it is no word of the owner
    pub fn signal(&self) {
        self.held().signalled = true;
        self.changed.notify_all();
    }

    // Waits for the end of a drain, after which the program is to end.
    pub fn wait(&self) {
        let runs_on =
            |held: &mut Held| !(held.stopped || held.signalled) || !held.in_hand.is_empty();
        let ended = self.changed.wait_while(self.held(), runs_on);
        std::mem::forget(ended);
    }

    pub fn view(&self) -> ExecutorView {
        let held = self.held();
        let drains = held.stopped || held.signalled;
        let sessions = held.in_hand.values().flatten();
        ExecutorView {
            state: if drains { "draining" } else { "running" }.into(),
            version: Some(crate::VERSION.into()),
            stopped_by_owner: contracts::stopped_by_owner(&self.state),
            sessions: Some(
                sessions
                    .map(|session| ExecutorSession {
                        work: session.work.clone(),
                        step: session.step.clone(),
                        seconds: session.since.elapsed().as_secs(),
                    })
                    .collect(),
            ),
        }
    }
}

impl InHand<'_> {
    pub fn runs(&self, work: &str, step: &str, harness: &str, engine: Pid) {
        let session = Session {
            work: work.into(),
            step: step.into(),
            harness: harness.into(),
            engine,
            since: Instant::now(),
        };
        self.drain.held().in_hand.insert(self.id, Some(session));
    }

    // Waits until no session of another engine is left on its harness, or until this one is given up. An engine counts
    // the places of a harness from its own orders, and the sessions of a lost one take theirs until they have ended.
    pub fn wait_for_place(&self, given_up: impl Fn() -> bool) {
        let taken = |held: &Held| {
            let own = held.in_hand[&self.id].as_ref();
            let mut sessions = held.in_hand.values().flatten();
            own.is_some_and(|own| {
                sessions.any(|other| other.harness == own.harness && other.engine != own.engine)
            })
        };
        let mut held = self.drain.held();
        while taken(&held) && !given_up() {
            // nothing tells of an order that is given up, so it is looked at now and then
            let look = self.drain.changed.wait_timeout(held, LOOK);
            held = look.unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        }
    }
}

impl Drop for InHand<'_> {
    fn drop(&mut self) {
        self.drain.held().in_hand.remove(&self.id);
        self.drain.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Read;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::thread;

    use super::*;

    fn drain(name: &str) -> Drain {
        let state = std::env::temp_dir().join(format!("executor-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&state);
        Drain::new(&state)
    }

    // the connection of a stop whose client is gone
    fn connection() -> Arc<UnixStream> {
        Arc::new(UnixStream::pair().unwrap().0)
    }

    // whether the wait for the end of the executor goes on while the call runs, and ends after it
    fn ends_after(drain: &'static Drain, last: impl FnOnce()) {
        let (says, heard) = mpsc::channel();
        thread::spawn(move || {
            drain.wait();
            says.send(())
        });
        let early = heard.recv_timeout(Duration::from_millis(200));
        assert_eq!(early, Err(RecvTimeoutError::Timeout));
        last();
        assert_eq!(heard.recv_timeout(Duration::from_secs(10)), Ok(()));
    }

    #[test]
    fn what_was_taken_before_the_drain_is_waited_for_and_an_order_whose_thread_dies_is_let_go() {
        let drain: &Drain = Box::leak(Box::new(drain("drains")));
        assert_eq!(drain.refuses_work(), None);
        let (first, second) = (drain.take(), drain.take());
        first.runs("w1", "Build", "solo", Pid::INIT);
        let died = thread::spawn(move || {
            second.runs("w2", "Plan", "solo", Pid::INIT);
            panic!("the thread of this order dies");
        });
        assert!(died.join().is_err());
        let view = drain.view();
        let works: Vec<_> = view
            .sessions
            .iter()
            .flatten()
            .map(|of| of.work.as_str())
            .collect();
        assert_eq!((view.state.as_str(), works), ("running", vec!["w1"]));

        // a connection that was welcomed and has no order yet counts for the end, and as no session
        let welcomed = drain.take();
        assert_eq!(drain.stop(&connection()), Ok(1));
        assert_eq!(drain.refuses_work(), Some(EXECUTOR_STOPPED));
        drop(first);
        ends_after(drain, || drop(welcomed));
        fs::remove_dir_all(&drain.state).unwrap();
    }

    #[test]
    fn a_session_waits_until_no_other_engine_has_one_left_on_its_harness() {
        let drain: &Drain = Box::leak(Box::new(drain("places")));
        let [lost, living] = [2, 3].map(|engine| Pid::from_raw(engine).unwrap());
        let session = |harness, engine| {
            let order = drain.take();
            order.runs("w1", "Build", harness, engine);
            order
        };
        // what tells that the session goes on, with the session, which stays in hand
        let goes_on = |order: InHand<'static>| {
            let (says, heard) = mpsc::channel();
            thread::spawn(move || {
                order.wait_for_place(|| false);
                says.send(order)
            });
            heard
        };
        let soon = Duration::from_secs(10);
        let first = session("solo", lost);

        let on_another = goes_on(session("kilo", living)).recv_timeout(soon);
        let on_another = on_another.expect("held back by another harness");
        // the last order of the lost engine may come to the table only after the first one of the next engine
        let order = session("solo", living);
        let second = session("solo", lost);
        let held = goes_on(order);
        drop(first);
        let early = held.recv_timeout(Duration::from_millis(300));
        assert!(early.is_err(), "begun beside a session of the lost engine");
        let _on_kilo = session("kilo", lost);
        drop(second);
        let begun = held.recv_timeout(soon).expect("held back by nothing");
        let beside = goes_on(session("solo", living)).recv_timeout(soon);
        assert!(beside.is_ok(), "held back by its own engine");
        drop((on_another, begun));
    }

    #[test]
    fn a_slow_disk_under_a_stop_of_the_owner_holds_no_order() {
        let drain: &Drain = Box::leak(Box::new(drain("slow")));
        fs::create_dir(&drain.state).unwrap();
        // the file of the intent is a pipe, which opens for the stop once this test opens it too
        let intent = drain.state.join("stopped");
        let made = std::process::Command::new("mkfifo").arg(&intent).status();
        assert!(made.unwrap().success());
        let stops = thread::spawn(move || drain.stop(&connection()));
        thread::sleep(Duration::from_millis(200));
        let (says, heard) = mpsc::channel();
        thread::spawn(move || {
            let _order = drain.take();
            says.send(drain.refuses_work())
        });
        let greeted = heard.recv_timeout(Duration::from_secs(10));
        fs::File::open(&intent).unwrap();
        assert_eq!(greeted, Ok(Some(EXECUTOR_STOPPED)));
        assert_eq!(stops.join().unwrap(), Ok(0));
        fs::remove_dir_all(&drain.state).unwrap();
    }

    #[test]
    fn a_word_of_the_owner_that_cannot_be_kept_changes_nothing() {
        let drain = drain("unwritable");
        // a directory stands where the file would be
        let intent = drain.state.join("stopped");
        fs::create_dir_all(&intent).unwrap();
        let refused = drain.stop(&connection()).unwrap_err();
        assert_eq!(refused.code, "state-unwritable");
        assert_eq!(drain.view().state, "running");

        fs::remove_dir(&intent).unwrap();
        drain.stop(&connection()).unwrap();
        fs::remove_file(&intent).unwrap();
        fs::create_dir(&intent).unwrap();
        assert_eq!(drain.resume().unwrap_err().code, "state-unwritable");
        assert_eq!(drain.view().state, "draining");
        fs::remove_dir_all(&drain.state).unwrap();
    }

    #[test]
    fn a_resume_takes_back_the_stop_of_the_owner_and_not_the_end_signal() {
        let drain: &Drain = Box::leak(Box::new(drain("resumes")));
        let order = drain.take();
        let stopped = || {
            let (client, connection) = UnixStream::pair().unwrap();
            assert_eq!(drain.stop(&Arc::new(connection)), Ok(0));
            client.set_nonblocking(true).unwrap();
            client
        };
        let told = |mut client: UnixStream| {
            let mut told = [0; 1000];
            let read = client.read(&mut told).ok()?;
            Some(String::from_utf8_lossy(&told[..read]).into_owned())
        };
        let client = stopped();
        drain.resume().unwrap();
        assert_eq!(drain.refuses_work(), None);
        assert_eq!(drain.view().state, "running");
        assert!(told(client).unwrap().contains("executor-resumed"));

        let client = stopped();
        drain.signal();
        drain.resume().unwrap();
        assert_eq!(drain.refuses_work(), Some(EXECUTOR_DRAINING));
        assert!(!drain.view().stopped_by_owner);
        assert_eq!(told(client), None, "the stop goes on");
        ends_after(drain, || drop(order));
        fs::remove_dir_all(&drain.state).unwrap();
    }
}
