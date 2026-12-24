use std::mem::offset_of;

const LOAD: u32 = libc::BPF_LD | libc::BPF_W | libc::BPF_ABS;
const EQUAL: u32 = libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K;
#[cfg(target_arch = "x86_64")]
const AT_LEAST: u32 = libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K;
const ANSWER: u32 = libc::BPF_RET | libc::BPF_K;

// as linux/audit.h builds the number of an architecture of 64 bits that is little-endian
#[cfg(target_arch = "x86_64")]
const ARCHITECTURE: u32 = 0xC000_0000 | libc::EM_X86_64 as u32;
#[cfg(target_arch = "aarch64")]
const ARCHITECTURE: u32 = 0xC000_0000 | libc::EM_AARCH64 as u32;

// The filter of the system calls of an execution, in the form that bubblewrap takes. It closes two ways past the
// namespaces: the sockets of virtual machines, with which an execution reaches the host and the others without the
// mediator, and the keyrings of the kernel, which are the owner's and outlive the execution. An `io_uring` makes such a
// socket with no call for it, and a call of another architecture has other numbers than those compared here. Each of
// them gets an error, and all else is allowed.
// shortcut: /proc/keys still shows the names of the owner's keys, though not what they hold, since no sandbox inside
// could mount a /proc of its own were it covered; cover it once such a name gives something away
pub(crate) fn system_calls() -> Vec<u8> {
    let refused = |error: i32| libc::SECCOMP_RET_ERRNO | error as u32;
    // an operation, how many of the next ones it skips where its comparison holds and where not, and its value
    [
        (LOAD, 0, 0, offset_of!(libc::seccomp_data, arch) as u32),
        (EQUAL, 1, 0, ARCHITECTURE),
        (ANSWER, 0, 0, refused(libc::EPERM)),
        (LOAD, 0, 0, offset_of!(libc::seccomp_data, nr) as u32),
        // the numbers of x32 begin at this bit; -1 is none of them, a tracer sets it to skip a call
        #[cfg(target_arch = "x86_64")]
        (EQUAL, 2, 0, u32::MAX),
        #[cfg(target_arch = "x86_64")]
        (AT_LEAST, 0, 1, 0x4000_0000),
        #[cfg(target_arch = "x86_64")]
        (ANSWER, 0, 0, refused(libc::EPERM)),
        (EQUAL, 0, 1, libc::SYS_io_uring_setup as u32),
        (ANSWER, 0, 0, refused(libc::EPERM)),
        (EQUAL, 0, 1, libc::SYS_add_key as u32),
        (ANSWER, 0, 0, refused(libc::EPERM)),
        (EQUAL, 0, 1, libc::SYS_request_key as u32),
        (ANSWER, 0, 0, refused(libc::EPERM)),
        (EQUAL, 0, 1, libc::SYS_keyctl as u32),
        (ANSWER, 0, 0, refused(libc::EPERM)),
        (EQUAL, 0, 3, libc::SYS_socket as u32),
        // the low half of the first argument: the kernel takes the family as an int and leaves the rest out
        (LOAD, 0, 0, offset_of!(libc::seccomp_data, args) as u32),
        (EQUAL, 0, 1, libc::AF_VSOCK as u32),
        (ANSWER, 0, 0, refused(libc::EAFNOSUPPORT)),
        (ANSWER, 0, 0, libc::SECCOMP_RET_ALLOW),
    ]
    .into_iter()
    .flat_map(|(operation, holds, fails, value): (u32, u8, u8, u32)| {
        let [code, code_end] = (operation as u16).to_ne_bytes();
        let [a, b, c, d] = value.to_ne_bytes();
        [code, code_end, holds, fails, a, b, c, d]
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::time::Duration;

    use libc::{
        EAFNOSUPPORT, ENOSYS, EPERM, SYS_add_key, SYS_io_uring_setup, SYS_keyctl, SYS_request_key,
        SYS_socket, c_long,
    };

    use crate::{BUBBLEWRAP, Execution, Grant, available, run};

    #[test]
    fn a_call_that_leads_past_the_namespaces_fails_inside_an_execution() {
        if std::env::var_os("FACTORY_TEST_INSIDE").is_none() {
            if !available() {
                eprintln!("skipped: {BUBBLEWRAP} is missing");
                return;
            }
            // this test once more, inside an execution
            let name =
                "filter::tests::a_call_that_leads_past_the_namespaces_fails_inside_an_execution";
            let test = std::env::current_exe().unwrap();
            let execution = Execution {
                program: "/factory/test".into(),
                arguments: vec!["--exact".into(), name.into()],
                grants: vec![Grant::read_only(test, "/factory/test")],
                environment: vec![("FACTORY_TEST_INSIDE".into(), String::new())],
                ..Execution::default()
            };
            let ran = run(&execution, Duration::from_secs(60)).unwrap();
            let told = String::from_utf8_lossy(&ran.stdout);
            assert!(told.contains("test result: ok. 1 passed"), "{told}");
            return;
        }
        let (vsock, stream) = (libc::AF_VSOCK.into(), libc::SOCK_STREAM.into());
        let mut ring = [0u64; 15];
        let ring = ring.as_mut_ptr() as c_long;
        let user = c"user".as_ptr() as c_long;
        // KEY_SPEC_PROCESS_KEYRING, which ends with the process
        let keyring = -2;
        for (call, arguments, error) in [
            (SYS_socket, [vsock, stream, 0, 0, 0], EAFNOSUPPORT),
            // the kernel takes the family as an int, so this is the same one
            (SYS_socket, [vsock | 1 << 32, stream, 0, 0, 0], EAFNOSUPPORT),
            (SYS_io_uring_setup, [1, ring, 0, 0, 0], EPERM),
            (SYS_add_key, [user, user, user, 4, keyring], EPERM),
            (SYS_request_key, [user, user, 0, 0, 0], EPERM),
            // KEYCTL_GET_KEYRING_ID, which makes the keyring where there is none
            (SYS_keyctl, [0, keyring, 1, 0, 0], EPERM),
            // as a program of x32 makes the call
            #[cfg(target_arch = "x86_64")]
            (0x4000_0000 + libc::SYS_getpid, [0; 5], EPERM),
            // no call at all, but what a tracer sets to skip one
            (-1, [0; 5], ENOSYS),
        ] {
            let [a, b, c, d, e] = arguments;
            // SAFETY: what a call reads or writes lives until the end of the test
            let result = unsafe { libc::syscall(call, a, b, c, d, e) };
            let met = io::Error::last_os_error().raw_os_error();
            assert_eq!((result, met), (-1, Some(error)), "the call {call}");
        }
        #[cfg(target_arch = "x86_64")]
        {
            // getpid by its number of 32 bits
            let mut result = 20;
            // SAFETY: the call takes no argument and changes nothing but its result
            unsafe { std::arch::asm!("int 0x80", inout("eax") result) };
            assert_eq!(result, -EPERM, "a call as a program of 32 bits makes it");
        }
    }
}
