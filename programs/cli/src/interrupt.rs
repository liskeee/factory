use std::io::{self, BufRead, BufReader, ErrorKind};
use std::mem::MaybeUninit;
use std::os::unix::net::UnixStream;
use std::ptr;
use std::time::Duration;

// SIGINT stays blocked and is taken only here, so Ctrl-C ends the waiting and never the work
pub struct Interrupt(libc::sigset_t);

impl Interrupt {
    pub fn block() -> Interrupt {
        // SAFETY: the set is initialized by sigemptyset before use, and the CLI has one thread
        unsafe {
            let mut set = MaybeUninit::<libc::sigset_t>::uninit();
            libc::sigemptyset(set.as_mut_ptr());
            let mut set = set.assume_init();
            libc::sigaddset(&mut set, libc::SIGINT);
            libc::pthread_sigmask(libc::SIG_BLOCK, &set, ptr::null_mut());
            Interrupt(set)
        }
    }

    pub fn came_within(&self, time: Duration) -> bool {
        let timeout = libc::timespec {
            tv_sec: time.as_secs() as libc::time_t,
            tv_nsec: time.subsec_nanos() as libc::c_long,
        };
        // SAFETY: both pointers are valid for the call, and the signal info is not asked for
        unsafe { libc::sigtimedwait(&self.0, ptr::null_mut(), &timeout) == libc::SIGINT }
    }

    // Waits until a message or the end comes on the connection, and gives false where Ctrl-C came first.
    pub fn until_heard(&self, connection: &mut BufReader<UnixStream>) -> io::Result<bool> {
        let look = Duration::from_millis(20);
        connection.get_ref().set_read_timeout(Some(look))?;
        while let Err(error) = connection.fill_buf()
            // a command that the owner suspends and brings back is interrupted here, and the program is there still
            && matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
        {
            if self.came_within(Duration::ZERO) {
                return Ok(false);
            }
        }
        connection.get_ref().set_read_timeout(None)?;
        Ok(true)
    }
}
