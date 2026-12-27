use std::fs::{File, TryLockError};
use std::io::{self, Read};
use std::mem::MaybeUninit;
use std::os::fd::IntoRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::ptr;
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

// the pipe through which the handler of the end signal tells the program, and `ASKED` once it has told it
static TELLS: AtomicI32 = AtomicI32::new(-1);
const ASKED: i32 = -2;

// From here on SIGTERM asks this program to stop and does not end it. Gives the wait for the first one; those after it
// change nothing. A mask would do the same with no handler, but every program this one starts would inherit it and
// outlive its own SIGTERM, while a handler falls as another program starts.
pub fn end_signal() -> io::Result<impl FnOnce() + Send> {
    let (mut told, tells) = io::pipe()?;
    TELLS.store(tells.into_raw_fd(), Ordering::SeqCst);
    // SAFETY: zeroes are an action with no flag and an empty mask, and `tell` has the form of a handler with no
    // SA_SIGINFO
    let set = unsafe {
        let mut action: libc::sigaction = MaybeUninit::zeroed().assume_init();
        action.sa_sigaction = tell as extern "C" fn(libc::c_int) as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGTERM, &action, ptr::null_mut())
    };
    if set != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(move || {
        let _ = told.read_exact(&mut [0]);
    })
}

// whether the signal of `end_signal` has come, also where nobody has waited for it yet
pub fn end_asked() -> bool {
    TELLS.load(Ordering::SeqCst) == ASKED
}

extern "C" fn tell(_: libc::c_int) {
    let tells = TELLS.swap(ASKED, Ordering::SeqCst);
    if tells < 0 {
        return;
    }
    // SAFETY: a handler may call `write`, and the thread it interrupts finds its `errno` as it was
    unsafe {
        let errno = libc::__errno_location();
        let before = *errno;
        libc::write(tells, [0_u8].as_ptr().cast(), 1);
        *errno = before;
    }
}

// Tries for up to a second to take the lock that a program holds for as long as it runs, and gives whether it is taken:
// one that ends holds its lock a moment longer.
pub fn take_lock(lock: &File) -> io::Result<bool> {
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(true),
            Err(TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(1) => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Error(error)) => return Err(error),
        }
    }
}

// Refuses the start of a program whose file an installation replaced meanwhile. It is asked behind the lock of the
// program, which the installation holds until the new file is in its place.
pub fn refuse_replaced() -> io::Result<()> {
    // for a file that is gone the system names a path that does not exist
    if std::env::current_exe()?.try_exists()? {
        return Ok(());
    }
    Err(io::Error::other(
        "its file was replaced while it started: start it again",
    ))
}

// Serves each connection of the listener on a thread of its own, for as long as the program runs. `failed` tells of a
// connection that was not served to its end, which is closed.
pub fn serve_each(
    listener: &UnixListener,
    serve: impl Fn(UnixStream) -> io::Result<()> + Clone + Send + 'static,
    failed: impl Fn(&io::Error) + Copy + Send + 'static,
) -> ! {
    let mut taken = true;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                taken = true;
                let serve = serve.clone();
                // `thread::spawn` would panic where the system refuses a thread, and end this one for every client
                let served = thread::Builder::new().spawn(move || {
                    if let Err(error) = serve(stream) {
                        failed(&error);
                    }
                });
                if let Err(error) = served {
                    failed(&error);
                }
            }
            // one that may open no more files is told so at once and again, until some of its connections have ended
            Err(error) => {
                if taken {
                    failed(&error);
                }
                taken = false;
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}
