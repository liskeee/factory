use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use contracts::{
    Bytes, EngineView, Failure, FieldProblem, Reply, Request, Response, SentFile, SentRequest,
    SkillView, StandingAnswerView, StatusView,
};
use domain::{
    ClassEntry, Cleanup, CommandFailure, CommandProblem, ProjectData, ProjectRepository, Receipt,
    State, Status, StepKind, Work,
};
use workflow::{
    Bringing, Budget, ChosenRepository, Factory, FileEntry, Filing, Keep, Learned, Problem,
    ProjectChange, Refusal, RunningTotal, StepEnd, StepOutcome, StepRepository, StepRequest,
    Stopper,
};
use workspace::Sha256;

use crate::store::GitStore;
use crate::views;

// how long the engine waits where it could not read its state, or the system refused a thread for a task
const LOOK_AGAIN: Duration = Duration::from_secs(1);
// how long a work whose step failed with no session started, or whose cleanup the store refused to record, waits at
// most for the next try, as one does whose files the executor has not removed: doubled at each failure in a row
pub const FIRST_WAIT: Duration = Duration::from_secs(1);
pub const LONGEST_WAIT: Duration = Duration::from_secs(30);
// How long the engine leaves its core free after a record that a parent was owed for its child works. A lock is not
// handed on in turn: with no wait the engine would take it again ahead of a client that waits for it.
const LET_IN: Duration = Duration::from_millis(1);
// how long the engine waits at most before it reads the clock again while a harness is limited: the limit passes at a time
// of that clock, which runs on while the machine sleeps
const READ_CLOCK: Duration = Duration::from_secs(60);
// how a line ends in which Git, or the system by itself, tells of a full disk
const FULL_DISK: [&str; 5] = [
    "No space left on device",
    "No space left on device (os error 28)",
    "Out of diskspace",
    "Disk quota exceeded",
    "Disk quota exceeded (os error 122)",
];

// What a thread of the engine carries out: a step of a work, the collection of the commits of its child work for a parent,
// the built-in cleanup of a work that ended, or the part of it that the executor did not do then.
pub enum Task {
    Step(Box<StepRequest>),
    Collect(Bringing),
    CleanUp {
        work: String,
        filed_at: u64,
        repositories: Vec<StepRepository>,
        cancelled: bool,
        before_restore: bool,
    },
    RemoveFiles {
        work: String,
        filed_at: u64,
    },
}

// What a task that ended left and the store refused to record. The record alone is tried again.
enum Unrecorded {
    // the end of a session of a step: its work gets no other start before the record
    Session(Box<(StepRequest, Result<StepEnd, String>)>),
    // what the cleanup of a work left; it runs once more only where the engine starts again before the record
    CleanUp(Cleanup),
}

// The place on a harness that a step has until its thread returns.
struct Place {
    harness: String,
    step: String,
    // whether the start of its session is recorded; until then the step is being prepared
    started: bool,
    // told how its session ended, where the owner interrupted it
    interrupted: Option<Arc<OnceLock<bool>>>,
}

// A step that the owner interrupted.
pub struct Interrupted {
    pub work: String,
    // none where the step was still being prepared
    pub step: Option<String>,
    // known once the thread of the step has returned: whether the executor confirmed the end of the session
    pub ended: Arc<OnceLock<bool>>,
}

pub struct Core {
    // the name of the instance in the branch of every work
    instance: String,
    factory: Factory<GitStore>,
    // works whose step failed with no session started, those of `unrecorded` and parents whose collection failed or for
    // whose child works the store refused a record: why, which the status of a work that is ready and of a parent with a
    // collection shows until the next try is due, and the longest wait before that one
    waiting: BTreeMap<String, (String, Duration)>,
    // when a work comes back to its step, for its next try or the next poll of an operation, or to its record in
    // `unrecorded`; kept in memory
    later: BTreeMap<String, Instant>,
    // when to look for a task again after a look that failed or one that recorded what a parent was owed, or whether the
    // limit of a harness has passed
    look_again: Option<Instant>,
    unrecorded: BTreeMap<String, Unrecorded>,
    // Works whose step, collection or cleanup a thread carries out: a work has one task at a time. A session step has a
    // place on the harness kept with it until its thread returns, also where the owner ended the work meanwhile. An
    // engine that starts again counts the places from zero: the executor begins none of its sessions on a harness on
    // which one of the engine before it still ends.
    // shortcut: a step that is being prepared when the owner lowers the session limit keeps its place and starts its
    // session over the new limit; refuse that start, as on a harness in its limit, once an owner meets it
    in_flight: BTreeMap<String, Option<Place>>,
    // those of them whose start is refused, as their harness was held, in its limit or configured anew, factory work is
    // suspended, the engine stops or the owner interrupted the preparation
    limited: BTreeSet<String>,
    // the works whose operation had a turn in this visit, which goes on to its end while factory work is suspended; an
    // engine that starts again does not know of it, and waits there as between two steps
    begun: BTreeSet<String>,
    // whether the engine was asked to stop: it hands out no task and records no start any more, and the machine starts no
    // program
    stopping: Arc<AtomicBool>,
    // the clients whose request the server took and whose answer it has not sent yet
    pub answering: u32,
    // the backups that are being made, which the end of an engine that stops waits for
    pub backups: u32,
    stop_session: Stopper,
    running_total: RunningTotal,
    budget: Arc<Budget>,
    // The identities that a lookup did not find. Its client was told that the command may be given again, so one that
    // arrives with such an identity later is refused. An engine that ends takes with it every connection on which one
    // may still come.
    called_unknown: BTreeSet<String>,
    // what is newer than the restored backup, by the one who was asked for it, as the looks tell
    pub findings: BTreeMap<Option<String>, Vec<String>>,
}

impl Core {
    pub fn new(
        instance: String,
        factory: Factory<GitStore>,
        stop_session: Stopper,
        running_total: RunningTotal,
        budget: Arc<Budget>,
        stopping: Arc<AtomicBool>,
    ) -> io::Result<Core> {
        // a work whose session has no recorded end gets no step, so an engine that cannot record it does not start
        factory.close_lost_sessions().map_err(|refusal| {
            io::Error::other(format!(
                "cannot end the sessions lost with the engine: {}",
                failure(refusal).description
            ))
        })?;
        Ok(Core {
            instance,
            factory,
            waiting: BTreeMap::new(),
            later: BTreeMap::new(),
            look_again: None,
            unrecorded: BTreeMap::new(),
            in_flight: BTreeMap::new(),
            limited: BTreeSet::new(),
            begun: BTreeSet::new(),
            stopping,
            answering: 0,
            backups: 0,
            stop_session,
            running_total,
            budget,
            called_unknown: BTreeSet::new(),
            findings: BTreeMap::new(),
        })
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
    }

    pub fn stops(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    pub fn record_start(
        &mut self,
        request: &StepRequest,
        learned: &Learned,
    ) -> Result<StepRequest, String> {
        // the next engine starts the step, and this refusal is no failed try, as that of a held harness is none
        if self.stops() {
            self.limited.insert(request.work.clone());
        }
        if self.limited.contains(&request.work) {
            return Err("the engine stops or the owner interrupted the preparation".into());
        }
        let request = self
            .factory
            .record_start(request, learned, now())
            .map_err(|refusal| {
                let failure = failure(refusal);
                let waits = ["harness-limited", "harness-replaced", "factory-suspended"];
                if waits.contains(&failure.code.as_str()) {
                    self.limited.insert(request.work.clone());
                }
                failure.description
            })?;
        self.waiting.remove(&request.work);
        if let Some(Some(place)) = self.in_flight.get_mut(&request.work) {
            place.started = true;
        }
        Ok(request)
    }

    // Begins to interrupt every session that runs and every preparation, and gives them. The rule of a crash holds for a
    // session. A preparation records no start, so its step comes back with no fresh start used.
    pub fn interrupt(&mut self) -> Vec<Interrupted> {
        let mut interrupted = Vec::new();
        for (work, place) in &mut self.in_flight {
            let Some(place) = place else {
                continue;
            };
            if !place.started {
                self.limited.insert(work.clone());
            }
            interrupted.push(Interrupted {
                work: work.clone(),
                step: place.started.then(|| place.step.clone()),
                ended: Arc::clone(place.interrupted.get_or_insert_default()),
            });
        }
        interrupted
    }

    // Asks the machine to stop each of them that has not ended, and gives whether there was one.
    pub fn stop_interrupted(&self, interrupted: &[Interrupted]) -> bool {
        let runs = |one: &&Interrupted| one.ended.get().is_none();
        let running = interrupted.iter().filter(runs);
        running.map(|one| (self.stop_session)(&one.work)).count() > 0
    }

    pub fn handle(&mut self, request: Request) -> Response {
        response(self.reply(request))
    }

    // Carries out a command that changes the store and keeps its receipt, or answers one that came before from its
    // receipt. `lines` is the checksum of its lines, and `sent_at` the time at which its client made it.
    pub fn carry_out(
        &mut self,
        identity: &str,
        sent_at: &str,
        lines: &Sha256,
        request: Request,
    ) -> Response {
        commanded(self.receive(identity, sent_at, lines, request))
    }

    fn receive(
        &mut self,
        identity: &str,
        sent_at: &str,
        lines: &Sha256,
        request: Request,
    ) -> Result<Reply, Refusal> {
        let state = self.factory.state()?;
        if let Some((at, receipt)) = state.receipts.get(identity) {
            // the work may have moved on since, so what counts is the state that the receipt names
            if digest(lines, &receipt.precondition) == receipt.digest {
                return Ok(views::receipt_view(*at, receipt));
            }
            let target = receipt.target.iter().map(|target| format!(" {target}"));
            return Err(refused_identity(
                "identity-reused",
                format!(
                    "`{identity}` is the identity of another command: {}{}, {} at {}; a changed command needs an identity of its own",
                    receipt.command,
                    target.collect::<String>(),
                    views::receipt_state(receipt),
                    contracts::utc(*at)
                ),
            ));
        }
        if let Some(restored) = views::restored_after(&state, Some(sent_at)) {
            return Err(Refusal::Problems(vec![Problem {
                code: "before-restore",
                field: Some("sent_at"),
                description: format!(
                    "the command `{identity}` was made at {sent_at}, before the store was restored from a backup at {restored}, and may have been carried out then; give it again as a new command if it is still to be done"
                ),
            }]));
        }
        if self.called_unknown.contains(identity) {
            return Err(refused_identity(
                "unknown-command",
                format!(
                    "the command `{identity}` arrived after a lookup did not find it, and is not carried out; give it again as a new command"
                ),
            ));
        }
        let known = request.text("work").and_then(|work| state.work(&work));
        let precondition = known.map(Work::precondition).unwrap_or_default();
        let receipt = Receipt {
            identity: identity.into(),
            authority: "owner".into(),
            command: request.text("command").unwrap_or_default(),
            target: request.target(),
            digest: digest(lines, &precondition),
            precondition,
            executing: false,
            failure: None,
        };
        // shortcut: a command that panics leaves its receipt there, and the next record takes it as one of a command that
        // was carried out; none is known to panic, so take it out on the unwind too once one can
        self.factory.receipt.replace(Some(receipt));
        let answered = self.reply(request);
        // it is here still where the command made no record
        let receipt = self.factory.receipt.take();
        let failure = match &answered {
            Ok(_) => None,
            // the command was not carried out, and the store takes no receipt of it either
            Err(Refusal::Store(_)) => return answered,
            Err(Refusal::Problems(problems)) => Some(kept(problems.clone())),
        };
        if let Some(receipt) = receipt {
            let receipt = Receipt { failure, ..receipt };
            self.factory.record_receipt(receipt)?;
        }
        answered
    }

    pub fn state(&self) -> Result<State, Refusal> {
        self.factory.state()
    }

    // Records what became of a backup that was made up to the time `at`, or why there is none, and answers its command.
    // shortcut: where the store refuses this record, the receipt says `executing` until the engine starts again; keep the
    // outcome for a later record, as that of a session is, once an owner meets it
    pub fn end_backup(
        &mut self,
        identity: &str,
        path: String,
        at: String,
        made: Result<u64, Problem>,
    ) -> Response {
        self.backups -= 1;
        let became = made.as_ref().map(|_| at);
        let became = became.map_err(|problem| kept(vec![problem.clone()]));
        let recorded = self.factory.record_backup(identity, became);
        commanded(match (made, recorded) {
            (Ok(bytes), Ok(())) => Ok(Reply::Backup { path, bytes }),
            (Err(problem), _) => Err(problem.into()),
            // the file is whole and stays
            (Ok(_), Err(Refusal::Store(error))) => Err(Refusal::Store(format!(
                "the backup at `{path}` is complete, but the store did not record it: {error}"
            ))),
            (Ok(_), Err(refusal)) => Err(refusal),
        })
    }

    // The next task that can start now, with its work marked as in flight until `finish`, `cleaned` or `hand_back`.
    pub fn next_task(&mut self) -> Option<Task> {
        let (clock, now) = (now(), Instant::now());
        // the works whose orders failed are tried again together once the wait of one is over, so that a free place
        // goes to the one that became ready first and not to the one with the shortest wait
        let over = |(work, at): (&String, &Instant)| *at <= now && self.waiting.contains_key(work);
        if self.later.iter().any(over) {
            self.later
                .retain(|work, _| !self.waiting.contains_key(work));
        }
        // on every look, one that returns a cleanup too: a time that has passed would keep the engine from waiting
        self.later.retain(|_, at| *at > now);
        let due: Vec<_> = self
            .unrecorded
            .extract_if(.., |work, _| !self.later.contains_key(work))
            .collect();
        for (work, unrecorded) in due {
            match unrecorded {
                Unrecorded::Session(ended) => {
                    let (request, end) = *ended;
                    self.finish(&request, end);
                }
                Unrecorded::CleanUp(cleanup) => self.cleaned(&work, cleanup),
            }
        }
        // the signal counts from its coming, also while the engine starts or hands out what is ready
        if contracts::end_asked() {
            self.stop();
        }
        if self.stops() {
            self.look_again = None;
            return None;
        }
        // read after these records, or it would owe their cleanups still
        let state = self.factory.state();
        if let Ok(state) = &state
            && let Some(work) = state.owed_cleanups().find(|work| {
                !self.unrecorded.contains_key(&work.id) && !self.in_flight.contains_key(&work.id)
            })
        {
            self.in_flight.insert(work.id.clone(), None);
            return Some(Task::CleanUp {
                work: work.id.clone(),
                filed_at: work.filed_at,
                cancelled: work.status == Status::Ended { by_owner: true },
                before_restore: state.ended_before_restore(work),
                repositories: work
                    .repositories
                    .iter()
                    // only Open pull request pushes: a work that never stood at it has nothing on the hosting
                    .filter(|_| {
                        work.visits
                            .contains_key(domain::Operation::OpenPullRequest.id())
                    })
                    .map(|repository| StepRepository::of(work, repository))
                    .collect(),
            });
        }
        // after every whole cleanup, since most of these find no executor again
        if let Ok(state) = &state
            && let Some(work) = state.owed_files().find(|work| {
                !self.later.contains_key(&work.id) && !self.in_flight.contains_key(&work.id)
            })
        {
            self.in_flight.insert(work.id.clone(), None);
            return Some(Task::RemoveFiles {
                work: work.id.clone(),
                filed_at: work.filed_at,
            });
        }
        let state = match state {
            Ok(state) => state,
            Err(refusal) => {
                contracts::log(&format!(
                    "factory-engine: cannot prepare a step: {}",
                    failure(refusal).description
                ));
                self.look_again = Some(now + LOOK_AGAIN);
                return None;
            }
        };
        self.look_again = state
            .limits
            .values()
            .map(|limit| limit.over_at)
            .filter(|at| *at > clock)
            .min()
            .map(|at| now + READ_CLOCK.min(Duration::from_secs(at - clock)));
        loop {
            let next = self
                .factory
                .next_request(&state, &self.skip(&state), &self.taken(), clock);
            match next {
                Ok(Some(request)) => {
                    let session = matches!(request.kind, StepKind::Session { .. });
                    let place = session.then(|| Place {
                        harness: request.harness.clone(),
                        step: request.step.clone(),
                        started: false,
                        interrupted: None,
                    });
                    self.in_flight.insert(request.work.clone(), place);
                    return Some(Task::Step(Box::new(request)));
                }
                Ok(None) => break,
                // a step that cannot be prepared holds its own work alone
                Err((work, refusal)) => self.try_later(&work, failure(refusal).description),
            }
        }
        self.serve_parent(&state)
    }

    // Hands out the collection of the commits that a waiting parent takes next. Where it takes none, it files the next
    // child work of its list, or lets it go on once its child works have all ended: one record in a look that hands out no
    // task. The next look comes at once, but with the core free before it, so that a command, the end of a session and a
    // stop come between two child works of a long list.
    fn serve_parent(&mut self, state: &State) -> Option<Task> {
        let due = |work: &&Work| {
            !self.later.contains_key(&work.id) && !self.in_flight.contains_key(&work.id)
        };
        let parent = state.owed_parents().find(due)?;
        if let Some(collection) = workflow::collection(state, parent) {
            self.in_flight.insert(parent.id.clone(), None);
            return Some(Task::Collect(collection));
        }
        match self.factory.serve_parent(state, parent) {
            Ok(()) => {
                self.waiting.remove(&parent.id);
            }
            Err(refusal) => {
                let reason = failure(refusal).description;
                contracts::log(&format!(
                    "factory-engine: cannot record what {} is owed for its child works: {reason}",
                    parent.id
                ));
                self.try_later(&parent.id, reason);
            }
        }
        self.look_again = Some(Instant::now() + LET_IN);
        None
    }

    // Ends the task `Collect`. Until its record stands the commits are asked for again, which finds them there.
    pub fn collected(&mut self, collection: &Bringing, contained: Result<bool, String>) {
        let parent = &collection.work;
        self.in_flight.remove(parent);
        let recorded = contained.and_then(|contained| {
            let recorded = self.factory.record_collection(collection, contained);
            recorded.map_err(|refusal| {
                let reason = failure(refusal).description;
                contracts::log(&format!(
                    "factory-engine: cannot record that {parent} collected {}: {reason}",
                    collection.from
                ));
                reason
            })
        });
        match recorded {
            // nobody waits for the commits of a parent that the owner ended meanwhile
            Err(reason) if self.work_is(parent, |work| work.status.is_ended()) != Some(true) => {
                self.try_later(parent, reason)
            }
            _ => {
                self.waiting.remove(parent);
            }
        }
    }

    // takes back the task of a work that got no thread
    pub fn hand_back(&mut self, work: &str) {
        self.in_flight.remove(work);
        self.look_again = Some(Instant::now() + LOOK_AGAIN);
    }

    // when to look for a task again with no command of the owner and no end of a task
    pub fn next_wake(&self) -> Option<Instant> {
        self.later.values().copied().chain(self.look_again).min()
    }

    // Whether an engine that stops has nothing left to wait for, a backup that it took included. An operation that waits
    // for its next turn and a cleanup that did not start are for the next engine.
    pub fn has_ended(&self) -> bool {
        let idle = self.in_flight.is_empty() && self.unrecorded.is_empty() && self.backups == 0;
        self.stops() && idle
    }

    // The sessions that a stop of this engine waits for and that a suspension lets end: those whose start has no end in
    // the store yet, or each that it holds where the store cannot be read.
    fn sessions(&self) -> u32 {
        let state = self.factory.state().ok();
        let open = |work: &&String| {
            let recorded = state.as_ref().map(|state| state.work(work));
            recorded.is_none_or(|work| work.is_some_and(|work| work.session.is_some()))
        };
        let running = self.in_flight.iter().filter(|(_, place)| place.is_some());
        let ended = self
            .unrecorded
            .iter()
            .filter(|(_, left)| matches!(left, Unrecorded::Session(_)));
        let held = running
            .map(|(work, _)| work)
            .chain(ended.map(|(work, _)| work));
        u32::try_from(held.filter(open).count()).unwrap_or(u32::MAX)
    }

    pub fn finish(&mut self, request: &StepRequest, mut end: Result<StepEnd, String>) {
        let place = self.in_flight.remove(&request.work).flatten();
        if let Some(ended) = place.and_then(|place| place.interrupted) {
            // every report of the executor on a session carries its usage, and an end that nobody confirmed has none
            let confirmed = matches!(
                &end,
                Ok(StepEnd::Handed(StepOutcome { usage: Some(_), .. })
                    | StepEnd::Unfinished { usage: Some(_), .. })
            );
            let _ = ended.set(confirmed);
            // an end with a cause of its own keeps it
            if let Ok(StepEnd::Unfinished { reason, .. }) = &mut end
                && reason == contracts::GIVEN_UP
            {
                *reason = "the owner interrupted the session".into();
            }
        }
        // a start refused for the hold, the limit, a new configuration, a suspension or a stop is no order that failed,
        // also where that is over since: the executor took the order, so the wait for it starts over
        if self.limited.remove(&request.work) {
            self.waiting.remove(&request.work);
            return;
        }
        // the session of a work the owner ended was stopped: what it used is recorded, and the rest of its end dropped
        if self.work_is(&request.work, |work| work.status.is_ended()) == Some(true) {
            let usage = match &end {
                Ok(
                    StepEnd::Handed(StepOutcome { usage, .. }) | StepEnd::Unfinished { usage, .. },
                ) => usage.clone(),
                _ => None,
            };
            let record = || self.factory.record_stopped_session(request, usage.clone());
            // once more, as every end of a session
            match record().or_else(|_| record()) {
                Ok(()) => {
                    self.waiting.remove(&request.work);
                }
                Err(refusal) => self.record_later(request, end, failure(refusal).description),
            }
            return;
        }
        // A turn that ends as not yet while the budget is spent may have asked the hosting for nothing, so the
        // operation has not begun: a suspension then holds the work, as after a restart.
        let turned_away =
            matches!(end, Ok(StepEnd::NotYet { .. })) && self.budget.spent(now()).is_some();
        if matches!(request.kind, StepKind::Operation(_)) && end.is_ok() && !turned_away {
            self.begun.insert(request.work.clone());
        }
        let is_open = |core: &Core| core.work_is(&request.work, |work| work.session.is_some());
        let open = |core: &Core| is_open(core) == Some(true);
        let unfinished = |reason, usage| StepEnd::Unfinished {
            reason,
            known: true,
            usage,
            stop: None,
            cause: None,
        };
        let end = match end {
            // no session stands behind a start whose step failed: it did not finish, and the step starts fresh
            Err(reason) if open(self) => Ok(unfinished(reason, None)),
            end => end,
        };
        let mut recorded = self.record_end(request, end.clone());
        // once more as it is: a store may refuse for a moment, and the end may hold a result or stop the work
        if recorded.is_err() && open(self) {
            recorded = self.record_end(request, end.clone());
        }
        // a handover that is refused again is one the engine cannot take, but not on a full disk: that may have room for
        // this smaller record alone, and the result would be lost
        if let (Err(refusal), Ok(StepEnd::Handed(StepOutcome { usage, .. }))) = (&recorded, &end)
            && !tells_of_a_full_disk(refusal)
            && open(self)
        {
            let reason = failure(refusal.clone()).description;
            recorded = self.record_end(request, Ok(unfinished(reason, usage.clone())));
        }
        match recorded.map_err(|refusal| failure(refusal).description) {
            Ok(()) => {
                self.waiting.remove(&request.work);
                if !matches!(end, Ok(StepEnd::NotYet { .. })) {
                    self.begun.remove(&request.work);
                }
            }
            // a state that cannot be read may hide an open session, and the next try tells
            Err(reason)
                if matches!(request.kind, StepKind::Session { .. })
                    && is_open(self) != Some(false) =>
            {
                self.record_later(request, end, reason)
            }
            Err(reason) => self.try_later(&request.work, reason),
        }
    }

    // keeps the end of a session of which the store refused every record, for the next try
    // shortcut: a session lasts until its end is recorded, so its time holds this wait too; record the time of the end
    // with it once an owner meets a session time that is too long
    fn record_later(
        &mut self,
        request: &StepRequest,
        end: Result<StepEnd, String>,
        reason: String,
    ) {
        let work = &request.work;
        contracts::log(&format!(
            "factory-engine: cannot record the end of the session of {work}: {reason}"
        ));
        let session = Unrecorded::Session(Box::new((request.clone(), end)));
        self.unrecorded.insert(work.clone(), session);
        self.try_later(work, reason);
    }

    fn record_end(
        &mut self,
        request: &StepRequest,
        end: Result<StepEnd, String>,
    ) -> Result<(), Refusal> {
        match end? {
            StepEnd::Handed(outcome) => self.factory.hand_over(request, outcome),
            StepEnd::Unfinished {
                reason,
                known,
                usage,
                stop,
                cause,
            } => self
                .factory
                .record_unfinished(request, &reason, known, usage, stop, cause),
            StepEnd::Stopped {
                reason,
                pull_requests,
                pushed,
            } => self
                .factory
                .stop_step(request, reason, pull_requests, pushed),
            // shortcut: this clock stands still while the machine sleeps, so a work that waits for the request budget
            // comes back late by that sleep; read the time again as for the limit of a harness once an owner meets it
            StepEnd::NotYet { after } => {
                self.later
                    .insert(request.work.clone(), Instant::now() + after);
                Ok(())
            }
        }
    }

    // The status of the work shows the reason until the next try is due, and each try that fails doubles the wait.
    fn try_later(&mut self, work: &str, reason: String) {
        let wait = self
            .waiting
            .get(work)
            .map_or(FIRST_WAIT, |(_, last)| LONGEST_WAIT.min(*last * 2));
        self.waiting.insert(work.to_string(), (reason, wait));
        self.later.insert(work.to_string(), Instant::now() + wait);
    }

    // the works that start nothing now, as their task is in flight, they come back later or factory work is suspended
    fn skip(&self, state: &State) -> Vec<String> {
        let suspended = state
            .works
            .iter()
            .filter(|work| self.suspended(state, work));
        let skip = self.later.keys().chain(self.in_flight.keys());
        skip.chain(suspended.map(|work| &work.id))
            .cloned()
            .collect()
    }

    // Whether the suspension of factory work holds back the step that the work is ready at: not one whose session has a
    // recorded start, nor an operation that runs or had a turn.
    fn suspended(&self, state: &State, work: &Work) -> bool {
        let operates =
            self.begun.contains(&work.id) || matches!(self.in_flight.get(&work.id), Some(None));
        let ready = matches!(work.status, Status::Ready { .. }) && work.session.is_none();
        state.suspended && ready && !operates
    }

    // the harness of each place that is taken
    fn taken(&self) -> Vec<String> {
        let places = self.in_flight.values().flatten();
        places.map(|place| place.harness.clone()).collect()
    }

    fn status(&self, state: &State, work: &Work) -> StatusView {
        // the reason is over once the next try is due, and a parent waits for the executor at a collection alone
        let holds = self.later.contains_key(&work.id)
            && (!matches!(work.status, Status::WaitingChildren { .. })
                || workflow::collection(state, work).is_some());
        let waiting = self.waiting.get(&work.id).filter(|_| holds);
        views::status_view(
            work,
            self.suspended(state, work),
            waiting.map(|(reason, _)| reason.as_str()),
            self.budget.spent(now()),
            workflow::waits_for(state, work, &self.skip(state), &self.taken(), now()),
        )
    }

    pub fn cleaned(&mut self, work: &str, cleanup: Cleanup) {
        self.in_flight.remove(work);
        match self.factory.record_cleanup(work, cleanup.clone()) {
            Ok(()) => {
                self.waiting.remove(work);
            }
            Err(refusal) => {
                let reason = failure(refusal).description;
                contracts::log(&format!(
                    "factory-engine: cannot record the cleanup of {work}: {reason}"
                ));
                let cleanup = Unrecorded::CleanUp(cleanup);
                self.unrecorded.insert(work.to_string(), cleanup);
                self.try_later(work, reason);
            }
        }
    }

    // Ends the task `RemoveFiles`. Until its record stands the files are asked for again, which finds none.
    pub fn files_removed(&mut self, work: &str, removed: Result<(), String>) {
        self.in_flight.remove(work);
        let recorded = removed.and_then(|()| {
            let recorded = self.factory.record_files_removed(work);
            recorded.map_err(|refusal| {
                let reason = failure(refusal).description;
                contracts::log(&format!(
                    "factory-engine: cannot record that the files of {work} are gone: {reason}"
                ));
                reason
            })
        });
        match recorded {
            Ok(()) => {
                self.waiting.remove(work);
            }
            Err(reason) => self.try_later(work, reason),
        }
    }

    // nothing where the state cannot be read
    fn work_is(&self, work: &str, holds: impl Fn(&Work) -> bool) -> Option<bool> {
        let state = self.factory.state().ok()?;
        Some(state.work(work).is_some_and(holds))
    }

    // the step and the visit whose files rest on the executor, if any, and the work
    pub fn unfinished_step(&self, work: &str) -> Result<Option<(String, u32, Work)>, Refusal> {
        let state = self.factory.state()?;
        let known = state.work(work).ok_or_else(|| unknown_work(work))?;
        Ok(known
            .unfinished_step()
            .map(|(step, visit)| (step.to_string(), visit, known.clone())))
    }

    fn reply(&mut self, request: Request) -> Result<Reply, Refusal> {
        let factory = &self.factory;
        Ok(match request {
            Request::AddProject {
                project,
                repositories,
                forbidden,
            } => {
                factory.add_project(ProjectData {
                    project,
                    repositories: repositories.into_iter().map(repository).collect(),
                    forbidden,
                    ..ProjectData::default()
                })?;
                Reply::Done
            }
            Request::SetRepository {
                project,
                repository: setting,
            } => change(
                factory,
                &project,
                ProjectChange::Repository(repository(setting)),
            )?,
            Request::SetRepositoryOrder {
                project,
                repositories,
            } => change(factory, &project, ProjectChange::Order(repositories))?,
            Request::SetForbidden { project, forbidden } => {
                change(factory, &project, ProjectChange::Forbidden(forbidden))?
            }
            Request::SetToolchains {
                project,
                toolchains,
            } => change(factory, &project, ProjectChange::Toolchains(toolchains))?,
            Request::SetHostTools {
                project,
                host_tools,
            } => change(factory, &project, ProjectChange::HostTools(host_tools))?,
            Request::SetHarness {
                project,
                harness,
                checking_harness,
            } => change(
                factory,
                &project,
                ProjectChange::Harness {
                    harness,
                    checking: checking_harness,
                },
            )?,
            Request::SetDefaultFlow { project, flow } => {
                change(factory, &project, ProjectChange::DefaultFlow(flow))?
            }
            Request::ShowProject { project } => {
                let state = factory.state()?;
                views::project_view(workflow::known_project(&state, &project)?)
            }
            Request::AddFlow { project, text } => Reply::FlowAdded {
                flow: factory.add_flow(project.as_deref(), &text)?,
            },
            Request::ShowFlow { flow, project } => {
                let state = factory.state()?;
                let defined = match &project {
                    Some(project) => {
                        workflow::known_project(&state, project)?;
                        state.flow(project, &flow)
                    }
                    None => state.owner_flows.get(&flow),
                };
                let Some(defined) = defined else {
                    return Err(Refusal::Problems(vec![Problem {
                        code: "unknown-flow",
                        field: Some("flow"),
                        description: match &project {
                            Some(project) => format!("no flow `{flow}` for project `{project}`"),
                            None => format!("no flow `{flow}` in the owner's library"),
                        },
                    }]));
                };
                Reply::Flow {
                    flow,
                    project,
                    text: defined.text.clone(),
                }
            }
            Request::SetOwnerDefaultFlow { flow } => {
                factory.set_default_flow(&flow)?;
                Reply::Done
            }
            Request::AddSkill {
                project,
                skill,
                files,
            } => {
                factory.add_skill(project.as_deref(), &skill, entries(files))?;
                Reply::SkillAdded { skill }
            }
            Request::ListSkills { project } => {
                let state = factory.state()?;
                if let Some(project) = &project {
                    workflow::known_project(&state, project)?;
                }
                Reply::Skills {
                    skills: state
                        .skills
                        .into_iter()
                        .filter(|(level, _)| {
                            project.is_none() || level.is_none() || *level == project
                        })
                        .map(|(project, skill)| SkillView { skill, project })
                        .collect(),
                }
            }
            Request::SetInstructions {
                project,
                repository,
                text,
            } => {
                factory.set_instructions(&project, &repository, text.into_bytes())?;
                Reply::Done
            }
            Request::AddStandingAnswer { project, text } => Reply::StandingAnswerAdded {
                id: factory.add_standing_answer(project.as_deref(), &text)?,
            },
            Request::ListStandingAnswers { project } => {
                let state = factory.state()?;
                if let Some(project) = &project {
                    workflow::known_project(&state, project)?;
                }
                Reply::StandingAnswers {
                    answers: state
                        .standing_answers
                        .into_iter()
                        .filter(|answer| {
                            project.is_none()
                                || answer.project.is_none()
                                || answer.project == project
                        })
                        .map(|answer| StandingAnswerView {
                            id: answer.id,
                            project: answer.project,
                            text: answer.text,
                        })
                        .collect(),
                }
            }
            Request::RemoveStandingAnswer { id } => {
                factory.remove_standing_answer(id)?;
                Reply::Done
            }
            Request::FileWork {
                project,
                flow,
                harness,
                earlier,
                repositories,
                request,
                attachments,
            } => {
                let repositories = repositories
                    .into_iter()
                    .map(|choice| ChosenRepository {
                        name: choice.name,
                        writable: choice.writable,
                        base: choice.base,
                    })
                    .collect();
                let work = factory.file_work(Filing {
                    project,
                    flow,
                    harness,
                    earlier,
                    repositories,
                    request,
                    attachments: entries(attachments),
                })?;
                Reply::WorkFiled { work }
            }
            Request::ShowWork { work } => {
                let state = factory.state()?;
                let work = state.work(&work).ok_or_else(|| unknown_work(&work))?;
                let asked_again = self.waiting.get(&work.id);
                let tokens = (self.running_total)(&work.id);
                views::work_view(
                    &state,
                    work,
                    workflow::work_branch(&self.instance, &work.id),
                    |work| self.status(&state, work),
                    asked_again.map(|(reason, _)| reason.as_str()),
                    tokens,
                    now(),
                )
            }
            Request::ListWorks { project, all } => {
                let state = factory.state()?;
                if let Some(project) = &project {
                    workflow::known_project(&state, project)?;
                }
                let shown = state
                    .works
                    .iter()
                    .filter(|work| all || !work.status.is_ended())
                    .filter(|work| project.as_ref().is_none_or(|name| *name == work.project));
                let mut shown: Vec<_> = shown.collect();
                // each child work directly below its parent
                shown.sort_by_key(|work| {
                    domain::work_number(work.parent.as_ref().unwrap_or(&work.id))
                });
                Reply::Works {
                    works: shown
                        .into_iter()
                        .map(|work| views::work_line(work, self.status(&state, work)))
                        .collect(),
                }
            }
            Request::UnfinishedFiles { .. } | Request::InterruptSessions => {
                unreachable!("the server answers it with the core free")
            }
            Request::ListFiles { work } => {
                let state = factory.state()?;
                let work = state.work(&work).ok_or_else(|| unknown_work(&work))?;
                Reply::Files {
                    files: views::file_views(work),
                }
            }
            Request::ReadFile {
                work,
                path,
                step,
                visit,
            } => Reply::Content {
                content: Bytes(factory.read_file(&work, &path, step.as_deref(), visit)?),
            },
            Request::ExportWork { work } => {
                factory
                    .state()?
                    .work(&work)
                    .ok_or_else(|| unknown_work(&work))?;
                let files = factory
                    .folder(&work)?
                    .into_iter()
                    .map(|file| SentFile::new(file.path, file.content))
                    .collect();
                Reply::Export { files }
            }
            Request::Answer {
                work,
                text,
                keep,
                attachments,
            } => {
                let keep = keep.map(|keep| match keep {
                    contracts::Keep::Project => Keep::Project,
                    contracts::Keep::All => Keep::All,
                });
                factory.answer(&work, &text, keep, entries(attachments))?;
                Reply::Done
            }
            Request::Consent {
                work,
                passed,
                remark,
                attachments,
                strike,
            } => {
                let strike = strike.unwrap_or_default();
                let attached = entries(attachments);
                factory.consent(&work, passed, remark.as_deref(), attached, &strike)?;
                Reply::Done
            }
            Request::Remark {
                work,
                text,
                attachments,
            } => {
                factory.remark(&work, &text, entries(attachments))?;
                Reply::Done
            }
            Request::Retry { work, rounds } => {
                factory.retry(&work, rounds.map(NonZeroU32::get))?;
                Reply::Done
            }
            Request::Back {
                work,
                to,
                remark,
                attachments,
            } => {
                factory.back(&work, &to, &remark, entries(attachments))?;
                Reply::Done
            }
            Request::Pass { work } => {
                factory.pass(&work)?;
                Reply::Done
            }
            Request::End { work } => {
                for ended in factory.end(&work)? {
                    (self.stop_session)(&ended);
                    self.waiting.remove(&ended);
                    self.later.remove(&ended);
                }
                Reply::Done
            }
            Request::ChangeFlow { work, flow, at } => {
                factory.change_flow(&work, &flow, at.as_deref())?;
                Reply::Done
            }
            Request::GiveRepository {
                work,
                repository,
                writable,
            } => {
                factory.give_repository(&work, &repository, writable)?;
                Reply::Done
            }
            Request::ChangeHarness { work, harness } => {
                let in_session = matches!(self.in_flight.get(&work), Some(Some(_)));
                factory.change_harness(&work, &harness, in_session)?;
                // the next try is due at once, but not where the hosting is what keeps the work waiting
                if self.waiting.remove(&work).is_some() {
                    self.later.remove(&work);
                }
                Reply::Done
            }
            Request::Pending { project } => {
                let state = factory.state()?;
                if let Some(project) = &project {
                    workflow::known_project(&state, project)?;
                }
                Reply::Pending {
                    decisions: state
                        .works
                        .iter()
                        .filter(|work| {
                            project
                                .as_ref()
                                .is_none_or(|project| &work.project == project)
                        })
                        .filter_map(views::pending)
                        .collect(),
                    // a hold belongs to no project, so the filter leaves none out
                    harnesses: views::held_harnesses(&state),
                }
            }
            Request::ListFlows { project, harness } => {
                let state = factory.state()?;
                if let Some(project) = &project {
                    workflow::known_project(&state, project)?;
                }
                if let Some(harness) = &harness {
                    workflow::known_harness(&state, "harness", harness)?;
                }
                // the cost is counted for the harness named, or else the active harness of the project
                let harness = harness.or_else(|| {
                    project
                        .as_ref()
                        .and_then(|project| state.projects.get(project))
                        .and_then(|project| project.data.harness.clone())
                });
                let flows = views::flow_views(&state, project.as_deref(), harness.as_deref());
                Reply::Flows {
                    project,
                    harness,
                    flows,
                }
            }
            Request::AddHarness { text } => Reply::HarnessAdded {
                harness: factory.add_harness(&text)?,
            },
            Request::ListHarnesses => {
                let state = factory.state()?;
                Reply::Harnesses {
                    harnesses: workflow::harness_descriptions(&state)
                        .iter()
                        .map(|harness| views::harness_view(&state, harness, &self.taken()))
                        .collect(),
                }
            }
            Request::ShowHarness { harness } => {
                let state = factory.state()?;
                let described = workflow::known_harness(&state, "harness", &harness)?;
                views::harness_reply(views::harness_view(&state, &described, &self.taken()))
            }
            Request::ResumeHarness { harness } => {
                factory.resume_harness(&harness)?;
                Reply::Done
            }
            Request::SetHarnessLimit { harness, limit } => {
                factory.set_harness_limit(&harness, limit.map(NonZeroU32::get))?;
                Reply::Done
            }
            Request::SetHarnessClass {
                harness,
                class,
                entry,
            } => {
                let entry = entry.map(|entry| ClassEntry {
                    model: entry.model,
                    effort: entry.effort,
                });
                factory.set_harness_class(&harness, &class, entry)?;
                Reply::Done
            }
            Request::ShowReceipt { identity, sent_at } => {
                let state = factory.state()?;
                let Some((at, receipt)) = state.receipts.get(&identity) else {
                    let mut told = format!("the engine has no command `{identity}`");
                    let restored = views::restored_after(&state, sent_at.as_deref());
                    if let Some(at) = &restored {
                        told += &format!(
                            ", but its store was restored from a backup at {at} and does not know what was carried out before that"
                        );
                    }
                    self.called_unknown.insert(identity);
                    return Err(Refusal::Problems(vec![Problem {
                        code: "unknown-command",
                        field: Some(restored.map_or("identity", |_| "sent_at")),
                        description: told,
                    }]));
                };
                views::receipt_view(*at, receipt)
            }
            Request::Suspend => {
                factory.suspend(true)?;
                Reply::Stopping {
                    sessions: self.sessions(),
                }
            }
            Request::Resume => {
                factory.suspend(false)?;
                Reply::Done
            }
            // the server adds the size of the store
            Request::ShowEngine => {
                let state = factory.state()?;
                Reply::Status {
                    engine: Some(EngineView {
                        state: if self.stops() { "stopping" } else { "running" }.into(),
                        version: Some(crate::VERSION.into()),
                    }),
                    executor: None,
                    suspended: Some(state.suspended),
                    store_bytes: None,
                    last_backup: state.last_backup,
                    findings: Some(self.findings.values().flatten().cloned().collect()),
                }
            }
            // The server makes the file once this record stands, with the core free, and `end_backup` ends the command.
            Request::Backup { .. } => {
                if self.stops() {
                    return Err(Refusal::Problems(vec![Problem {
                        code: "engine-stopping",
                        field: None,
                        description: "the engine stops and begins no backup".into(),
                    }]));
                }
                if let Some(receipt) = factory.receipt.borrow_mut().as_mut() {
                    receipt.executing = true;
                }
                Reply::Done
            }
            Request::StopEngine => {
                self.stop();
                Reply::Stopping {
                    sessions: self.sessions(),
                }
            }
            Request::NameHarnessProgram { .. }
            | Request::CheckReadiness
            | Request::StopExecutor
            | Request::ShowExecutor
            | Request::ResumeExecutor => {
                return Err(Refusal::Problems(vec![workflow::Problem {
                    code: "wrong-channel",
                    field: None,
                    description:
                        "the programs and the readiness of a machine and the stop of its executor belong to that executor".into(),
                }]));
            }
        })
    }
}

fn response(answered: Result<Reply, Refusal>) -> Response {
    match answered {
        Ok(reply) => Response::Ok(reply),
        Err(refusal) => Response::Refused(failure(refusal).into()),
    }
}

// the same for a command that changes the store, which tells the state of its receipt where it is refused
pub fn commanded(answered: Result<Reply, Refusal>) -> Response {
    let mut response = response(answered);
    if let Response::Refused(refusal) = &mut response {
        refusal.state = match refusal.code.as_str() {
            // neither left a receipt of this command
            "identity-reused" | "unknown-command" | "before-restore" => None,
            // a record that failed may be in the store all the same
            "store-failed" => Some("uncertain".into()),
            _ => Some("failed".into()),
        };
    }
    response
}

// the checksum of the lines of a command
pub fn checksum(sent: &mut SentRequest) -> Sha256 {
    let mut lines = Sha256::default();
    contracts::write_lines(&mut lines, sent).expect("a checksum takes every line of a request");
    lines
}

// that of the lines and of what the command rests on
fn digest(lines: &Sha256, precondition: &str) -> String {
    let mut whole = lines.clone();
    let written = whole.write_all(precondition.as_bytes());
    written.expect("a checksum takes every byte");
    whole.hex()
}

fn refused_identity(code: &'static str, description: String) -> Refusal {
    Refusal::Problems(vec![Problem {
        code,
        field: Some("identity"),
        description,
    }])
}

// why a command was refused, as its receipt keeps it for good
fn kept(mut problems: Vec<Problem>) -> CommandFailure {
    for problem in &mut problems {
        problem.description = unquoted(&problem.description);
    }
    let failure = failure(Refusal::Problems(problems));
    let problems = failure.problems.into_iter();
    CommandFailure {
        code: failure.code,
        description: failure.description,
        retry_safe: failure.retry_safe,
        problems: problems
            .map(|problem| CommandProblem {
                code: problem.code,
                field: problem.field,
                description: problem.description,
            })
            .collect(),
    }
}

// The sentence of a refusal without what it quotes, which may be a secret that the owner typed. It goes from the first
// mark to the last, since a quote may hold such marks too.
fn unquoted(sentence: &str) -> String {
    const MARKS: [char; 2] = ['`', '"'];
    // the one refusal that repeats a word of its quote behind these words with no marks around it
    const REPEATED: &str = "` names no harness capability";
    let repeated = sentence.find(REPEATED);
    let sentence = repeated.map_or(sentence, |at| &sentence[..at + REPEATED.len()]);
    let (Some(first), Some(last)) = (sentence.find(MARKS), sentence.rfind(MARKS)) else {
        return sentence.into();
    };
    format!("{}…{}", &sentence[..=first], &sentence[last..])
}

// in seconds since the Unix epoch
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

fn unknown_work(work: &str) -> Refusal {
    Refusal::Problems(vec![workflow::Problem {
        code: "unknown-work",
        field: Some("work"),
        description: format!("no work `{work}`"),
    }])
}

// A refusal also quotes the files that a session handed over, and a quote never ends a line with a name. The text is the
// one before `failure` escapes it: a name may hold what the end of a line looks like there.
fn tells_of_a_full_disk(refusal: &Refusal) -> bool {
    let Refusal::Store(error) = refusal else {
        return false;
    };
    let mut lines = error.lines();
    lines.any(|line| FULL_DISK.iter().any(|told| line.ends_with(told)))
}

pub fn failure(refusal: Refusal) -> Failure {
    match refusal {
        Refusal::Problems(problems) => Failure {
            code: if problems.len() == 1 {
                problems[0].code.to_string()
            } else {
                "refused".into()
            },
            description: problems
                .iter()
                .map(|problem| problem.description.as_str())
                .collect::<Vec<_>>()
                .join("; "),
            // the engine never took such a command, or it left nothing of it; of one that was made before a restore,
            // which its time tells, it does not know that
            retry_safe: matches!(
                &problems[..],
                [only] if ["unknown-command", "engine-stopping", "backup-failed"].contains(&only.code)
                    && only.field != Some("sent_at")
            ),
            problems: problems
                .into_iter()
                .map(|problem| FieldProblem {
                    code: problem.code.into(),
                    field: problem.field.map(str::to_string),
                    description: problem.description,
                })
                .collect(),
        },
        // an error of Git takes several lines and is told in one, also as the recorded reason of a session
        Refusal::Store(error) => Failure {
            code: "store-failed".into(),
            description: contracts::escaped(&error),
            retry_safe: false,
            problems: Vec::new(),
        },
    }
}

fn entries(files: Vec<SentFile>) -> Vec<FileEntry> {
    files
        .into_iter()
        .map(|file| FileEntry {
            path: file.path,
            content: file.content,
        })
        .collect()
}

fn repository(setting: contracts::RepositorySetting) -> ProjectRepository {
    ProjectRepository {
        name: setting.name,
        address: setting.address,
        base: setting.base,
    }
}

fn change(
    factory: &Factory<GitStore>,
    project: &str,
    change: ProjectChange,
) -> Result<Reply, Refusal> {
    factory.change_project(project, change)?;
    Ok(Reply::Done)
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::Mutex;

    use contracts::EntryView;
    use domain::{Cause, RecordedCommit, RecordedPullRequest, StopReason, Usage, Verdict};
    use workflow::{Start, Store};

    use super::*;

    const IDENTITY: &str = "9f2c4e0b7a6d4c1e8f3a5b2d7c9e0f1a";

    fn filing() -> Request {
        filing_on("stand-in")
    }

    fn filing_on(harness: &str) -> Request {
        Request::FileWork {
            project: "bookshop".into(),
            flow: Some("quick".into()),
            harness: Some(harness.into()),
            earlier: None,
            repositories: Vec::new(),
            request: "Add price alerts.".into(),
            attachments: Vec::new(),
        }
    }

    // the core of an engine that starts on the store at the root
    fn started(root: &Path) -> io::Result<Core> {
        let store = workspace::Store::open(root).unwrap();
        let total = Arc::new(|_: &str| None);
        Core::new(
            "main".into(),
            Factory::new(GitStore(store)),
            Arc::new(|_| {}),
            total,
            Arc::default(),
            Arc::default(),
        )
    }

    // the core of an engine on a store of its own, which holds the work w1 at the first step of its flow
    fn core_with_w1(name: &str) -> (PathBuf, Core) {
        let root = crate::tests::root(name);
        let mut core = started(&root).unwrap();
        for request in [
            Request::AddProject {
                project: "bookshop".into(),
                repositories: vec![contracts::RepositorySetting {
                    name: "api".into(),
                    address: "github:owner/api".into(),
                    base: "main".into(),
                }],
                forbidden: Vec::new(),
            },
            Request::AddFlow {
                project: None,
                text: "flow quick\nrounds 1\nsession Build class=standard\noperation wait-for-checks\n"
                    .into(),
            },
            filing(),
        ] {
            let response = core.handle(request);
            assert!(matches!(response, Response::Ok(_)), "{response:?}");
        }
        (root, core)
    }

    // the step the engine takes at this look, if any
    fn step(core: &mut Core) -> Option<Box<StepRequest>> {
        match core.next_task() {
            Some(Task::Step(request)) => Some(request),
            Some(Task::CleanUp { work, .. } | Task::RemoveFiles { work, .. }) => {
                panic!("the cleanup of {work} came first")
            }
            Some(Task::Collect(collection)) => panic!("{collection:?} came first"),
            None => None,
        }
    }

    // the view of a work, whole in `reply`, and what the tests look at in it
    #[derive(Debug, PartialEq)]
    struct WorkView {
        work: String,
        harness: String,
        status: StatusView,
        history: Vec<EntryView>,
        cleanup_left: Vec<String>,
        reply: Reply,
    }

    fn w1(core: &mut Core) -> WorkView {
        view(core, "w1")
    }

    fn view(core: &mut Core, work: &str) -> WorkView {
        let response = core.handle(Request::ShowWork { work: work.into() });
        let Response::Ok(reply) = response else {
            panic!("{response:?}");
        };
        let Reply::Work {
            work,
            harness,
            status,
            history,
            cleanup_left,
            ..
        } = reply.clone()
        else {
            panic!("{reply:?}");
        };
        WorkView {
            work,
            harness,
            status,
            history,
            cleanup_left,
            reply,
        }
    }

    // why w1 waits for an executor, if it does
    fn waits(core: &mut Core) -> Option<String> {
        match w1(core).status {
            StatusView::WaitingForExecutor { reason, .. } => Some(reason),
            _ => None,
        }
    }

    // the places taken on the stand-in harness, which has three
    fn taken(core: &mut Core) -> u32 {
        let harness = "stand-in".to_string();
        match core.handle(Request::ShowHarness { harness }) {
            Response::Ok(Reply::Harness {
                sessions_running, ..
            }) => sessions_running,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_request_takes_the_numbers_that_a_flow_and_a_harness_take_themselves() {
        let request = |fields: &str| {
            let line = format!(
                "{{\"identity\":\"{IDENTITY}\",\"sent_at\":\"2026-12-01T10:15:00Z\",\"request\":{{\"command\":{fields}}}}}\n"
            );
            contracts::receive_request(&mut line.as_bytes()).is_ok()
        };
        for (number, right) in [
            ("-1", false),
            ("0", false),
            ("1", true),
            ("4294967295", true),
            ("4294967296", false),
        ] {
            let flow = format!("flow quick\nrounds {number}\nsession Build class=standard\n");
            let harness = format!(
                r#"{{"name": "kilo", "title": "Kilo", "program": "kilo", "login": [], "session_limit": {number}, "versions": ["1.0.0"]}}"#
            );
            assert_eq!(domain::Flow::parse(&flow).is_ok(), right, "{number}");
            let harness = sessions::AcpConfiguration::read(&harness);
            assert_eq!(harness.is_ok(), right, "{number}");
            let rounds = format!(r#""retry","work":"w1","rounds":{number}"#);
            let limit = format!(r#""set-harness-limit","harness":"kilo","limit":{number}"#);
            assert_eq!([rounds, limit].map(|fields| request(&fields)), [right; 2]);
        }
    }

    fn carry_out(core: &mut Core, identity: &str, request: Request) -> Response {
        let sent_at = "2026-12-01T10:15:00Z";
        let (identity, sent_at) = (Some(identity.to_string()), Some(sent_at.to_string()));
        let mut sent = SentRequest {
            identity,
            sent_at,
            request,
        };
        let lines = checksum(&mut sent);
        let [identity, sent_at] = [sent.identity, sent.sent_at].map(Option::unwrap);
        core.carry_out(&identity, &sent_at, &lines, sent.request)
    }

    fn code(response: Response) -> String {
        match response {
            Response::Refused(failure) => failure.code,
            Response::Ok(reply) => panic!("{reply:?}"),
        }
    }

    #[test]
    fn the_digest_of_a_command_runs_over_its_request_the_contents_of_its_files_and_the_state() {
        let (root, mut core) = core_with_w1("digest");
        let digest = |core: &mut Core, identity: &str, contents: [&[u8]; 2]| {
            let named = ["a", "b"].into_iter().zip(contents);
            let request = Request::Remark {
                work: "w1".into(),
                text: "See these.".into(),
                attachments: named
                    .map(|(path, content)| SentFile::new(path.into(), content.to_vec()))
                    .collect(),
            };
            carry_out(core, identity, request);
            let (identity, sent_at) = (identity.to_string(), None);
            match core.handle(Request::ShowReceipt { identity, sent_at }) {
                Response::Ok(Reply::Receipt {
                    precondition,
                    digest,
                    ..
                }) => (precondition, digest),
                other => panic!("{other:?}"),
            }
        };
        // that of `sha256sum` over these lines and, with no line feed behind it, `running Build 1`
        // {"attachments":[{"bytes":3,"path":"a"},{"bytes":3,"path":"b"}],"command":"remark","text":"See these.","work":"w1"}
        // {"content":"b25l"}
        // {"content":"dHdv"}
        let sum = "2de36f10280edaec85089a9c24989cbd4591f14f28266b15b83cadab3ddd9a1b";
        let [first, second, third, fourth] =
            ["9", "8", "7", "6"].map(|digit| IDENTITY.replace('9', digit));
        let stood = |state: &str, sum: &str| (state.to_string(), sum.to_string());
        let running = "running Build 1";
        let one = digest(&mut core, &first, [b"one", b"two"]);
        assert_eq!(one, stood(running, sum));
        let (state, lengths_alone) = digest(&mut core, &second, [b"one", b"six"]);
        assert_eq!(state, running);
        assert_ne!(lengths_alone, sum);
        let again = digest(&mut core, &third, [b"one", b"two"]);
        assert_eq!(again, stood(running, sum), "the identity is no part of it");
        core.handle(Request::End { work: "w1".into() });
        let (state, later) = digest(&mut core, &fourth, [b"one", b"two"]);
        assert_eq!(state, "ended");
        assert_ne!(later, sum);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_command_whose_record_the_store_refuses_has_no_receipt_and_may_arrive_again() {
        let (root, mut core) = core_with_w1("receipt-refused");
        let end = || Request::End { work: "w1".into() };
        let pass = || Request::Pass { work: "w1".into() };
        let receipts = |core: &Core| core.factory.state().unwrap().receipts.len();
        refuse_records(&root, 2);
        // a command that a rule refuses is no different: without its receipt the second copy would be a new command
        for request in [end(), pass()] {
            assert_eq!(
                code(carry_out(&mut core, IDENTITY, request)),
                "store-failed"
            );
            assert_eq!(receipts(&core), 0);
        }
        // nothing of them is left for the record of another change
        core.handle(filing());
        assert_eq!(receipts(&core), 0);
        assert_eq!(
            carry_out(&mut core, IDENTITY, end()),
            Response::Ok(Reply::Done)
        );
        assert_eq!(receipts(&core), 1);
        log_can_be_read(&root, false);
        assert_eq!(code(carry_out(&mut core, IDENTITY, end())), "store-failed");
        log_can_be_read(&root, true);
        assert!(matches!(
            carry_out(&mut core, IDENTITY, end()),
            Response::Ok(Reply::Receipt { .. })
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_backup_holds_the_end_of_the_engine_and_one_that_is_not_recorded_is_uncertain_at_the_next_start()
     {
        let (root, mut core) = core_with_w1("backup-refused");
        let path = || String::from("/copies/a.tar");
        let command = Request::Backup { path: path() };
        let begun = carry_out(&mut core, IDENTITY, command);
        assert_eq!(begun, Response::Ok(Reply::Done));
        core.backups = 1;
        stop(&mut core);
        assert!(!core.has_ended(), "the engine ends within a backup");

        refuse_records(&root, 1);
        let at = "2026-12-01T10:15:00Z".into();
        let failure = match core.end_backup(IDENTITY, path(), at, Ok(10_240)) {
            Response::Refused(failure) => failure,
            Response::Ok(reply) => panic!("{reply:?}"),
        };
        assert_eq!(
            (failure.code.as_str(), failure.retry_safe),
            ("store-failed", false)
        );
        assert_eq!(failure.state.as_deref(), Some("uncertain"));
        let told = "the backup at `/copies/a.tar` is complete, but the store did not record it: ";
        assert!(failure.description.starts_with(told), "{failure:?}");
        assert!(core.has_ended());
        let state = core.factory.state().unwrap();
        assert!(state.receipts[IDENTITY].1.executing);

        drop(core);
        let state = started(&root).unwrap().factory.state().unwrap();
        let receipt = &state.receipts[IDENTITY].1;
        assert!(!receipt.executing);
        assert_eq!(views::receipt_state(receipt), "uncertain");
        assert_eq!(state.last_backup, None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_receipt_of_a_command_names_the_harness_that_it_added() {
        let (root, mut core) = core_with_w1("receipt-harness");
        let text = r#"{"name": "kilo", "title": "Kilo", "program": "kilo", "login": [], "session_limit": 1, "versions": ["1.0.0"]}"#;
        let add = || Request::AddHarness { text: text.into() };
        let added = carry_out(&mut core, IDENTITY, add());
        assert!(
            matches!(added, Response::Ok(Reply::HarnessAdded { .. })),
            "{added:?}"
        );
        let Response::Ok(Reply::Receipt { target, .. }) = carry_out(&mut core, IDENTITY, add())
        else {
            panic!("no receipt");
        };
        assert_eq!(target.as_deref(), Some("kilo"));
        fs::remove_dir_all(root).unwrap();
    }

    // a time no test reaches, however slow its machine is
    fn in_an_hour() -> Instant {
        Instant::now() + Duration::from_secs(3600)
    }

    // the end of a step that passed and left nothing
    fn passed() -> StepEnd {
        StepEnd::Handed(StepOutcome {
            verdict: Verdict::Passed { report: None },
            files: Vec::new(),
            removed: Vec::new(),
            commits: Vec::new(),
            conflicts: Vec::new(),
            reviews: Vec::new(),
            pull_requests: Vec::new(),
            usage: None,
        })
    }

    fn passed_with(path: &str) -> StepEnd {
        let mut end = passed();
        if let StepEnd::Handed(outcome) = &mut end {
            outcome.files.push(FileEntry {
                path: path.into(),
                content: b"built".to_vec(),
            });
        }
        end
    }

    // the end of a session that its harness ended for the cause
    fn caused(reason: &str, cause: Cause) -> StepEnd {
        StepEnd::Unfinished {
            reason: reason.into(),
            known: true,
            usage: None,
            stop: None,
            cause: Some(cause),
        }
    }

    // that of one the limit of its harness cut; a reset that a test waits out takes 5 seconds, as it must still be
    // ahead when the end is recorded, also on a machine under load
    fn cut(resets_at: Option<u64>) -> StepEnd {
        caused("the usage limit is reached", Cause::Limit { resets_at })
    }

    // What Git runs around the commit of each record from now on. A shell writes it: had this process written it,
    // one that another test starts meanwhile would hold it open, and Git could not run it.
    fn hook(root: &Path, name: &str, script: &str) {
        let write = r##"mkdir -p .git/hooks && cd .git/hooks &&
            printf '#!/bin/sh\n%s\n' "$2" > "$1" && chmod +x "$1""##;
        let mut shell = std::process::Command::new("sh");
        shell.args(["-c", write, "sh", name, script]);
        assert!(shell.current_dir(root).status().unwrap().success());
    }

    // the store at the root refuses this many records from now on
    fn refuse_records(root: &Path, times: u32) {
        fs::write(root.join(".git/refusals"), times.to_string()).unwrap();
        let script = "left=$(cat .git/refusals)
[ $left = 0 ] && exit 0
echo $((left - 1)) > .git/refusals
echo 'refused for a moment' >&2
exit 1";
        hook(root, "pre-commit", script);
    }

    // whether the log of the store at the root can be read from now on: a link to itself stands in its place until then
    fn log_can_be_read(root: &Path, readable: bool) {
        let (log, kept) = (root.join("events.jsonl"), root.join("kept"));
        if readable {
            fs::rename(&kept, &log).unwrap();
        } else {
            fs::rename(&log, &kept).unwrap();
            symlink("events.jsonl", &log).unwrap();
        }
    }

    #[test]
    fn a_task_that_got_no_thread_is_handed_out_again() {
        let (root, mut core) = core_with_w1("no-thread");
        assert!(step(&mut core).is_some());
        assert!(step(&mut core).is_none(), "the step of w1 is in flight");
        assert_eq!(core.next_wake(), None);

        core.hand_back("w1");
        assert!(
            core.next_wake().is_some(),
            "the engine looks again by itself"
        );
        let request = step(&mut core).expect("the step of w1 is in flight still");
        assert_eq!(core.next_wake(), None);

        // the next poll of w1 is due, and the cleanup of w2, which the owner ended, gets no thread
        let after = Duration::ZERO;
        core.finish(&request, Ok(StepEnd::NotYet { after }));
        core.handle(filing());
        core.handle(Request::End { work: "w2".into() });
        assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
        let refused = Instant::now();
        core.hand_back("w2");
        assert!(
            core.next_wake() >= Some(refused + LOOK_AGAIN),
            "the engine looks again after a while, not at once"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_the_machine_gets_of_a_work_carries_the_time_of_its_filing() {
        let (root, mut core) = core_with_w1("time-of-the-filing");
        let state = core.factory.state().unwrap();
        let filed_at = state.work("w1").unwrap().filed_at;
        assert!(filed_at > 0);
        let request = step(&mut core).expect("the step of w1 is due");
        assert_eq!(request.filed_at, filed_at);
        let request = core.record_start(&request, &Learned::default()).unwrap();
        assert_eq!(request.filed_at, filed_at);
        core.handle(Request::End { work: "w1".into() });
        core.finish(&request, Ok(passed()));
        let Some(Task::CleanUp { filed_at: of, .. }) = core.next_task() else {
            panic!("the owner ended w1");
        };
        assert_eq!(of, filed_at);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_next_visit_and_the_cleanup_get_the_pull_request_that_a_stop_or_a_passed_step_recorded() {
        let (root, mut core) = core_with_w1("cleanup-pull-request");
        core.handle(Request::End { work: "w1".into() });
        assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
        core.handle(Request::AddFlow {
            project: None,
            text:
                "flow quick\nrounds 1\nsession Build class=standard\noperation open-pull-request\n"
                    .into(),
        });
        core.handle(filing());
        let request = step(&mut core).expect("the Build of w2 is due");
        core.record_start(&request, &Learned::default()).unwrap();
        core.finish(&request, Ok(passed()));

        let request = step(&mut core).expect("open-pull-request is due");
        let opened = RecordedPullRequest {
            repository: "api".into(),
            number: 7,
            url: "https://hosting/pull/7".into(),
            merged: false,
            green: None,
        };
        // the step stopped after it had opened one, and its next visit found another in its place
        let stopped = StepEnd::Stopped {
            reason: StopReason::HostingRefused {
                cause: "no right to push".into(),
                open: Vec::new(),
            },
            pull_requests: vec![opened.clone()],
            pushed: vec!["api".into()],
        };
        core.finish(&request, Ok(stopped));
        let Reply::Work { pull_requests, .. } = view(&mut core, "w2").reply else {
            panic!("no work");
        };
        assert_eq!(pull_requests[0].url, opened.url);
        let retried = Request::Retry {
            work: "w2".into(),
            rounds: None,
        };
        assert_eq!(core.handle(retried), Response::Ok(Reply::Done));
        let request = step(&mut core).expect("open-pull-request is due again");
        assert_eq!(request.repositories[0].pull_request, Some(7));
        assert!(request.repositories[0].pushed);
        let mut passes = passed();
        if let StepEnd::Handed(outcome) = &mut passes {
            let number = 8;
            let pull = RecordedPullRequest { number, ..opened };
            outcome.pull_requests.push(pull);
        }
        core.finish(&request, Ok(passes));
        let Some(Task::CleanUp { repositories, .. }) = core.next_task() else {
            panic!("w2 walked its flow to the end");
        };
        assert_eq!(repositories[0].pull_request, Some(8));
        assert!(repositories[0].pushed);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_work_whose_order_fails_is_tried_again_after_waits_that_double_up_to_30_seconds() {
        let (root, mut core) = core_with_w1("waits");
        // the seconds until the next try of the step, which fails now with no session started
        let fails = |core: &mut Core, reason: &str| {
            let request = step(core).expect("the step of w1 is due");
            assert_eq!(waits(core), None, "a try that runs is no wait");
            let failed = Instant::now();
            core.finish(&request, Err(reason.into()));
            assert!(
                step(core).is_none(),
                "the step of w1 is tried again at once"
            );
            assert_eq!(waits(core).as_deref(), Some(reason));
            let next = core.next_wake().expect("w1 is tried again by itself");
            (next - failed).as_secs()
        };
        for seconds in [1, 2, 4, 8, 16, 30, 30] {
            let reason = format!("no executor, {seconds} s before the next try");
            assert_eq!(fails(&mut core, &reason), seconds);
            // the wait is over
            core.later.clear();
        }

        // a session that starts forgets the wait, and a session that fails starts fresh at once
        let request = step(&mut core).unwrap();
        core.record_start(&request, &Learned::default()).unwrap();
        assert_eq!(waits(&mut core), None);
        core.finish(&request, Err("the session was lost".into()));
        assert_eq!(fails(&mut core, "no executor"), 1);
        core.later.clear();

        // so does a turn that is not over yet, and nothing limits how many come in a row
        let after = Duration::from_secs(3600);
        for _ in 0..20 {
            let request = step(&mut core).unwrap();
            core.finish(&request, Ok(StepEnd::NotYet { after }));
            assert_eq!(waits(&mut core), None);
            core.later.clear();
        }
        assert_eq!(fails(&mut core, "no executor"), 1);

        // and the end of the work
        core.handle(Request::End { work: "w1".into() });
        assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
        assert!(step(&mut core).is_none());
        assert_eq!(core.next_wake(), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn each_work_that_waits_for_an_executor_holds_no_other_and_has_a_wait_of_its_own() {
        let (root, mut core) = core_with_w1("own-waits");
        core.handle(filing());
        // the seconds until the next try of the work, whose step is due and fails now with no session started
        let fails = |core: &mut Core, work: &str| {
            core.later.remove(work);
            let request = step(core).expect("a step is due");
            assert_eq!(request.work, work);
            let failed = Instant::now();
            core.finish(&request, Err("no executor".into()));
            (core.later[work] - failed).as_secs()
        };
        let waited = ["w1", "w2", "w1", "w1", "w2"].map(|work| fails(&mut core, work));
        assert_eq!(waited, [1, 1, 2, 4, 2]);

        // the wait of w2 is over before that of w1: its session starts, and then a turn of it passes
        let wait_of_w1 = |core: &Core| {
            (
                core.waiting.get("w1").cloned(),
                core.later.get("w1").copied(),
            )
        };
        let kept = wait_of_w1(&core);
        core.later.remove("w2");
        let request = step(&mut core).expect("the step of w2 is due");
        core.record_start(&request, &Learned::default()).unwrap();
        assert_eq!(wait_of_w1(&core), kept);
        let after = Duration::from_secs(3600);
        core.finish(&request, Ok(StepEnd::NotYet { after }));
        assert_eq!(wait_of_w1(&core), kept);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_session_step_holds_a_place_from_its_hand_out_until_its_thread_returns() {
        let (root, mut core) = core_with_w1("places");
        for _ in 0..5 {
            core.handle(filing());
        }
        let waits_for_place = |core: &mut Core, work: &str| {
            let status = view(core, work).status;
            matches!(status, StatusView::WaitingForPlace { harness, .. } if harness == "stand-in")
        };
        let next = |core: &mut Core| step(core).map(|request| request.work.clone());

        // no start is recorded yet
        let [first, second, third] = [(); 3].map(|()| step(&mut core).unwrap());
        assert_eq!(next(&mut core), None);
        assert_eq!(taken(&mut core), 3);
        assert!(!waits_for_place(&mut core, "w1"));
        assert!(waits_for_place(&mut core, "w4"));

        // the owner ends w1, whose session takes a while to end; its cleanup takes no place
        core.handle(Request::End { work: "w1".into() });
        assert_eq!(next(&mut core), None);
        core.finish(&first, Err("the session was stopped".into()));
        assert_eq!(taken(&mut core), 2);
        assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
        assert_eq!(next(&mut core).as_deref(), Some("w4"));

        // the session of w2 passes, and its operation needs no place and takes none
        core.record_start(&second, &Learned::default()).unwrap();
        core.finish(&second, Ok(passed()));
        assert_eq!(next(&mut core).as_deref(), Some("w5"));
        assert_eq!(next(&mut core).as_deref(), Some("w2"));
        assert_eq!(taken(&mut core), 3);

        // the turn of w3 ends before a session starts, and its next one waits for a place again
        let after = Duration::from_secs(3600);
        core.finish(&third, Ok(StepEnd::NotYet { after }));
        assert_eq!(next(&mut core).as_deref(), Some("w6"));
        assert!(!waits_for_place(&mut core, "w3"));
        core.later.clear();
        assert!(waits_for_place(&mut core, "w3"));

        // the step of w6 gets no thread, and its place goes to the work that became ready first
        core.hand_back("w6");
        assert_eq!(taken(&mut core), 2);
        assert_eq!(next(&mut core).as_deref(), Some("w3"));
        assert_eq!(next(&mut core), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_session_step_whose_turn_ends_before_its_session_has_no_place_until_it_is_taken_again() {
        let (root, mut core) = core_with_w1("place-back");
        let request = step(&mut core).unwrap();
        assert_eq!(taken(&mut core), 1);

        // the refresh of a mirror failed for a while
        let after = Duration::from_secs(3600);
        core.finish(&request, Ok(StepEnd::NotYet { after }));
        assert!(step(&mut core).is_none());
        assert_eq!(taken(&mut core), 0);
        let shown = w1(&mut core);
        let step_of_w1 = "Build".to_string();
        assert_eq!(shown.status, StatusView::Running { step: step_of_w1 });
        assert!(shown.history.is_empty(), "{:?}", shown.history);

        core.later.clear();
        assert_eq!(step(&mut core).unwrap().visit, request.visit);
        assert_eq!(taken(&mut core), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_engine_looks_again_by_itself_once_a_limit_passes_also_where_it_started_again() {
        // when the engine that knows of the limit looks again by itself, and when one that starts after it does
        let looks = |name: &str, resets_at: Option<u64>| {
            let (root, mut core) = core_with_w1(name);
            let request = step(&mut core).unwrap();
            core.record_start(&request, &Learned::default()).unwrap();
            core.finish(&request, Ok(cut(resets_at)));
            let mut looks = Vec::new();
            for _ in 0..2 {
                assert!(step(&mut core).is_none(), "a step starts within the limit");
                assert_eq!(
                    w1(&mut core).status,
                    StatusView::WaitingForLimit {
                        step: "Build".into(),
                        harness: "stand-in".into(),
                        resets_at: resets_at.map(contracts::utc)
                    }
                );
                let wake = core
                    .next_wake()
                    .expect("w1 waits for a command of the owner");
                looks.push(wake.saturating_duration_since(Instant::now()));
                drop(core);
                core = started(&root).unwrap();
            }
            fs::remove_dir_all(root).unwrap();
            looks
        };
        let seconds = |from, to| Duration::from_secs(from)..=Duration::from_secs(to);
        for wake in looks("limit-near", Some(now() + 40)) {
            assert!(seconds(20, 41).contains(&wake), "{wake:?}");
        }
        // it reads the clock of the machine again each minute, which a sleeping machine does not hold up
        for (name, resets_at) in [("limit-far", Some(now() + 18_000)), ("limit-unknown", None)] {
            for wake in looks(name, resets_at) {
                assert!(seconds(40, 60).contains(&wake), "{name}: {wake:?}");
            }
        }
    }

    #[test]
    fn two_harnesses_have_a_limit_each_and_the_engine_looks_again_as_each_passes() {
        let (root, mut core) = core_with_w1("two-limits");
        core.handle(filing_on("codex"));
        let [first, second] = [(); 2].map(|()| step(&mut core).unwrap());
        core.record_start(&first, &Learned::default()).unwrap();
        core.record_start(&second, &Learned::default()).unwrap();
        let late = now() + 18_000;
        core.finish(&first, Ok(cut(Some(late))));
        let soon = now() + 5;
        core.finish(&second, Ok(cut(Some(soon))));
        assert!(step(&mut core).is_none(), "a step starts within its limit");
        for (work, harness, resets_at) in [("w1", "stand-in", late), ("w2", "codex", soon)] {
            assert_eq!(
                view(&mut core, work).status,
                StatusView::WaitingForLimit {
                    step: "Build".into(),
                    harness: harness.into(),
                    resets_at: Some(contracts::utc(resets_at))
                }
            );
        }
        let wake = core
            .next_wake()
            .expect("both works wait for a command of the owner");
        let wake = wake.saturating_duration_since(Instant::now());
        assert!(wake < Duration::from_secs(10), "{wake:?}");

        // the limit of codex passes, and that of the stand-in harness is still ahead
        while now() <= soon {
            std::thread::sleep(Duration::from_millis(10));
        }
        let request = step(&mut core).expect("the Build of w2 is due");
        assert_eq!(request.work, "w2");
        assert!(step(&mut core).is_none(), "w1 starts within its limit");
        assert!(
            core.next_wake().is_some(),
            "w1 waits for a command of the owner"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_step_prepared_for_another_configuration_of_its_harness_is_prepared_again_before_its_start()
    {
        let (root, mut core) = core_with_w1("configured-anew");
        let first = step(&mut core).unwrap();
        core.record_start(&first, &Learned::default()).unwrap();
        let add = |core: &mut Core, tool: &str| {
            let text = format!(
                r#"{{"name": "kilo", "title": "Kilo", "program": "kilo", "login": [".local/share/kilo"],
                "versions": ["1.0.0"], "tools": ["{tool}"]}}"#
            );
            let added = core.handle(Request::AddHarness { text });
            assert!(matches!(added, Response::Ok(_)), "{added:?}");
        };
        add(&mut core, "lens@1.0");
        core.handle(filing_on("kilo"));
        let prepared = step(&mut core).unwrap();
        assert_eq!(prepared.work, "w2");

        // the tool of the new configuration was not there when the step was prepared
        add(&mut core, "lens@9.9");
        let refused = core
            .record_start(&prepared, &Learned::default())
            .unwrap_err();
        core.finish(&prepared, Err(refused));
        let again = step(&mut core).expect("w2 waits, as after an order that failed");
        assert_eq!(again.work, "w2");
        assert!(again.configuration.as_ref().unwrap().contains("lens@9.9"));
        core.record_start(&again, &Learned::default()).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_step_prepared_as_its_harness_becomes_limited_starts_no_session_and_waits_for_the_limit() {
        let (root, mut core) = core_with_w1("limit-prepared");
        core.handle(filing());
        core.handle(filing());
        let [first, second, third] = [(); 3].map(|()| step(&mut core).unwrap());
        core.record_start(&third, &Learned::default()).unwrap();
        core.finish(&third, Ok(passed()));
        core.record_start(&first, &Learned::default()).unwrap();
        core.finish(&first, Ok(cut(Some(now() + 3600))));

        // the step of w2 was handed out before the limit was known, and is prepared now
        let refused = core.record_start(&second, &Learned::default()).unwrap_err();
        assert_eq!(refused, "the harness `stand-in` is held or in its limit");
        core.finish(&second, Err(refused));
        let w2 = view(&mut core, "w2");
        assert!(
            matches!(w2.status, StatusView::WaitingForLimit { .. }),
            "{:?}",
            w2.status
        );
        assert!(w2.history.is_empty(), "{:?}", w2.history);

        // the operation of w3 goes on, and waits for an executor where none takes its order
        let request = step(&mut core).expect("wait-for-checks of w3 is due");
        assert_eq!(request.work, "w3");
        core.finish(&request, Err("no executor".into()));
        let status = view(&mut core, "w3").status;
        assert!(
            matches!(status, StatusView::WaitingForExecutor { .. }),
            "{status:?}"
        );
        assert!(step(&mut core).is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_start_refused_for_a_limit_that_passes_before_its_thread_returns_waits_for_nothing() {
        let (root, mut core) = core_with_w1("limit-passed-since");
        core.handle(filing());
        let [first, second] = [(); 2].map(|()| step(&mut core).unwrap());
        // an order of w2 finds no executor, and the next one is prepared
        core.finish(&second, Err("no executor".into()));
        core.later.clear();
        let second = step(&mut core).unwrap();
        core.record_start(&first, &Learned::default()).unwrap();
        let resets_at = now() + 5;
        core.finish(&first, Ok(cut(Some(resets_at))));
        let refused = core.record_start(&second, &Learned::default()).unwrap_err();
        while now() <= resets_at {
            std::thread::sleep(Duration::from_millis(10));
        }
        core.finish(&second, Err(refused));
        assert_eq!(
            view(&mut core, "w2").status,
            StatusView::Running {
                step: "Build".into()
            }
        );
        let [again, second] = [(); 2].map(|()| step(&mut core).expect("w1 and w2 are due"));
        assert_eq!([&again.work, &second.work], ["w1", "w2"]);

        // the next start of w2 is refused by the store, and that is an order that failed, the first in a row
        refuse_records(&root, 1);
        let refused = core.record_start(&second, &Learned::default()).unwrap_err();
        core.finish(&second, Err(refused));
        let status = view(&mut core, "w2").status;
        assert!(
            matches!(&status, StatusView::WaitingForExecutor { reason, .. } if reason.contains("refused for a moment")),
            "{status:?}"
        );
        assert_eq!(core.waiting["w2"].1, FIRST_WAIT);
        fs::remove_dir_all(root).unwrap();
    }

    // the status of a work whose Build waits for the owner to resume the stand-in harness
    fn held(reason: &str) -> StatusView {
        StatusView::WaitingForHarness {
            step: "Build".into(),
            harness: "stand-in".into(),
            reason: reason.into(),
        }
    }

    fn resume(core: &mut Core) {
        let harness = "stand-in".to_string();
        let resumed = core.handle(Request::ResumeHarness { harness });
        assert_eq!(resumed, Response::Ok(Reply::Done));
    }

    #[test]
    fn a_step_prepared_as_its_harness_becomes_held_starts_no_session_until_the_owner_resumes_it() {
        let (root, mut core) = core_with_w1("hold-prepared");
        core.handle(filing());
        let [first, second] = [(); 2].map(|()| step(&mut core).unwrap());
        core.record_start(&first, &Learned::default()).unwrap();
        core.finish(&first, Ok(caused("log in", Cause::Login)));

        // the step of w2 was handed out before the hold, and is prepared now
        let refused = core.record_start(&second, &Learned::default()).unwrap_err();
        assert_eq!(refused, "the harness `stand-in` is held or in its limit");
        core.finish(&second, Err(refused));
        assert!(view(&mut core, "w2").history.is_empty());

        // nothing is tried by itself, also where the engine starts again
        for _ in 0..2 {
            assert!(step(&mut core).is_none(), "a step starts on a held harness");
            assert_eq!(core.next_wake(), None);
            for work in ["w1", "w2"] {
                assert_eq!(view(&mut core, work).status, held("log in"));
            }
            drop(core);
            core = started(&root).unwrap();
        }
        resume(&mut core);
        let started = [(); 2].map(|()| step(&mut core).expect("w1 and w2 are due"));
        assert_eq!(started.map(|request| request.work), ["w1", "w2"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_harness_is_held_once_and_again_where_its_login_still_does_not_work_after_the_resume() {
        let (root, mut core) = core_with_w1("hold-again");
        core.handle(filing());
        core.handle(filing());
        let records = || {
            let log = fs::read_to_string(root.join("events.jsonl")).unwrap();
            log.lines().count()
        };
        let [first, second, third] = [(); 3].map(|()| step(&mut core).unwrap());
        core.record_start(&first, &Learned::default()).unwrap();
        core.record_start(&second, &Learned::default()).unwrap();
        let before = records();
        core.finish(&first, Ok(caused("log in", Cause::Login)));
        assert_eq!(records(), before + 1, "the end and the hold are one record");

        // the session of w2 ends on the same login, and w3 finds it before its session starts
        core.finish(&second, Ok(caused("log in, says w2", Cause::Login)));
        core.finish(&third, Ok(caused("log in, says w3", Cause::Login)));
        assert_eq!(records(), before + 2, "w3 has nothing to record");
        for (work, entries) in [("w1", 1), ("w2", 1), ("w3", 0)] {
            let view = view(&mut core, work);
            assert_eq!(view.status, held("log in"));
            assert_eq!(view.history.len(), entries, "{:?}", view.history);
        }

        // the owner resumes the harness and logged in to nothing
        resume(&mut core);
        let request = step(&mut core).expect("the Build of w1 is due");
        core.finish(&request, Ok(caused("log in at last", Cause::Login)));
        assert_eq!(w1(&mut core).status, held("log in at last"));
        assert_eq!(w1(&mut core).history.len(), 1, "no session started");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_session_older_than_the_last_resume_of_its_harness_holds_nothing_with_a_dead_login() {
        let (root, mut core) = core_with_w1("hold-older");
        core.handle(filing());
        // the Review of w3, a work on the stand-in harness too, runs on codex
        core.handle(Request::SetHarness {
            project: "bookshop".into(),
            harness: "stand-in".into(),
            checking_harness: Some("codex".into()),
        });
        core.handle(Request::AddFlow {
            project: None,
            text: "flow quick\nrounds 1\nsession Build class=standard\nsession Review class=strong back=Build\n"
                .into(),
        });
        core.handle(filing());
        let [mut first, mut second, build] = [(); 3].map(|()| step(&mut core).unwrap());
        core.record_start(&build, &Learned::default()).unwrap();
        core.finish(&build, Ok(passed()));
        let review = step(&mut core).expect("the Review of w3 is due");
        core.record_start(&review, &Learned::default()).unwrap();
        for said in ["log in", "log in again"] {
            core.record_start(&first, &Learned::default()).unwrap();
            core.record_start(&second, &Learned::default()).unwrap();
            // no resume came since both sessions began, so the login that of w1 meets is the one of now
            core.finish(&first, Ok(caused(said, Cause::Login)));
            assert_eq!(w1(&mut core).status, held(said));
            resume(&mut core);

            // that of w2 knows the login of before alone, so its step starts again at once
            core.finish(&second, Ok(caused(said, Cause::Login)));
            [first, second] = [(); 2].map(|()| step(&mut core).expect("w1 and w2 are due"));
            assert_eq!([&first.work, &second.work], ["w1", "w2"]);
        }

        // the Review of w3 is the oldest session of all, and the owner resumed no codex. The harness of its work was resumed
        // since and is held once more, which says nothing of the login of codex
        core.finish(&first, Ok(caused("log in once more", Cause::Login)));
        core.finish(&review, Ok(caused("log in to codex", Cause::Login)));
        let status = view(&mut core, "w3").status;
        assert!(
            matches!(&status, StatusView::WaitingForHarness { harness, .. } if harness == "codex"),
            "{status:?}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    // the answer to the owner who puts w1 on the harness
    fn change_harness(core: &mut Core, harness: &str) -> Response {
        core.handle(Request::ChangeHarness {
            work: "w1".into(),
            harness: harness.into(),
        })
    }

    #[test]
    fn the_harness_of_a_work_changes_only_where_no_session_of_it_is_prepared_or_open() {
        let (root, mut core) = core_with_w1("change-harness");
        let changed = Response::Ok(Reply::Done);
        let refused = |core: &mut Core, state: &str| match change_harness(core, "codex") {
            Response::Refused(failure) => {
                assert_eq!(failure.code, "session-running", "{state}");
                assert_eq!(failure.description, "a session of work `w1` runs");
            }
            taken => panic!("{state}: {taken:?}"),
        };
        let request = step(&mut core).unwrap();
        refused(&mut core, "the machine prepares the session");
        core.record_start(&request, &Learned::default()).unwrap();
        refused(&mut core, "the session runs");
        // the store refuses each record of the end, so the start stays open with no thread behind it
        refuse_records(&root, 2);
        core.finish(&request, Err("the session was lost".into()));
        refused(&mut core, "the end of the session is not recorded");

        // an engine that starts again ends that session on the harness it ran on
        drop(core);
        let mut core = started(&root).unwrap();
        assert_eq!(change_harness(&mut core, "codex"), changed);
        let request = step(&mut core).expect("the Build of w1 is due");
        assert_eq!(request.harness, "codex");
        core.record_start(&request, &Learned::default()).unwrap();
        core.finish(&request, Ok(passed()));
        let state = core.factory.state().unwrap();
        let sessions = state.work("w1").unwrap().sessions();
        let ran_on: Vec<_> = sessions.map(|session| &session.harness).collect();
        assert_eq!(ran_on, ["stand-in", "codex"]);

        // an operation runs on no harness, so the change waits for no thread of one
        let request = step(&mut core).expect("wait-for-checks is due");
        assert_eq!(change_harness(&mut core, "claude-code"), changed);
        core.finish(&request, Ok(passed()));
        assert_eq!(w1(&mut core).harness, "claude-code");
        assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_change_of_the_harness_ends_the_wait_after_a_failed_order_and_keeps_the_pause_of_the_hosting()
     {
        let (root, mut core) = core_with_w1("change-harness-waits");
        // the engine tried the stand-in harness twice, and its next try is an hour away
        for next_try in [Instant::now(), in_an_hour()] {
            let request = step(&mut core).unwrap();
            core.finish(&request, Err("no program".into()));
            core.later.insert("w1".into(), next_try);
        }
        assert!(step(&mut core).is_none());
        change_harness(&mut core, "codex");
        assert_eq!(waits(&mut core), None);
        let request = step(&mut core).expect("w1 waits for its next try");
        assert_eq!(request.harness, "codex");
        core.finish(&request, Err("no login".into()));
        assert_eq!(core.waiting["w1"].1, FIRST_WAIT, "the waits start over");

        // the refresh of a mirror failed for a while, which no harness has to do with
        change_harness(&mut core, "claude-code");
        let request = step(&mut core).unwrap();
        let after = Duration::from_secs(3600);
        core.finish(&request, Ok(StepEnd::NotYet { after }));
        let next_try = core.later["w1"];
        change_harness(&mut core, "codex");
        assert!(step(&mut core).is_none());
        assert_eq!(core.next_wake(), Some(next_try));
        core.later.clear();
        let request = step(&mut core).expect("the Build of w1 is due");
        assert_eq!(request.harness, "codex");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_engine_looks_again_by_itself_after_a_state_it_cannot_read() {
        let (root, mut core) = core_with_w1("unreadable-state");
        log_can_be_read(&root, false);
        assert!(step(&mut core).is_none());
        assert!(
            core.next_wake().is_some(),
            "every work stands still until a command of the owner"
        );
        log_can_be_read(&root, true);
        assert!(step(&mut core).is_some());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_engine_looks_again_by_itself_also_when_the_log_is_full() {
        // the test above once more, in a process that cannot write its standard error
        let name = "core::tests::the_engine_looks_again_by_itself_after_a_state_it_cannot_read";
        let ran = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture", name])
            .stderr(File::options().write(true).open("/dev/full").unwrap())
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&ran.stdout);
        assert!(told.contains("test result: ok. 1 passed"), "{told}");
    }

    #[test]
    fn a_spent_request_budget_is_what_a_work_waits_for_at_an_operation_alone() {
        let (root, mut core) = core_with_w1("budget");
        let resets_at = now() + 3600;
        core.budget.spend(resets_at);
        // neither the session nor its order asks the hosting for anything
        let build = step(&mut core).unwrap();
        let running = StatusView::Running {
            step: "Build".into(),
        };
        assert_eq!(w1(&mut core).status, running);
        core.finish(&build, Err("no executor".into()));
        assert_eq!(waits(&mut core).as_deref(), Some("no executor"));

        core.later.clear();
        let build = step(&mut core).unwrap();
        core.record_start(&build, &Learned::default()).unwrap();
        core.finish(&build, Ok(passed()));
        let spent = StatusView::WaitingForBudget {
            step: "wait-for-checks".into(),
            resets_at,
        };
        assert_eq!(w1(&mut core).status, spent);
        // a try that another reason ended waits for the reset too
        let poll = step(&mut core).unwrap();
        core.finish(&poll, Err("no executor".into()));
        assert_eq!(w1(&mut core).status, spent);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_session_before_which_the_hosting_is_asked_for_merges_shows_a_spent_request_budget_too() {
        let (root, mut core) = core_with_w1("budget-merges");
        let repository = |name: &str| contracts::RepositorySetting {
            name: name.into(),
            address: format!("github:owner/{name}"),
            base: "main".into(),
        };
        let mut filed = filing();
        if let Request::FileWork { project, flow, .. } = &mut filed {
            (*project, *flow) = ("library".into(), Some("published".into()));
        }
        for request in [
            Request::AddProject {
                project: "library".into(),
                repositories: vec![repository("api"), repository("web")],
                forbidden: Vec::new(),
            },
            Request::AddFlow {
                project: None,
                text: "flow published\nrounds 1\nsession Build class=standard\noperation open-pull-request\n"
                    .into(),
            },
            filed,
        ] {
            let response = core.handle(request);
            assert!(matches!(response, Response::Ok(_)), "{response:?}");
        }
        core.later.insert("w1".into(), in_an_hour());
        let build = step(&mut core).unwrap();
        core.record_start(&build, &Learned::default()).unwrap();
        core.finish(&build, Ok(passed()));
        let opening = step(&mut core).unwrap();
        let stopped = StepEnd::Stopped {
            reason: StopReason::PullRequestClosed {
                repository: "web".into(),
            },
            pull_requests: vec![RecordedPullRequest {
                repository: "api".into(),
                number: 7,
                url: "https://hosting/pull/7".into(),
                merged: false,
                green: None,
            }],
            pushed: Vec::new(),
        };
        core.finish(&opening, Ok(stopped));
        let back = Request::Back {
            work: "w2".into(),
            to: "Build".into(),
            remark: "Once more.".into(),
            attachments: Vec::new(),
        };
        assert_eq!(core.handle(back), Response::Ok(Reply::Done));

        let resets_at = now() + 3600;
        core.budget.spend(resets_at);
        let build = step(&mut core).unwrap();
        assert!(build.asks_merges);
        let step = || "Build".to_string();
        let spent = StatusView::WaitingForBudget {
            step: step(),
            resets_at,
        };
        assert_eq!(view(&mut core, "w2").status, spent);
        core.record_start(&build, &Learned::default()).unwrap();
        let running = StatusView::Running { step: step() };
        assert_eq!(view(&mut core, "w2").status, running);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_work_whose_order_failed_shows_why_until_its_next_try_is_due() {
        let (root, mut core) = core_with_w1("no-place");
        let request = step(&mut core).unwrap();
        core.finish(&request, Err("no executor".into()));
        core.later.insert("w1".into(), in_an_hour());
        let others = [(); 3].map(|()| {
            core.handle(filing());
            step(&mut core).unwrap()
        });
        assert_eq!(waits(&mut core).as_deref(), Some("no executor"));

        // the next try of w1 is due, and three other works have the places
        core.later.clear();
        assert!(step(&mut core).is_none());
        let status = w1(&mut core).status;
        assert!(
            matches!(status, StatusView::WaitingForPlace { .. }),
            "{status:?}"
        );

        // one of them gives its place back, and the next try of w1 takes it
        let running = StatusView::Running {
            step: "Build".into(),
        };
        let after = Duration::from_secs(3600);
        core.finish(&others[0], Ok(StepEnd::NotYet { after }));
        assert_eq!(w1(&mut core).status, running, "before the hand-out");
        let request = step(&mut core).expect("the step of w1 is due");
        assert_eq!(request.work, "w1");
        assert_eq!(w1(&mut core).status, running, "before the start");

        // that try fails too, once the limit of the harness has cut the session of another work
        core.record_start(&others[1], &Learned::default()).unwrap();
        core.finish(&others[1], Ok(cut(Some(now() + 3600))));
        core.finish(&request, Err("no executor".into()));
        assert_eq!(waits(&mut core).as_deref(), Some("no executor"));
        core.later.clear();
        let status = w1(&mut core).status;
        assert!(
            matches!(status, StatusView::WaitingForLimit { .. }),
            "{status:?}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn works_whose_orders_failed_are_tried_again_together_in_the_order_in_which_they_became_ready()
    {
        let (root, mut core) = core_with_w1("together");
        for _ in 0..4 {
            core.handle(filing());
        }
        for work in ["w1", "w2", "w3", "w4"] {
            let request = step(&mut core).unwrap();
            assert_eq!(request.work, work);
            core.finish(&request, Err("no executor".into()));
            core.later.insert(work.into(), in_an_hour());
        }
        let request = step(&mut core).unwrap();
        let after = Duration::from_secs(3600);
        core.finish(&request, Ok(StepEnd::NotYet { after }));

        // the executor is back, and the wait of w4, which became ready last, is over first
        core.later.insert("w4".into(), Instant::now());
        let mut started = Vec::new();
        while let Some(request) = step(&mut core) {
            started.push(request.work.clone());
        }
        assert_eq!(started, ["w1", "w2", "w3"]);
        // the turn of w5 did not fail, and it comes back at its own time
        assert_eq!(core.later.keys().collect::<Vec<_>>(), ["w5"]);
        fs::remove_dir_all(root).unwrap();
    }

    // the core of an engine with the work w1 at the first step of a flow whose child works run the flow `fix`, on a
    // harness that runs one session at a time
    fn core_with_parent(name: &str) -> (PathBuf, Core) {
        core_that_lists(name, "children")
    }

    // the same, where the child works stand alone or are collected, by the name of the setting
    fn core_that_lists(name: &str, setting: &str) -> (PathBuf, Core) {
        let root = crate::tests::root(name);
        let mut core = started(&root).unwrap();
        for request in [
            Request::AddProject {
                project: "bookshop".into(),
                repositories: vec![contracts::RepositorySetting {
                    name: "api".into(),
                    address: "github:owner/api".into(),
                    base: "main".into(),
                }],
                forbidden: Vec::new(),
            },
            Request::AddFlow {
                project: None,
                text: "flow fix\nrounds 1\nsession Build class=standard\n".into(),
            },
            Request::AddFlow {
                project: None,
                text: format!(
                    "flow audit\nrounds 1\nsession Audit class=strong {setting}=fix\nsession Report class=fast\n"
                ),
            },
            Request::SetHarnessLimit {
                harness: "stand-in".into(),
                limit: NonZeroU32::new(1),
            },
            filing_by("audit"),
        ] {
            let response = core.handle(request);
            assert!(matches!(response, Response::Ok(_)), "{response:?}");
        }
        (root, core)
    }

    fn filing_by(name: &str) -> Request {
        let mut request = filing();
        if let Request::FileWork { flow, .. } = &mut request {
            *flow = Some(name.into());
        }
        request
    }

    // the next step, whose session starts, once the cleanups that come before it are recorded
    fn session(core: &mut Core) -> Option<Box<StepRequest>> {
        loop {
            match task(core)? {
                Task::Step(request) => {
                    core.record_start(&request, &Learned::default()).unwrap();
                    return Some(request);
                }
                Task::CleanUp { work, .. } => core.cleaned(&work, Cleanup::default()),
                Task::RemoveFiles { work, .. } => panic!("{work} left files"),
                Task::Collect(collection) => panic!("{collection:?} came first"),
            }
        }
    }

    // the next task, once the looks are over that come at once, each behind a record for a parent
    fn task(core: &mut Core) -> Option<Task> {
        loop {
            match core.next_task() {
                None if looks_at_once(core) => {}
                task => return task,
            }
        }
    }

    fn looks_at_once(core: &Core) -> bool {
        let at_once = Instant::now() + LET_IN;
        core.next_wake().is_some_and(|wake| wake <= at_once)
    }

    // the end of a session that listed child works with these requests
    fn lists(requests: &[&str]) -> StepEnd {
        let entry = |request: &&str| domain::ListedWork {
            request: request.to_string(),
            repositories: Vec::new(),
        };
        let mut end = passed();
        if let StepEnd::Handed(outcome) = &mut end {
            let children = requests.iter().map(entry).collect();
            outcome.verdict = Verdict::ChildWorks { children };
        }
        end
    }

    fn waits_for_children() -> StatusView {
        StatusView::WaitingForChildren {
            step: "Audit".into(),
        }
    }

    #[test]
    fn child_works_get_the_free_place_in_the_order_of_their_list_and_among_the_works_filed_beside_them()
     {
        let (root, mut core) = core_with_parent("child-places");
        let audit = session(&mut core).unwrap();
        core.handle(filing_by("fix"));
        assert!(session(&mut core).is_none(), "Audit has the one place");
        core.finish(&audit, Ok(lists(&["One.", "Two.", "Three."])));
        let first = session(&mut core).unwrap();
        assert_eq!(first.work, "w2", "it was ready before the list was made");
        assert!(session(&mut core).is_none(), "each entry becomes a work");
        assert_eq!(w1(&mut core).status, waits_for_children());
        core.handle(filing_by("fix"));
        let mut order = vec![first.work.clone()];
        let mut running = first;
        while order.len() < 6 {
            assert_eq!(taken(&mut core), 1);
            assert!(session(&mut core).is_none(), "one place alone");
            let record = core.state().unwrap().record;
            assert!(core.next_task().is_none());
            assert_eq!(core.state().unwrap().record, record, "nothing was owed");
            if order.len() < 5 {
                assert_eq!(w1(&mut core).status, waits_for_children());
            }
            core.finish(&running, Ok(passed()));
            running = session(&mut core).unwrap();
            order.push(running.work.clone());
        }
        // w1 became ready again once w5, the last of its child works, had ended, and w6 was filed before that
        assert_eq!(order, ["w2", "w3", "w4", "w5", "w6", "w1"]);
        assert_eq!(running.step, "Report");
        let state = core.state().unwrap();
        let parents: Vec<_> = state.works.iter().map(|work| work.parent.clone()).collect();
        let of_w1 = Some("w1".to_string());
        let none = None;
        assert_eq!(
            parents,
            [&none, &none, &of_w1, &of_w1, &of_w1, &none].map(Clone::clone)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_end_of_a_parent_and_a_stop_of_the_engine_come_between_two_child_works_of_its_list() {
        let end = Request::End { work: "w1".into() };
        for (name, command) in [("child-end", end), ("child-stop", Request::StopEngine)] {
            let (root, mut core) = core_with_parent(name);
            let audit = session(&mut core).unwrap();
            core.finish(&audit, Ok(lists(&["One.", "Two.", "Three."])));
            assert!(core.next_task().is_none(), "{name}: the core is let go");
            assert!(looks_at_once(&core), "{name}: w2 is ready");
            assert_eq!(core.state().unwrap().works.len(), 2, "{name}");
            let response = core.handle(command);
            assert!(matches!(response, Response::Ok(_)), "{response:?}");
            // the end of w1 is that of w2 too
            assert!(session(&mut core).is_none(), "{name}");
            let works = core.state().unwrap().works.len();
            assert_eq!(works, 2, "{name}: no entry is filed behind it");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn the_end_of_a_parent_stops_every_child_work_and_its_own_cleanup_comes_behind_theirs() {
        let (root, mut core) = core_with_parent("child-ends");
        // the child works of w2, filed behind it, have a consent behind their Build
        let text = "flow fix\nrounds 1\nsession Build class=standard\nconsent Approve back=Build\n";
        core.handle(Request::AddFlow {
            project: None,
            text: text.into(),
        });
        core.handle(Request::End { work: "w1".into() });
        core.handle(filing_by("audit"));
        let stopped = Arc::new(Mutex::new(Vec::new()));
        let told = Arc::clone(&stopped);
        core.stop_session = Arc::new(move |work| told.lock().unwrap().push(work.to_string()));

        let audit = session(&mut core).unwrap();
        assert_eq!(audit.work, "w2");
        let entries = ["One.", "Two.", "Three.", "Four.", "Five."];
        core.finish(&audit, Ok(lists(&entries)));
        // w3 stands at the consent, w4 runs, the order of w5 failed, w6 waits for a place and Five. is no work yet
        let one = session(&mut core).unwrap();
        core.finish(&one, Ok(passed()));
        let limit = |core: &mut Core, limit| {
            let harness = "stand-in".into();
            let limit = NonZeroU32::new(limit);
            core.handle(Request::SetHarnessLimit { harness, limit });
        };
        limit(&mut core, 2);
        let two = session(&mut core).unwrap();
        let three = loop {
            match core.next_task() {
                Some(Task::Step(request)) => break request,
                Some(_) => panic!("nothing has ended"),
                None => {}
            }
        };
        assert_eq!((&*two.work, &*three.work), ("w4", "w5"));
        limit(&mut core, 1);
        core.finish(&three, Err("no executor".into()));
        while core.state().unwrap().works.len() < 6 {
            assert!(core.next_task().is_none());
        }
        assert!(core.waiting.contains_key("w5") && core.later.contains_key("w5"));

        let response = core.handle(Request::End { work: "w2".into() });
        assert!(matches!(response, Response::Ok(_)), "{response:?}");
        assert_eq!(*stopped.lock().unwrap(), ["w2", "w3", "w4", "w5", "w6"]);
        assert!(core.waiting.is_empty() && core.later.is_empty());
        let by_owner = Status::Ended { by_owner: true };
        let works = core.state().unwrap().works;
        assert!(works.iter().all(|work| work.status == by_owner));
        // the cleanups that are due now, each of a work the owner ended
        let due = |core: &mut Core| {
            let mut due = Vec::new();
            while let Some(task) = core.next_task() {
                match task {
                    Task::CleanUp {
                        work, cancelled, ..
                    } => {
                        assert!(cancelled, "{work}");
                        due.push(work);
                    }
                    _ => panic!("no work goes on"),
                }
            }
            due
        };
        assert_eq!(due(&mut core), ["w3", "w5", "w6"], "the session of w4 ends");
        core.finish(&two, Err("the session was stopped".into()));
        assert_eq!(due(&mut core), ["w4"]);
        for work in ["w3", "w4", "w5"] {
            core.cleaned(work, Cleanup::default());
            assert_eq!(due(&mut core), [""; 0], "w6 is not cleaned up yet");
        }
        core.cleaned("w6", Cleanup::default());
        assert_eq!(due(&mut core), ["w2"]);
        core.cleaned("w2", Cleanup::default());
        assert_eq!(due(&mut core), [""; 0]);
        assert_eq!(core.state().unwrap().works.len(), 6, "Five. became no work");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_a_parent_is_owed_and_the_store_refuses_is_recorded_later_and_holds_no_other_work() {
        let (root, mut core) = core_with_parent("child-refused");
        let refuse = |message: &str| {
            let script = format!(
                "grep -q \"{message}\" \"$1\" || exit 0\necho \"refused for a moment\" >&2\nexit 1"
            );
            hook(&root, "commit-msg", &script);
        };
        // the wait of w1 after a look that the store refused, and the number of works there are then
        let refused = |core: &mut Core| {
            assert_eq!(w1(core).status, waits_for_children());
            let wake = core.next_wake().expect("w1 is served again by itself");
            assert!(wake <= Instant::now() + LONGEST_WAIT);
            assert!(core.later.contains_key("w1"));
            core.state().unwrap().works.len()
        };
        let audit = session(&mut core).unwrap();
        core.finish(&audit, Ok(lists(&["One.", "Two."])));
        refuse("file w3");
        let one = session(&mut core).expect("w2 walks beside the refusal");
        assert!(session(&mut core).is_none(), "w3 is refused");
        assert_eq!((one.work.as_str(), refused(&mut core)), ("w2", 2));
        core.finish(&one, Ok(passed()));
        assert!(session(&mut core).is_none(), "w1 is to have w3 still");
        assert_eq!(refused(&mut core), 2);

        refuse("the child works of w1 have ended");
        // the wait is over
        core.later.clear();
        let two = session(&mut core).expect("w3 walks");
        assert_eq!(two.work, "w3");
        assert!(!core.waiting.contains_key("w1"), "a record ends the wait");
        core.finish(&two, Ok(passed()));
        assert!(session(&mut core).is_none());
        assert_eq!(refused(&mut core), 3);

        refuse("nothing");
        core.later.clear();
        let report = session(&mut core).expect("w1 goes on");
        assert_eq!((&*report.work, &*report.step), ("w1", "Report"));
        assert_eq!(core.state().unwrap().works.len(), 3);
        fs::remove_dir_all(root).unwrap();
    }

    // the end of a session with this commit in api
    fn committing(mut end: StepEnd, commit: &str) -> StepEnd {
        if let StepEnd::Handed(outcome) = &mut end {
            outcome.commits = vec![in_api(commit)];
        }
        end
    }

    fn in_api(commit: &str) -> RecordedCommit {
        RecordedCommit {
            repository: "api".into(),
            commit: commit.into(),
        }
    }

    // the core of an engine whose work w1 committed `audit` and listed two collected child works, the first of which, w2,
    // walked to its end and committed `one`
    fn core_that_collects(name: &str) -> (PathBuf, Core) {
        let (root, mut core) = core_that_lists(name, "collected");
        let Some(Task::Step(audit)) = task(&mut core) else {
            panic!("Audit is due");
        };
        let starts = vec![in_api("base")];
        let learned = Learned {
            starts,
            ..Learned::default()
        };
        core.record_start(&audit, &learned).unwrap();
        core.finish(&audit, Ok(committing(lists(&["One.", "Two."]), "audit")));
        let one = session(&mut core).unwrap();
        assert_eq!(one.work, "w2");
        core.finish(&one, Ok(committing(passed(), "one")));
        (root, core)
    }

    // the collection that is handed out next
    fn collection(core: &mut Core) -> Bringing {
        match task(core) {
            Some(Task::Collect(collection)) => collection,
            Some(Task::Step(request)) => panic!("{} of {} came first", request.step, request.work),
            Some(Task::CleanUp { work, .. } | Task::RemoveFiles { work, .. }) => {
                panic!("the cleanup of {work} came first")
            }
            None => panic!("nothing is due"),
        }
    }

    // the work whose cleanup is handed out next, which is recorded
    fn cleanup(core: &mut Core) -> String {
        let Some(Task::CleanUp { work, .. }) = task(core) else {
            panic!("a cleanup is due");
        };
        core.cleaned(&work, Cleanup::default());
        work
    }

    // the child works that w1 collected so far, one for each record of a collection
    fn collected(root: &Path) -> Vec<String> {
        let store = workspace::Store::open(root).unwrap();
        let records = GitStore(store).records().unwrap().into_iter();
        let collected = records.filter_map(|(.., event)| match event {
            domain::Event::ChildCollected { child, .. } => Some(child),
            _ => None,
        });
        collected.collect()
    }

    // the recorded commit of w1 in api
    fn commit_of_w1(core: &Core) -> String {
        core.state().unwrap().work("w1").unwrap().commits["api"].clone()
    }

    #[test]
    fn a_child_work_is_collected_before_the_next_is_filed_and_cleaned_up_only_then() {
        let (root, mut core) = core_that_collects("collected-order");
        let filed_at = |core: &Core, work: &str| core.state().unwrap().work(work).unwrap().filed_at;
        let of_w2 = Bringing {
            work: "w1".into(),
            filed_at: filed_at(&core, "w1"),
            from: "w2".into(),
            from_filed_at: filed_at(&core, "w2"),
            commits: vec![(in_api("one"), Some("audit".into()))],
        };
        assert_eq!(collection(&mut core), of_w2);
        assert!(
            task(&mut core).is_none(),
            "w2 keeps its files, and no next one"
        );
        assert_eq!(taken(&mut core), 0);
        assert_eq!(w1(&mut core).status, waits_for_children());
        // it holds no other work up
        core.handle(filing_by("fix"));
        let beside = session(&mut core).unwrap();
        assert_eq!((beside.work.as_str(), &beside.from_parent), ("w3", &None));
        core.finish(&beside, Ok(committing(passed(), "of its own")));
        assert_eq!(cleanup(&mut core), "w3", "nobody collects a filed work");
        assert_eq!(commit_of_w1(&core), "audit");

        core.collected(&of_w2, Ok(true));
        assert_eq!(commit_of_w1(&core), "one");
        assert_eq!(cleanup(&mut core), "w2");
        let two = session(&mut core).unwrap();
        assert_eq!(two.work, "w4");
        assert_eq!(two.repositories[0].start.as_deref(), Some("one"));
        let of_w1 = Bringing {
            work: "w4".into(),
            filed_at: filed_at(&core, "w4"),
            from: "w1".into(),
            from_filed_at: filed_at(&core, "w1"),
            commits: vec![(in_api("one"), None)],
        };
        assert_eq!(two.from_parent, Some(of_w1));

        // it left api as it found it, so its collection is a record alone
        core.finish(&two, Ok(committing(passed(), "one")));
        assert_eq!(cleanup(&mut core), "w4");
        let report = session(&mut core).unwrap();
        assert_eq!((&*report.work, &*report.step), ("w1", "Report"));
        let api = &report.repositories[0];
        assert_eq!(api.start.as_deref(), Some("base"));
        assert_eq!(api.commit.as_deref(), Some("one"));
        assert_eq!(report.from_parent, None);
        drop(core);
        assert_eq!(collected(&root), ["w2", "w4"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_parent_waits_for_the_executor_at_a_collection_and_asks_again_after_waits_that_double() {
        let (root, mut core) = core_that_collects("collected-waits");
        for seconds in [1, 2, 4, 8, 16, 30, 30] {
            let asked = collection(&mut core);
            assert_eq!(w1(&mut core).status, waits_for_children(), "a try runs");
            let failed = Instant::now();
            core.collected(&asked, Err("no executor".into()));
            assert!(task(&mut core).is_none(), "it is asked again at once");
            assert_eq!(waits(&mut core).as_deref(), Some("no executor"));
            assert_eq!((core.next_wake().unwrap() - failed).as_secs(), seconds);
            // the wait is over
            core.later.clear();
        }
        // the commits came, and the store refuses the record
        let refuse = |message: &str| {
            let script = format!("! grep -q \"{message}\" \"$1\"");
            hook(&root, "commit-msg", &script);
        };
        refuse("collect w2");
        let asked = collection(&mut core);
        core.collected(&asked, Ok(true));
        assert!(task(&mut core).is_none());
        assert!(waits(&mut core).is_some());
        assert_eq!(commit_of_w1(&core), "audit");
        refuse("nothing");
        core.later.clear();
        let asked = collection(&mut core);
        core.collected(&asked, Ok(true));
        assert!(!core.waiting.contains_key("w1"), "a record ends the wait");
        assert_eq!(commit_of_w1(&core), "one");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_collection_that_runs_or_waits_holds_up_no_other_parent() {
        let (root, mut core) = core_that_collects("collected-beside");
        let asked = collection(&mut core);
        core.handle(filing_by("audit"));
        let audit = session(&mut core).unwrap();
        assert_eq!(audit.work, "w3");
        core.finish(&audit, Ok(lists(&["One.", "Two."])));
        let one = session(&mut core).expect("w3 is served while the collection runs");
        assert_eq!(one.work, "w4");
        core.collected(&asked, Err("no executor".into()));
        core.later.insert("w1".into(), in_an_hour());
        core.finish(&one, Ok(passed()));
        let two = session(&mut core).expect("w3 is served while the collection waits");
        assert_eq!(two.work, "w5");
        assert_eq!(commit_of_w1(&core), "audit");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nothing_is_collected_for_a_parent_that_the_owner_ended_meanwhile() {
        for (name, answer) in [
            ("brought", Ok(true)),
            ("lacks", Ok(false)),
            ("given-up", Err("the wait was given up".to_string())),
        ] {
            let (root, mut core) = core_that_collects(&format!("collected-end-{name}"));
            let asked = collection(&mut core);
            core.handle(Request::End { work: "w1".into() });
            assert_eq!(cleanup(&mut core), "w2", "{name}: nobody waits for it");
            assert!(task(&mut core).is_none(), "{name}: w1 has a task");
            let record = core.state().unwrap().record;
            core.collected(&asked, answer);
            assert_eq!(core.state().unwrap().record, record, "{name}");
            assert_eq!(cleanup(&mut core), "w1", "{name}");
            assert!(task(&mut core).is_none(), "{name}");
            assert_eq!(core.next_wake(), None, "{name}");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_child_work_whose_commit_lacks_its_start_is_asked_for_once_and_a_new_list_follows_it() {
        let (root, mut core) = core_that_collects("collected-lacks");
        let asked = collection(&mut core);
        core.collected(&asked, Ok(false));
        let status = w1(&mut core).status;
        let StatusView::Stopped { stop, reason, .. } = &status else {
            panic!("{status:?}");
        };
        assert_eq!(stop, "child-lacks-start");
        let told = "the commit of child work w2 does not contain the commit it started from";
        assert_eq!(reason, told);
        assert_eq!(cleanup(&mut core), "w2");
        assert!(task(&mut core).is_none(), "the entry left becomes no work");
        let back = |to: &str| Request::Back {
            work: "w1".into(),
            to: to.into(),
            remark: "Once more.".into(),
            attachments: Vec::new(),
        };
        let refused = core.handle(back("Report"));
        assert_eq!(code(refused), "no-back");
        assert_eq!(core.handle(back("Audit")), Response::Ok(Reply::Done));

        let audit = session(&mut core).unwrap();
        assert_eq!((audit.step.as_str(), audit.visit), ("Audit", 2));
        core.finish(&audit, Ok(committing(lists(&["Again."]), "audit")));
        let again = session(&mut core).expect("no collection comes first");
        assert_eq!(again.work, "w3");
        assert_eq!(again.repositories[0].start.as_deref(), Some("audit"));
        assert_eq!(commit_of_w1(&core), "audit");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_engine_that_ended_before_the_record_of_a_collection_is_followed_by_one_that_asks_again() {
        let (root, mut core) = core_that_collects("collected-again");
        let asked = collection(&mut core);
        drop(core);
        let mut core = started(&root).unwrap();
        assert_eq!(collection(&mut core), asked);
        core.collected(&asked, Ok(true));
        assert_eq!(cleanup(&mut core), "w2");
        drop(core);
        let mut core = started(&root).unwrap();
        assert_eq!(session(&mut core).unwrap().work, "w3");
        drop(core);
        assert_eq!(collected(&root), ["w2"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn suspended_factory_work_lets_a_parent_collect_file_and_go_on_and_starts_no_step_of_either() {
        let (root, mut core) = core_that_collects("suspended-parent");
        assert_eq!(suspend(&mut core), 0);
        let asked = collection(&mut core);
        core.collected(&asked, Ok(true));
        assert_eq!(commit_of_w1(&core), "one");
        assert_eq!(cleanup(&mut core), "w2");
        assert!(task(&mut core).is_none(), "the session of w3 starts");
        assert_eq!(core.next_wake(), None);
        assert_eq!(view(&mut core, "w3").status, is_suspended("Build"));
        assert_eq!(w1(&mut core).status, waits_for_children());

        assert_eq!(core.handle(Request::Resume), Response::Ok(Reply::Done));
        let two = session(&mut core).unwrap();
        assert_eq!(two.work, "w3");
        assert_eq!(suspend(&mut core), 1, "it finishes its step");
        core.finish(&two, Ok(committing(passed(), "two")));
        let asked = collection(&mut core);
        core.collected(&asked, Ok(true));
        assert_eq!(cleanup(&mut core), "w3");
        assert!(task(&mut core).is_none(), "the next session of w1 starts");
        assert_eq!(w1(&mut core).status, is_suspended("Report"));
        core.handle(Request::Resume);
        let report = session(&mut core).unwrap();
        assert_eq!((&*report.work, &*report.step), ("w1", "Report"));
        assert_eq!(report.start, Start::First);
        drop(core);
        assert_eq!(collected(&root), ["w2", "w3"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_interrupt_ends_the_session_of_a_child_work_and_leaves_a_collection_alone() {
        let (root, mut core) = core_that_collects("interrupted-parent");
        let asked = collection(&mut core);
        core.handle(filing_by("audit"));
        let audit = session(&mut core).unwrap();
        core.finish(&audit, Ok(lists(&["One."])));
        let one = session(&mut core).unwrap();
        assert_eq!(one.work, "w4");
        let interrupted = core.interrupt();
        let [ended] = &interrupted[..] else {
            panic!("{} steps", interrupted.len());
        };
        assert_eq!((&*ended.work, ended.step.as_deref()), ("w4", Some("Build")));
        let end = StepEnd::Unfinished {
            reason: contracts::GIVEN_UP.into(),
            known: true,
            usage: None,
            stop: None,
            cause: None,
        };
        core.finish(&one, Ok(end));
        assert_eq!(view(&mut core, "w3").status, waits_for_children());
        // the rule of a crash holds for the child work
        let again = session(&mut core).unwrap();
        assert_eq!((&*again.work, again.visit), ("w4", 1));
        assert!(matches!(again.start, Start::Fresh { .. }));
        core.collected(&asked, Ok(true));
        assert_eq!(commit_of_w1(&core), "one");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_engine_that_stops_hands_out_no_collection_and_waits_for_the_one_that_runs() {
        for runs in [false, true] {
            let (root, mut core) = core_that_collects(&format!("stopping-parent-{runs}"));
            let asked = runs.then(|| collection(&mut core));
            assert_eq!(stop(&mut core), 0);
            assert!(task(&mut core).is_none(), "the engine starts a task");
            assert_eq!(core.has_ended(), !runs);
            if let Some(asked) = asked {
                core.collected(&asked, Ok(true));
                assert_eq!(commit_of_w1(&core), "one", "what came is recorded");
                assert!(task(&mut core).is_none(), "the engine starts a task");
                assert!(core.has_ended());
            }
            assert_eq!(core.state().unwrap().works.len(), 2);
            // the next engine does what is left, once
            drop(core);
            let mut core = started(&root).unwrap();
            if !runs {
                let asked = collection(&mut core);
                core.collected(&asked, Ok(true));
            }
            assert_eq!(cleanup(&mut core), "w2");
            assert_eq!(session(&mut core).unwrap().work, "w3");
            drop(core);
            assert_eq!(collected(&root), ["w2"]);
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_session_whose_end_the_store_refuses_gets_no_second_start_until_the_end_is_recorded() {
        // three records are tried for a handover, and two for any other end
        for (name, end, refusals) in [
            ("lost", Err("the session was lost".to_string()), 2),
            ("passed", Ok(passed()), 3),
        ] {
            let (root, mut core) = core_with_w1(&format!("refused-end-{name}"));
            let request = step(&mut core).unwrap();
            core.record_start(&request, &Learned::default()).unwrap();
            refuse_records(&root, 2 * refusals);
            core.finish(&request, end.clone());
            for _ in 0..2 {
                assert!(step(&mut core).is_none(), "{name}: w1 was started again");
                let reason = waits(&mut core).expect("w1 waits for the record");
                assert!(reason.contains("refused for a moment"), "{name}: {reason}");
                assert!(core.next_wake().is_some(), "{name}: nothing records it");
                // the wait is over
                core.later.clear();
            }
            let next = step(&mut core).expect("w1 goes on");
            match end {
                Ok(_) => assert_eq!(next.step, "wait-for-checks"),
                Err(interrupted) => assert_eq!(next.start, Start::Fresh { interrupted }),
            }
            assert_eq!(waits(&mut core), None, "{name}");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn the_end_of_a_session_the_owner_ended_is_recorded_later_too_and_before_the_cleanup() {
        // the owner ends the work before its session ends, and while the end of the session waits for its record
        for before in [true, false] {
            let (root, mut core) = core_with_w1(&format!("refused-stopped-{before}"));
            let request = step(&mut core).unwrap();
            core.record_start(&request, &Learned::default()).unwrap();
            let end = || Request::End { work: "w1".into() };
            if before {
                core.handle(end());
            }
            refuse_records(&root, if before { 2 } else { 3 });
            core.finish(&request, Ok(passed()));
            if !before {
                core.handle(end());
            }
            // an end of the work takes the wait away, and the record is made at the next look
            if before {
                assert!(core.next_task().is_none(), "the cleanup came first");
                assert_eq!(w1(&mut core).history.len(), 1);
                core.later.clear();
            }
            assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
            let history = w1(&mut core).history;
            assert!(
                matches!(&history[..], [_, EntryView::Unfinished { .. }]),
                "{history:?}"
            );
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn the_end_of_a_session_is_recorded_as_it_is_once_the_log_can_be_read_again() {
        for ended in [false, true] {
            let (root, mut core) = core_with_w1(&format!("unreadable-end-{ended}"));
            let request = step(&mut core).unwrap();
            core.record_start(&request, &Learned::default()).unwrap();
            if ended {
                core.handle(Request::End { work: "w1".into() });
            }
            stop(&mut core);
            log_can_be_read(&root, false);
            core.finish(&request, Ok(passed()));
            for _ in 0..2 {
                assert!(!core.has_ended(), "ended {ended}: the end of w1 is lost");
                // the next try is due
                core.later.clear();
                assert!(core.next_task().is_none());
            }
            log_can_be_read(&root, true);
            assert_eq!(stop(&mut core), 1, "ended {ended}");
            core.later.clear();
            assert!(core.next_task().is_none());
            assert!(core.has_ended(), "ended {ended}");
            let history = w1(&mut core).history;
            let recorded = match &history[..] {
                [EntryView::Step { .. }] => !ended,
                [_, EntryView::Unfinished { .. }] => ended,
                _ => false,
            };
            assert!(recorded, "ended {ended}: {history:?}");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_preparation_that_fails_while_the_log_cannot_be_read_is_no_session_that_did_not_finish() {
        let (root, mut core) = core_with_w1("unreadable-prepared");
        let request = step(&mut core).unwrap();
        log_can_be_read(&root, false);
        core.finish(&request, Err("no executor answers".into()));
        log_can_be_read(&root, true);
        core.later.clear();
        // the look that finds no session behind the end waits once more
        assert!(step(&mut core).is_none());
        assert_eq!(waits(&mut core).as_deref(), Some("no executor answers"));
        core.later.clear();
        assert_eq!(step(&mut core).unwrap().start, Start::First);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_result_that_a_full_disk_refuses_is_kept_until_it_has_room() {
        // what the system says, and Git as it writes its index
        for (case, told) in [
            "No space left on device (os error 28)",
            "write error. Out of diskspace",
            "unable to write loose object file: Disk quota exceeded",
        ]
        .into_iter()
        .enumerate()
        {
            let (root, mut core) = core_with_w1(&format!("full-disk-{case}"));
            let request = step(&mut core).unwrap();
            core.record_start(&request, &Learned::default()).unwrap();
            // the disk has room for a record with no file, as that of a session that did not finish is
            let script = format!(
                "[ -e .git/full ] || exit 0
git diff --cached --name-only | grep -q report.md || exit 0
echo '{told}' >&2
echo 'fatal: adding files failed' >&2
exit 1"
            );
            hook(&root, "pre-commit", &script);
            fs::write(root.join(".git/full"), "").unwrap();
            core.finish(&request, Ok(passed_with("report.md")));
            for _ in 0..2 {
                assert!(step(&mut core).is_none(), "{told}: w1 was started again");
                let reason = waits(&mut core).expect("w1 waits for the record");
                assert!(reason.contains(told), "{reason}");
                // the wait is over
                core.later.clear();
            }
            fs::remove_file(root.join(".git/full")).unwrap();
            assert_eq!(step(&mut core).unwrap().step, "wait-for-checks", "{told}");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_file_name_that_speaks_of_a_full_disk_keeps_no_result_that_the_store_never_takes() {
        // the second one writes an end of a line as a refusal shows it
        for (case, named) in ["No space left on device", r"No space left on device\u{a}"]
            .into_iter()
            .enumerate()
        {
            let (root, mut core) = core_with_w1(&format!("named-full-disk-{case}"));
            let request = step(&mut core).unwrap();
            core.record_start(&request, &Learned::default()).unwrap();
            // Git refuses each name that NTFS reads as `.git`
            core.finish(&request, Ok(passed_with(&format!("{named}/git~1"))));
            let history = w1(&mut core).history;
            assert!(
                matches!(&history[..], [EntryView::Unfinished { .. }]),
                "{named}: {history:?}"
            );
            stop(&mut core);
            assert!(core.has_ended(), "{named}: the engine never stops");
            fs::remove_dir_all(root).unwrap();
        }
    }

    // suspends factory work and gives the number of sessions that finish their steps
    fn suspend(core: &mut Core) -> u32 {
        match core.handle(Request::Suspend) {
            Response::Ok(Reply::Stopping { sessions }) => sessions,
            other => panic!("{other:?}"),
        }
    }

    fn runs(step: &str) -> StatusView {
        StatusView::Running { step: step.into() }
    }

    fn is_suspended(step: &str) -> StatusView {
        StatusView::Suspended { step: step.into() }
    }

    #[test]
    fn suspended_factory_work_starts_no_step_and_lets_sessions_and_cleanups_run() {
        let (root, mut core) = core_with_w1("suspended");
        for _ in 0..3 {
            core.handle(filing());
        }
        let [running, prepared] = [(); 2].map(|()| step(&mut core).unwrap());
        core.record_start(&running, &Learned::default()).unwrap();
        core.handle(Request::End { work: "w4".into() });

        assert_eq!(suspend(&mut core), 1, "the step of w2 is only prepared");
        assert!(matches!(core.next_task(), Some(Task::CleanUp { work, .. }) if work == "w4"));
        core.cleaned("w4", Cleanup::default());
        assert!(core.next_task().is_none(), "a step starts");
        assert_eq!(w1(&mut core).status, runs("Build"));
        for work in ["w2", "w3"] {
            assert_eq!(view(&mut core, work).status, is_suspended("Build"));
        }

        // the start of the prepared step is refused, which is no failed try and uses no fresh start
        let refused = core
            .record_start(&prepared, &Learned::default())
            .unwrap_err();
        assert_eq!(refused, "factory work is suspended");
        core.finish(&prepared, Err(refused));
        assert!(core.waiting.is_empty() && core.later.is_empty());
        assert!(view(&mut core, "w2").history.is_empty());

        // the session of w1 ends, and the next step waits
        core.finish(&running, Ok(passed()));
        assert_eq!(w1(&mut core).history.len(), 1);
        assert_eq!(suspend(&mut core), 0);

        // nothing is tried by itself, also where the engine starts again
        for _ in 0..2 {
            assert!(core.next_task().is_none(), "a step starts");
            assert_eq!(core.next_wake(), None);
            assert_eq!(w1(&mut core).status, is_suspended("wait-for-checks"));
            drop(core);
            core = started(&root).unwrap();
        }
        assert_eq!(core.handle(Request::Resume), Response::Ok(Reply::Done));
        let next = [(); 3].map(|()| {
            let next = step(&mut core).expect("a work is due");
            assert_eq!(next.start, Start::First);
            next.work
        });
        assert_eq!(next, ["w2", "w3", "w1"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_operation_that_had_a_turn_goes_on_while_factory_work_is_suspended_and_no_other_step_does()
    {
        let (root, mut core) = core_with_w1("suspended-operation");
        for _ in 0..3 {
            core.handle(filing());
        }
        let after = Duration::from_secs(3600);
        let not_yet = || Ok(StepEnd::NotYet { after });
        let builds = [(); 3].map(|()| step(&mut core).unwrap());
        for build in &builds {
            core.record_start(build, &Learned::default()).unwrap();
            core.finish(build, Ok(passed()));
        }
        // the Build of w4 waits for its next refresh, which began nothing
        let refreshed = step(&mut core).unwrap();
        assert_eq!(refreshed.step, "Build");
        core.finish(&refreshed, not_yet());
        // w1 polls, the order of w2 fails, and the store refuses the end of w3
        let [polls, failed, refused] = [(); 3].map(|()| step(&mut core).unwrap());
        let checks = "wait-for-checks";
        // the first turn runs
        assert_eq!(suspend(&mut core), 0);
        assert_eq!(w1(&mut core).status, runs(checks));
        assert_eq!(core.handle(Request::Resume), Response::Ok(Reply::Done));
        core.finish(&polls, not_yet());
        core.finish(&failed, Err("no executor".into()));
        refuse_records(&root, 1);
        core.finish(&refused, Ok(passed()));

        assert_eq!(suspend(&mut core), 0);
        assert_eq!(w1(&mut core).status, runs(checks));
        assert_eq!(view(&mut core, "w2").status, is_suspended(checks));
        assert_eq!(view(&mut core, "w4").status, is_suspended("Build"));
        core.later.clear();
        let mut goes_on = [(); 2].map(|()| step(&mut core).expect("a turn is due").work);
        goes_on.sort();
        assert_eq!(goes_on, ["w1", "w3"]);
        assert!(core.next_task().is_none(), "a step starts");
        // a turn that runs, and one whose order fails after it
        assert_eq!(w1(&mut core).status, runs(checks));
        core.finish(&polls, Err("no executor".into()));
        core.later.clear();
        assert_eq!(step(&mut core).unwrap().work, "w1");

        // the owner sends a work back to an operation that polled before: it is another visit
        core.finish(
            &polls,
            Ok(StepEnd::Stopped {
                reason: StopReason::NoCommitIdentity,
                pull_requests: Vec::new(),
                pushed: Vec::new(),
            }),
        );
        let retried = Request::Retry {
            work: "w1".into(),
            rounds: None,
        };
        assert_eq!(core.handle(retried), Response::Ok(Reply::Done));
        assert_eq!(w1(&mut core).status, is_suspended(checks));

        // after a start of the engine nothing tells that an operation began
        core.finish(&refused, not_yet());
        assert_eq!(view(&mut core, "w3").status, runs(checks));
        drop(core);
        let mut core = started(&root).unwrap();
        assert_eq!(view(&mut core, "w3").status, is_suspended(checks));
        assert!(core.next_task().is_none(), "a step starts");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_suspension_is_told_before_all_that_a_work_waits_for_and_not_before_the_owner_himself() {
        let (root, mut core) = core_with_w1("suspended-first");
        for _ in 0..3 {
            core.handle(filing());
        }
        let [checked, asked] = [(); 2].map(|()| step(&mut core).unwrap());
        for build in [&checked, &asked] {
            core.record_start(build, &Learned::default()).unwrap();
        }
        core.finish(&checked, Ok(passed()));
        let mut question = passed();
        if let StepEnd::Handed(outcome) = &mut question {
            outcome.verdict = Verdict::Question {
                questions: Vec::new(),
            };
        }
        core.finish(&asked, Ok(question));
        core.budget.spend(now() + 3600);
        let [failed, cut] = [(); 2].map(|()| step(&mut core).unwrap());
        core.finish(&failed, Err("no executor".into()));
        core.later.insert("w3".into(), in_an_hour());
        core.record_start(&cut, &Learned::default()).unwrap();
        core.finish(&cut, Ok(caused("log in", Cause::Login)));
        // the spent budget turned the first turn of w1 away, which began nothing
        let turn = step(&mut core).unwrap();
        let after = Duration::from_secs(3600);
        core.finish(&turn, Ok(StepEnd::NotYet { after }));

        let shown = |core: &mut Core| ["w1", "w2", "w3", "w4"].map(|work| view(core, work).status);
        let before = shown(&mut core);
        assert!(
            matches!(
                before,
                [
                    StatusView::WaitingForBudget { .. },
                    StatusView::WaitingAnswer { .. },
                    StatusView::WaitingForExecutor { .. },
                    StatusView::WaitingForHarness { .. },
                ]
            ),
            "{before:?}"
        );
        assert_eq!(suspend(&mut core), 0);
        assert_eq!(
            shown(&mut core),
            [
                is_suspended("wait-for-checks"),
                before[1].clone(),
                is_suspended("Build"),
                is_suspended("Build"),
            ]
        );
        // the hold of the harness is not ended with the suspension
        assert_eq!(core.handle(Request::Resume), Response::Ok(Reply::Done));
        assert_eq!(shown(&mut core), before);

        // a turn with a result began, also where the budget is spent and the store refuses its record
        core.later.remove("w1");
        let turn = step(&mut core).unwrap();
        refuse_records(&root, 1);
        core.finish(&turn, Ok(passed()));
        assert_eq!(suspend(&mut core), 0);
        assert_eq!(w1(&mut core).status, before[0]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_engine_tells_its_state_and_whether_factory_work_is_suspended() {
        let (root, mut core) = core_with_w1("show-engine");
        let told = |core: &mut Core| match core.handle(Request::ShowEngine) {
            Response::Ok(Reply::Status {
                engine: Some(engine),
                executor: None,
                suspended: Some(suspended),
                store_bytes: None,
                last_backup: None,
                findings: Some(findings),
            }) if findings.is_empty() => {
                assert_eq!(engine.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
                (engine.state, suspended)
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(told(&mut core), ("running".into(), false));
        suspend(&mut core);
        assert_eq!(told(&mut core), ("running".into(), true));
        stop(&mut core);
        assert_eq!(told(&mut core), ("stopping".into(), true));
        fs::remove_dir_all(root).unwrap();
    }

    // asks the engine to stop and gives the number of sessions it waits for
    fn stop(core: &mut Core) -> u32 {
        match core.handle(Request::StopEngine) {
            Response::Ok(Reply::Stopping { sessions }) => sessions,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_engine_that_stops_starts_nothing_and_has_ended_once_its_tasks_have() {
        let (root, mut core) = core_with_w1("stopping");
        for _ in 0..3 {
            core.handle(filing());
        }
        let [running, prepared] = [(); 2].map(|()| step(&mut core).unwrap());
        core.record_start(&running, &Learned::default()).unwrap();
        core.handle(Request::End { work: "w4".into() });
        assert!(!core.has_ended());

        // w3 is ready, w4 owes its cleanup, and w2 has no session yet
        assert_eq!(stop(&mut core), 1);
        assert!(core.next_task().is_none(), "the engine starts a task");
        assert_eq!(core.next_wake(), None);
        let refused = core
            .record_start(&prepared, &Learned::default())
            .unwrap_err();
        core.finish(&prepared, Err(refused));
        assert_eq!(waits(&mut core), None);
        assert!(core.next_task().is_none(), "the engine starts a task");
        assert!(!core.has_ended(), "the session of w1 runs");
        core.finish(&running, Ok(passed()));
        assert!(core.next_task().is_none(), "the engine starts a task");
        assert!(core.has_ended());
        assert_eq!(stop(&mut core), 0);

        // the next engine takes each of them up, and the start that was refused is none that failed
        drop(core);
        let mut core = started(&root).unwrap();
        assert!(matches!(core.next_task(), Some(Task::CleanUp { work, .. }) if work == "w4"));
        let next = [(); 3].map(|()| {
            let next = step(&mut core).unwrap();
            (next.work.clone(), next.step.clone(), next.start.clone())
        });
        let of = |work: &str, step: &str| (work.to_string(), step.to_string(), Start::First);
        for expected in [
            of("w1", "wait-for-checks"),
            of("w2", "Build"),
            of("w3", "Build"),
        ] {
            assert!(next.contains(&expected), "{next:?}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_engine_that_cannot_read_its_log_stops_all_the_same_and_counts_the_sessions_it_holds() {
        let (root, mut core) = core_with_w1("stopping-unreadable");
        core.handle(filing());
        let [ended, running] = [(); 2].map(|()| step(&mut core).unwrap());
        for request in [&ended, &running] {
            core.record_start(request, &Learned::default()).unwrap();
        }
        log_can_be_read(&root, false);
        core.finish(&ended, Ok(passed()));
        // the end of the one has no record yet, and the other runs
        assert_eq!(stop(&mut core), 2);
        assert!(core.stops());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_interrupt_confirms_the_end_that_the_executor_reported_and_no_other() {
        const LOST: &str = "the executor stopped during the session";
        let ended = |reason: &str, known, usage, cause| {
            Ok(StepEnd::Unfinished {
                reason: reason.into(),
                known,
                usage,
                stop: None,
                cause,
            })
        };
        let reported = || Some(Usage::default());
        let mut handed = passed();
        if let StepEnd::Handed(outcome) = &mut handed {
            outcome.usage = reported();
        }
        for (name, end, confirmed, told) in [
            (
                "asked",
                ended(contracts::GIVEN_UP, true, reported(), None),
                true,
                "the owner interrupted the session",
            ),
            (
                "refused",
                ended("the handover was refused", true, reported(), None),
                true,
                "the handover was refused",
            ),
            // what ended the session before the interrupt came to it still counts
            ("handed", Ok(handed), true, ""),
            (
                "killed",
                ended("SIGKILL", false, reported(), None),
                true,
                "SIGKILL",
            ),
            (
                "cut",
                ended(
                    "cut",
                    true,
                    reported(),
                    Some(Cause::Limit { resets_at: None }),
                ),
                true,
                "cut",
            ),
            ("lost", ended(LOST, true, None, None), false, LOST),
            (
                "dead",
                Err("the thread of the step died".into()),
                false,
                "the thread of the step died",
            ),
        ] {
            let (root, mut core) = core_with_w1(&format!("interrupt-{name}"));
            let request = step(&mut core).unwrap();
            core.record_start(&request, &Learned::default()).unwrap();
            // two terminals ask, and both learn of the one end
            let [first, second] = [(); 2].map(|()| core.interrupt());
            assert!(core.stop_interrupted(&first), "{name}");
            core.finish(&request, end);
            for interrupted in [first, second] {
                assert!(!core.stop_interrupted(&interrupted), "{name}");
                let [one] = &interrupted[..] else {
                    panic!("{name}: {} steps", interrupted.len());
                };
                assert_eq!(
                    (one.work.as_str(), one.step.as_deref()),
                    ("w1", Some("Build"))
                );
                assert_eq!(one.ended.get(), Some(&confirmed), "{name}");
            }
            let unfinished = match &w1(&mut core).history[0] {
                EntryView::Unfinished { description, .. } => description.clone(),
                _ => String::new(),
            };
            let reason = unfinished.trim_start_matches("a session did not finish: ");
            assert_eq!(reason, told, "{name}");
            assert!(core.interrupt().is_empty(), "{name}: the end is recorded");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn an_interrupted_preparation_starts_no_session_and_its_step_comes_back_at_once() {
        for stops in [false, true] {
            let (root, mut core) = core_with_w1(&format!("interrupt-prepared-{stops}"));
            let request = step(&mut core).unwrap();
            if stops {
                stop(&mut core);
            }
            let [one] = &core.interrupt()[..] else {
                panic!("the preparation is left out");
            };
            assert_eq!(one.step, None);
            // the machine had it prepared in the moment of the interrupt, or lost the connection of its order
            let end = match stops {
                true => Err("the connection to the executor was lost".into()),
                false => core
                    .record_start(&request, &Learned::default())
                    .map(|_| passed()),
            };
            assert!(end.is_err());
            core.finish(&request, end);
            assert!(one.ended.get().is_some(), "the interrupt waits on");
            assert_eq!(waits(&mut core), None);
            assert_eq!(w1(&mut core).history, []);
            match stops {
                true => assert!(core.has_ended()),
                false => assert_eq!(step(&mut core).unwrap().start, Start::First),
            }
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn an_engine_that_stops_waits_for_a_turn_of_an_operation_and_for_a_cleanup_that_run() {
        for cleans_up in [false, true] {
            let (root, mut core) = core_with_w1(&format!("stopping-effect-{cleans_up}"));
            let request = step(&mut core).unwrap();
            core.record_start(&request, &Learned::default()).unwrap();
            core.finish(&request, Ok(passed()));
            if cleans_up {
                core.handle(Request::End { work: "w1".into() });
            }
            let task = core.next_task().unwrap();
            assert_eq!(matches!(task, Task::CleanUp { .. }), cleans_up);
            assert_eq!(stop(&mut core), 0);
            assert!(!core.has_ended(), "the engine ends within an effect");
            match task {
                Task::Step(request) => core.finish(&request, Ok(passed())),
                Task::CleanUp { work, .. } => core.cleaned(&work, Cleanup::default()),
                Task::RemoveFiles { .. } => unreachable!("no files stayed"),
                Task::Collect(_) => unreachable!("no work has a child work"),
            }
            assert!(core.has_ended());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn an_engine_that_stops_waits_for_the_records_that_its_store_refused() {
        let (root, mut core) = core_with_w1("stopping-refused");
        core.handle(filing());
        let request = step(&mut core).unwrap();
        core.record_start(&request, &Learned::default()).unwrap();
        // w2 ended and its cleanup is running
        core.handle(Request::End { work: "w2".into() });
        assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
        refuse_records(&root, 8);
        core.finish(&request, Ok(passed()));
        core.cleaned("w2", Cleanup::default());

        assert_eq!(
            stop(&mut core),
            1,
            "the end of the session of w1 is no record"
        );
        for _ in 0..2 {
            assert!(!core.has_ended(), "a record is owed");
            assert!(core.next_wake().is_some(), "nothing makes it");
            core.later.clear();
            assert!(core.next_task().is_none(), "the engine starts a task");
        }
        assert!(core.has_ended());
        assert_eq!(core.next_wake(), None);
        assert_eq!(w1(&mut core).history.len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_end_the_store_refuses_for_a_moment_is_recorded_as_it_is() {
        let killed = |stop| StepEnd::Unfinished {
            reason: "killed by SIGKILL".into(),
            known: false,
            usage: None,
            stop,
            cause: None,
        };
        // the status of w1 and the start it gets next, once the store refused this many records of the end
        let after = |name: &str, end: Result<StepEnd, String>, refusals: u32| {
            let (root, mut core) = core_with_w1(&format!("moment-{name}-{refusals}"));
            let request = step(&mut core).unwrap();
            core.record_start(&request, &Learned::default()).unwrap();
            refuse_records(&root, refusals);
            core.finish(&request, end);
            let next = match core.next_task() {
                Some(Task::Step(request)) => Some(request.start),
                _ => None,
            };
            let status = w1(&mut core).status;
            fs::remove_dir_all(root).unwrap();
            (status, next)
        };
        for (name, end) in [
            ("passed", Ok(passed())),
            ("failed", Err("the order was refused".into())),
            ("killed", Ok(killed(None))),
            ("question", Ok(killed(Some(StopReason::UnreadableQuestion)))),
        ] {
            assert_eq!(after(name, end.clone(), 1), after(name, end, 0), "{name}");
        }

        // a handover it refuses again is one it cannot take, and an end that stops the work never starts it fresh
        let (_, next) = after("passed", Ok(passed()), 2);
        assert!(
            matches!(&next, Some(Start::Fresh { interrupted }) if interrupted.contains("refused for a moment")),
            "{next:?}"
        );
        assert_eq!(after("killed", Ok(killed(None)), 2).1, None);
    }

    #[test]
    fn a_cleanup_the_store_refuses_to_record_is_recorded_later_and_does_not_run_again() {
        let (root, mut core) = core_with_w1("refused-cleanup");
        core.handle(Request::End { work: "w1".into() });
        assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
        let left = ["the branch factory/main/w1 of api stayed: refused".to_string()];
        refuse_records(&root, 2);
        let cleanup = Cleanup {
            left: left.to_vec(),
            files_stayed: None,
        };
        core.cleaned("w1", cleanup);
        for _ in 0..2 {
            assert!(core.next_task().is_none(), "the cleanup of w1 runs again");
            assert_eq!(w1(&mut core).cleanup_left, [""; 0]);
            assert!(core.next_wake().is_some(), "nothing records it later");
            // the wait is over
            core.later.clear();
        }
        assert!(core.next_task().is_none(), "the cleanup of w1 runs again");
        let shown = w1(&mut core);
        assert!(
            matches!(shown.status, StatusView::Ended { cleaned: true, .. }),
            "{:?}",
            shown.status
        );
        assert_eq!(shown.cleanup_left, left);
        assert_eq!(core.next_wake(), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_files_that_a_cleanup_left_on_the_executor_are_asked_for_again_until_they_are_gone() {
        let (root, mut core) = core_with_w1("files-stayed");
        core.handle(Request::End { work: "w1".into() });
        assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
        let refused = "the branch factory/main/w1 of api stayed: refused";
        let stayed = |reason: &str| {
            format!("the files of the work stayed on the executor, which is asked again: {reason}")
        };
        core.cleaned(
            "w1",
            Cleanup {
                left: vec![refused.into()],
                files_stayed: Some("no executor".into()),
            },
        );
        for _ in 0..2 {
            let shown = w1(&mut core);
            let ended = StatusView::Ended {
                outcome: "cancelled".into(),
                cleaned: true,
            };
            assert_eq!(shown.status, ended, "the end waits for no executor");
            assert_eq!(shown.cleanup_left, [stayed("no executor"), refused.into()]);
            for _ in 0..2 {
                let Some(Task::RemoveFiles { work, filed_at }) = core.next_task() else {
                    panic!("nobody asks for the files");
                };
                assert!(work == "w1" && filed_at > 0);
                assert!(core.next_task().is_none(), "it is asked twice at once");
                core.files_removed("w1", Err("a file cannot be read".into()));
                let last = stayed("a file cannot be read");
                assert_eq!(w1(&mut core).cleanup_left, [last, refused.into()]);
                assert!(core.next_task().is_none(), "it is asked with no wait");
                assert!(core.next_wake().is_some());
                assert_eq!(w1(&mut core).status, ended, "a work that ended waits");
                // the wait is over
                core.later.clear();
            }
            // the next engine knows of them too
            drop(core);
            core = started(&root).unwrap();
        }
        assert!(matches!(core.next_task(), Some(Task::RemoveFiles { .. })));
        // the record is refused for a moment, and the executor finds no files the next time
        refuse_records(&root, 1);
        core.files_removed("w1", Ok(()));
        core.later.clear();
        assert!(matches!(core.next_task(), Some(Task::RemoveFiles { .. })));
        core.files_removed("w1", Ok(()));
        assert_eq!(w1(&mut core).cleanup_left, [refused]);
        assert!(core.next_task().is_none() && core.next_wake().is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_session_the_owner_ended_with_its_work_is_recorded_with_its_usage_and_nothing_comes_of_it()
    {
        let used = || {
            Some(Usage {
                tokens: Some(66_946),
                ..Usage::default()
            })
        };
        let mut handed = passed();
        if let StepEnd::Handed(outcome) = &mut handed {
            outcome.usage = used();
        }
        let killed = StepEnd::Unfinished {
            reason: "SIGKILL".into(),
            known: false,
            usage: used(),
            stop: None,
            cause: None,
        };
        // the end the machine gives, and how many records the store refuses then
        for (name, end, refusals, tokens) in [
            ("handed", Ok(handed), 0, Some(66_946)),
            ("killed", Ok(killed), 1, Some(66_946)),
            ("cut", Ok(cut(Some(now() + 3600))), 0, None),
            ("login", Ok(caused("log in", Cause::Login)), 0, None),
            ("lost", Err("the session was lost".into()), 0, None),
        ] {
            let (root, mut core) = core_with_w1(&format!("ended-{name}"));
            let request = step(&mut core).unwrap();
            core.record_start(&request, &Learned::default()).unwrap();
            core.handle(Request::End { work: "w1".into() });
            refuse_records(&root, refusals);
            core.finish(&request, end);
            let shown = w1(&mut core);
            let [_, EntryView::Unfinished { session, .. }] = &shown.history[..] else {
                panic!("{name}: {:?}", shown.history);
            };
            assert_eq!(session.as_ref().unwrap().tokens, tokens, "{name}");
            assert!(
                matches!(shown.status, StatusView::Ended { .. }),
                "{name}: {:?}",
                shown.status
            );

            // the harness is neither held nor limited, and no other step of w1 runs
            assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
            core.handle(filing());
            let next = step(&mut core).expect("the Build of w2 is due");
            assert_eq!(next.work, "w2", "{name}");
            drop(core);
            assert_eq!(w1(&mut started(&root).unwrap()), shown, "{name}");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_work_the_owner_ends_gets_no_record_of_a_session_that_did_not_run_or_has_not_ended() {
        let (root, mut core) = core_with_w1("ended-no-session");
        core.handle(filing());
        core.handle(filing());
        let [prepared, second, running] = [(); 3].map(|()| step(&mut core).unwrap());
        core.record_start(&second, &Learned::default()).unwrap();
        core.finish(&second, Ok(passed()));
        let poll = step(&mut core).expect("wait-for-checks of w2 is due");
        core.record_start(&running, &Learned::default()).unwrap();
        for work in ["w1", "w2", "w3"] {
            core.handle(Request::End { work: work.into() });
        }
        assert!(
            core.next_task().is_none(),
            "a cleanup starts beside a step of its work"
        );
        let shown = ["w1", "w2", "w3"].map(|work| view(&mut core, work));

        // the start of w1 is refused, the operation of w2 had no session, and the engine goes before that of w3 ends
        let refused = core
            .record_start(&prepared, &Learned::default())
            .unwrap_err();
        core.finish(&prepared, Err(refused));
        core.finish(&poll, Ok(passed()));
        drop(core);
        let mut core = started(&root).unwrap();
        for before in shown {
            assert_eq!(view(&mut core, &before.work), before);
            assert!(matches!(core.next_task(), Some(Task::CleanUp { .. })));
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_operation_whose_end_the_store_refuses_waits_and_is_no_session_that_did_not_finish() {
        let (root, mut core) = core_with_w1("refused-operation");
        let request = step(&mut core).unwrap();
        core.record_start(&request, &Learned::default()).unwrap();
        core.finish(&request, Ok(passed()));
        let request = step(&mut core).expect("wait-for-checks is due");
        refuse_records(&root, 1);
        core.finish(&request, Ok(passed()));
        let history = w1(&mut core).history;
        assert_eq!(history.len(), 1, "more than Build ended: {history:?}");
        let reason = waits(&mut core).expect("w1 waits for the next try");
        assert!(reason.contains("refused for a moment"), "{reason}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_end_git_records_before_it_is_killed_is_recorded_once_and_leaves_no_wait() {
        let (root, mut core) = core_with_w1("killed-git");
        let request = step(&mut core).unwrap();
        core.record_start(&request, &Learned::default()).unwrap();
        // Git is killed as it has made the commit
        hook(&root, "post-commit", "rm \"$0\"; kill -KILL $PPID");
        core.finish(&request, Err("the session was lost".into()));
        assert!(!root.join(".git/hooks/post-commit").exists());
        let history = w1(&mut core).history;
        assert_eq!(history.len(), 1, "one start and more ends: {history:?}");
        assert_eq!(waits(&mut core), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_engine_that_cannot_end_the_sessions_lost_with_it_does_not_start() {
        let (root, mut core) = core_with_w1("lost-session");
        let request = step(&mut core).unwrap();
        core.record_start(&request, &Learned::default()).unwrap();
        drop(core);
        // the store opens and takes no record, as on a disk that is nearly full
        refuse_records(&root, 100);
        let refused = started(&root).map(drop).unwrap_err().to_string();
        assert!(
            refused.starts_with("cannot end the sessions lost with the engine: "),
            "{refused}"
        );

        refuse_records(&root, 0);
        let mut core = started(&root).unwrap();
        let request = step(&mut core).expect("w1 goes on");
        let interrupted = "the engine stopped during the session".to_string();
        assert_eq!(request.start, Start::Fresh { interrupted });
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_project_added_under_a_name_that_is_refused_now_still_takes_a_change() {
        let (root, core) = core_with_w1("old-name");
        let state = core.factory.state().unwrap();
        drop(core);
        let mut data = state.projects["bookshop"].data.clone();
        data.project = "book/shop".into();
        let store = workspace::Store::open(&root).unwrap();
        let added = [domain::Event::ProjectSet(data)];
        store.record(&[], &[], &added, "add project").unwrap();
        drop(store);

        let changed = started(&root).unwrap().handle(Request::SetForbidden {
            project: "book/shop".into(),
            forbidden: vec!["merge".into()],
        });
        assert_eq!(changed, Response::Ok(Reply::Done));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_error_of_the_store_is_told_in_one_line() {
        let error = "git add failed: error: invalid path 'git~1'\nfatal: adding files failed";
        assert_eq!(
            failure(Refusal::Store(error.into())).description,
            "git add failed: error: invalid path 'git~1'\\u{a}fatal: adding files failed"
        );
    }
}
