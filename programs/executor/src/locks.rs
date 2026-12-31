use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::Duration;

// how often an order that waits for a place looks whether it is given up
const LOOK: Duration = Duration::from_millis(20);

// The lock of a place in the state directory that one order at a time enters: the directory of a work, and what the
// works of this machine share, such as a mirror or the installs of the toolchains. An order takes that of its work
// first, and an order of two works that of the lower number before the other. One executor owns the state
// (`executor.lock`), so a mutex for each place in its memory is enough, and each stays for the life of the executor.
pub fn lock(place: &Path) -> MutexGuard<'static, ()> {
    of(place)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// The same for an order that may be given up, which then gets nothing and waits no longer.
pub fn lock_unless(place: &Path, given_up: impl Fn() -> bool) -> Option<MutexGuard<'static, ()>> {
    let lock = of(place);
    while !given_up() {
        match lock.try_lock() {
            Ok(held) => return Some(held),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => thread::sleep(LOOK),
        }
    }
    None
}

fn of(place: &Path) -> &'static Mutex<()> {
    static LOCKS: Mutex<BTreeMap<PathBuf, &Mutex<()>>> = Mutex::new(BTreeMap::new());
    // the table is free again before anyone waits for the place
    LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .entry(place.to_path_buf())
        .or_insert_with(|| Box::leak(Box::default()))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    use super::*;

    #[test]
    fn two_threads_never_hold_the_lock_of_one_place_together() {
        static INSIDE: AtomicBool = AtomicBool::new(false);
        let threads: Vec<_> = (0..4)
            .map(|_| {
                thread::spawn(|| {
                    for _ in 0..200 {
                        let _held = lock(Path::new("/state/mirrors/one"));
                        assert!(!INSIDE.swap(true, Ordering::SeqCst), "held twice at once");
                        thread::yield_now();
                        INSIDE.store(false, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
    }

    #[test]
    fn the_locks_of_two_places_are_held_together_also_while_a_thread_waits_for_one_of_them() {
        let held = lock(Path::new("/state/mirrors/held"));
        let (says, heard) = mpsc::channel();
        let waiting = says.clone();
        let waiter = thread::spawn(move || {
            waiting.send("waits").unwrap();
            let _held = lock(Path::new("/state/mirrors/held"));
            waiting.send("entered").unwrap();
        });
        assert_eq!(heard.recv(), Ok("waits"));
        assert!(heard.recv_timeout(Duration::from_millis(100)).is_err());
        let other = thread::spawn(move || {
            let _other = lock(Path::new("/state/mirrors/other"));
            says.send("other").unwrap();
        });
        assert_eq!(heard.recv_timeout(Duration::from_secs(10)), Ok("other"));
        drop(held);
        assert_eq!(heard.recv_timeout(Duration::from_secs(10)), Ok("entered"));
        waiter.join().unwrap();
        other.join().unwrap();
    }
}
