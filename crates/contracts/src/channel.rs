use std::fmt;
use std::fs::{self, DirBuilder, File, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::mem;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use rustix::process::{Pid, PidfdFlags, Signal};
use serde::{Deserialize, Serialize};

use crate::messages::SentContent;
use crate::schema::{Contract, LISTED, Message, fits, problem, shown};
use crate::{
    CLIENT, ConnectionRefusal, Failure, FieldProblem, Greeting, Hello, MACHINE, Order, Request,
    SelectedVersion, SentRequest, SpokenRange, Welcome, escaped, no_new_work,
};

pub const MESSAGE_LIMIT: u64 = 1 << 30;

// How long a program that asks waits for its peer to take the connection and greet it. A healthy one does so at once,
// since a greeting waits for nothing that a command or a session holds. Nothing else on a channel has a limit.
const GREETING_LIMIT: Duration = Duration::from_secs(10);

// what the system says of a socket that no program serves: there is none, or it refuses the connection
const UNSERVED: [io::ErrorKind; 2] = [io::ErrorKind::NotFound, io::ErrorKind::ConnectionRefused];

// how long `gh` has for its answer, as in the readiness check of the executor
const LOGIN_LIMIT: Duration = Duration::from_secs(60);

// the two halves of an open connection
type Connection = (BufReader<UnixStream>, UnixStream);

#[derive(Debug)]
pub enum ChannelError {
    Io(io::Error),
    Closed,
    TooLarge,
    Faults(Vec<FieldProblem>),
}

impl fmt::Display for ChannelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChannelError::Io(error) => write!(f, "{error}"),
            ChannelError::Closed => write!(f, "the peer closed the channel"),
            ChannelError::TooLarge => write!(f, "a message is larger than {MESSAGE_LIMIT} bytes"),
            ChannelError::Faults(faults) => {
                let told = faults.iter().map(|fault| match &fault.field {
                    Some(field) => format!("`{field}`: {}", fault.description),
                    None => fault.description.clone(),
                });
                let told: Vec<_> = told.collect();
                write!(f, "invalid message: {}", told.join("; "))
            }
        }
    }
}

impl From<io::Error> for ChannelError {
    fn from(error: io::Error) -> ChannelError {
        ChannelError::Io(error)
    }
}

// The token of the hosting login that `gh` keeps on this machine, asked at every use and kept nowhere. The executor
// starts `gh` itself, under its launch guard, and gives the answer to `login_token`.
pub fn hosting_token(host: &str) -> Result<String, String> {
    let mut gh = Command::new("gh");
    gh.args(["auth", "token", "--hostname", host]);
    login_token(output_within(LOGIN_LIMIT, &mut gh))
}

// Runs a program to its end, or ends it by force where it runs past the limit.
pub(crate) fn output_within(limit: Duration, command: &mut Command) -> io::Result<Output> {
    // the thread that waits for the program is there before it, so that none is left with nobody to wait for its end
    let (gives, given) = mpsc::channel::<Child>();
    let (says, heard) = mpsc::channel();
    thread::Builder::new().spawn(move || {
        if let Ok(child) = given.recv() {
            let _ = says.send(child.wait_with_output());
        }
    })?;
    let command = command.stdin(Stdio::null());
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let program = rustix::process::pidfd_open(Pid::from_child(&child), PidfdFlags::empty());
    if program.is_err() {
        let _ = child.kill();
    }
    let _ = gives.send(child);
    let program = program?;
    heard.recv_timeout(limit).unwrap_or_else(|_| {
        // it may have ended in this moment, which is all the signal is for
        let _ = rustix::process::pidfd_send_signal(&program, Signal::KILL);
        let told = format!("no answer within {} s", limit.as_secs());
        Err(io::Error::new(io::ErrorKind::TimedOut, told))
    })
}

// The token in the answer of `gh auth token`.
pub fn login_token(output: io::Result<Output>) -> Result<String, String> {
    let cause = match output {
        Err(error) if error.kind() == io::ErrorKind::TimedOut => format!("`gh` gave {error}"),
        Err(error) => format!("`gh` cannot be started: {error}"),
        Ok(output) if !output.status.success() => format!(
            "`gh auth token` said: {}",
            crate::escaped(String::from_utf8_lossy(&output.stderr).trim())
        ),
        Ok(output) => {
            let token = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let plain = token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
            if !token.is_empty() && plain {
                return Ok(token);
            }
            "`gh auth token` gave no token of letters, digits and underscores".into()
        }
    };
    Err(format!(
        "the hosting login of `gh` on this machine does not work: {cause}"
    ))
}

// Publishes the socket of a program that is ready. It comes to its path whole, once it listens, and stays there after
// the end of its program, so that none deletes the socket of the one after it. A socket on which nobody takes a
// connection is replaced, and one that is served is left to its process, also where that one hangs.
pub fn bind_private(channel: &Path) -> io::Result<UnixListener> {
    bind_within(GREETING_LIMIT, channel)
}

fn bind_within(limit: Duration, channel: &Path) -> io::Result<UnixListener> {
    let directory = channel
        .parent()
        .ok_or_else(|| io::Error::other("the channel has no directory"))?;
    let made = DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(directory);
    // the check tells what else stands there
    if let Err(error) = made
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    verify_directory(directory)?;
    // Of two programs that start at once, the second looks once the first has its socket at the path. The first may need
    // the whole limit for its own look, so one that hangs in its start is given up after twice as long.
    let turn = File::open(directory)?;
    let given_up = Instant::now() + 2 * limit;
    while let Err(error) = turn.try_lock() {
        let TryLockError::WouldBlock = error else {
            return Err(error.into());
        };
        if Instant::now() > given_up {
            let (path, seconds) = (directory.display(), 2 * limit.as_secs());
            return Err(io::Error::other(format!(
                "another program that starts has held the channel directory {path} for {seconds} s"
            )));
        }
        thread::sleep(Duration::from_millis(1));
    }
    let path = channel.display();
    match reach(channel, limit) {
        Err(error) if UNSERVED.contains(&error.kind()) => {}
        Err(error) => {
            let told = format!("cannot tell whether a process serves {path}: {error}");
            return Err(io::Error::other(told));
        }
        Ok(served) => {
            let process = verify_peer(&served)?;
            let told = format!("process {process} already serves {path}");
            return Err(io::Error::other(told));
        }
    }
    let draft = channel.with_extension("new");
    if let Err(error) = fs::remove_file(&draft)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }
    let listener = UnixListener::bind(&draft)?;
    fs::rename(&draft, channel)?;
    Ok(listener)
}

// The process that serves the channel, if one does, whatever version its program has.
pub fn serving_process(channel: &Path) -> io::Result<Option<i32>> {
    match reach(channel, GREETING_LIMIT) {
        Err(error) if UNSERVED.contains(&error.kind()) => Ok(None),
        served => Ok(Some(verify_peer(&served?)?.as_raw_pid())),
    }
}

// Whether no program serves the channel. One that hangs does.
pub fn unserved(channel: &Path) -> bool {
    reach(channel, GREETING_LIMIT).is_err_and(|error| UNSERVED.contains(&error.kind()))
}

// The same for the program that gave no answer to what was asked at this time. One that ends in this moment closes the
// connection with no reply, and the socket on which it listens a moment later. One that hangs has used up the second
// already.
pub fn gone(channel: &Path, asked: Instant) -> bool {
    loop {
        if unserved(channel) {
            return true;
        }
        if asked.elapsed() > Duration::from_secs(1) {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

// Opens a connection to the `engine` or the `executor` that serves the channel, or tells why there is none. The peer has
// got the hello alone, so nothing was asked of it yet.
pub fn connect(
    channel: &Path,
    peer: &str,
    contract: &Contract,
    own: &Hello,
) -> Result<Connection, Failure> {
    let opened = connect_within(GREETING_LIMIT, channel, peer, contract, own);
    opened.map(|(connection, _)| connection)
}

// The same for new work, which an executor that drains or that the owner stopped refuses as it welcomes the engine.
pub fn connect_for_work(
    channel: &Path,
    peer: &str,
    contract: &Contract,
    own: &Hello,
) -> Result<Connection, Failure> {
    match connect_within(GREETING_LIMIT, channel, peer, contract, own)? {
        (connection, None) => Ok(connection),
        (_, Some(code)) => Err(no_new_work(&code)),
    }
}

// The version of the `engine` or the `executor` that serves the channel, also of one that this program cannot talk to
// because of it.
pub fn peer_version(
    channel: &Path,
    peer: &str,
    contract: &Contract,
    own: &Hello,
) -> Option<String> {
    let (greeting, _) = first_answer(GREETING_LIMIT, channel, peer, contract, own).ok()?;
    let (component, version) = match greeting {
        Greeting::Welcome(welcome) => (welcome.component, welcome.version),
        Greeting::Refused(refusal) => (refusal.component, refusal.version),
    };
    (component == format!("factory-{peer}")).then(|| escaped(&version))
}

// what the program that serves the channel answers to the hello, whether it takes the connection or not
fn first_answer(
    limit: Duration,
    channel: &Path,
    peer: &str,
    contract: &Contract,
    own: &Hello,
) -> Result<(Greeting, Connection), Failure> {
    let foreign = |error: io::Error| failed("foreign-peer", false, error.to_string());
    let unreachable = |told| failed(&format!("{peer}-unreachable"), true, told);
    let served = format!("{peer} at {}", channel.display());
    let seconds = limit.as_secs();
    // what the system says of the directory, as where it is not there, it says of the socket too
    if let Some(Err(error)) = channel.parent().map(verify_directory)
        && error.raw_os_error().is_none()
    {
        return Err(foreign(error));
    }
    let stream = reach(channel, limit).map_err(|error| {
        unreachable(match error.kind() {
            io::ErrorKind::WouldBlock => {
                format!("the {served} does not answer: it took no connection within {seconds} s")
            }
            _ => format!("no {served}: {error}"),
        })
    })?;
    let process = verify_peer(&stream).map_err(foreign)?;
    let (greeting, reader) =
        greeted(&stream, limit, contract, own).map_err(|error| match error {
            ChannelError::Io(error) if error.kind() == io::ErrorKind::WouldBlock => {
                unreachable(format!(
                    "the {served} does not answer: process {process} gave no greeting within {seconds} s"
                ))
            }
            ChannelError::Io(_) | ChannelError::Closed => {
                unreachable(format!("the {served} gave no greeting: {error}"))
            }
            error => {
                let told = format!(
                    "the {served} gave a greeting that cannot be read, {}: {error}",
                    asked(own)
                );
                Failure {
                    problems: faults(error),
                    ..failed("protocol-incompatible", true, told)
                }
            }
        })?;
    Ok((greeting, (reader, stream)))
}

// Gives beside the connection the code with which the peer takes no new work.
fn connect_within(
    limit: Duration,
    channel: &Path,
    peer: &str,
    contract: &Contract,
    own: &Hello,
) -> Result<(Connection, Option<String>), Failure> {
    let (greeting, connection) = first_answer(limit, channel, peer, contract, own)?;
    let welcome = match greeting {
        Greeting::Welcome(welcome) => welcome,
        Greeting::Refused(refusal) => {
            return Err(Failure {
                code: refusal.code,
                description: refusal.description,
                retry_safe: refusal.retry_safe,
                problems: refusal.problems,
            });
        }
    };
    verify_component(
        own,
        &format!("factory-{peer}"),
        &welcome.component,
        &welcome.version,
        &welcome.requires,
    )?;
    let SelectedVersion { major, minor } = welcome.protocol;
    let range = &own.protocol;
    if major != range.major || !(range.min..=range.max).contains(&minor) {
        let (name, asked) = (contract.name, asked(own));
        let channel = channel.display();
        let told = format!("the {peer} at {channel} chose the {name} {major}.{minor}, {asked}");
        return Err(failed("protocol-incompatible", true, told));
    }
    Ok((connection, welcome.refuses_work))
}

fn greeted(
    mut stream: &UnixStream,
    limit: Duration,
    contract: &Contract,
    own: &Hello,
) -> Result<(Greeting, BufReader<UnixStream>), ChannelError> {
    stream.set_read_timeout(Some(limit))?;
    write_message(&mut stream, own)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let greeting = receive_message(contract, &mut reader)?;
    // from here on the peer has all the time it needs, as for a session
    stream.set_read_timeout(None)?;
    stream.set_write_timeout(None)?;
    Ok((greeting, reader))
}

// Opens a connection that the component `peer` asked for, and greets it with what this program says of itself and the
// version both speak. Any other peer is refused in words, and there is no connection.
pub fn greet(
    stream: UnixStream,
    peer: &str,
    contract: &Contract,
    own: &Hello,
) -> io::Result<Option<Connection>> {
    greet_up_to(MESSAGE_LIMIT, stream, peer, contract, own, || None)
}

// The same with the code for which this program takes no new work, if there is one. It is asked for as the peer is
// about to be welcomed.
pub fn greet_for_work(
    stream: UnixStream,
    peer: &str,
    contract: &Contract,
    own: &Hello,
    refuses_work: impl FnOnce() -> Option<String>,
) -> io::Result<Option<Connection>> {
    greet_up_to(MESSAGE_LIMIT, stream, peer, contract, own, refuses_work)
}

fn greet_up_to(
    limit: u64,
    stream: UnixStream,
    peer: &str,
    contract: &Contract,
    own: &Hello,
    refuses_work: impl FnOnce() -> Option<String>,
) -> io::Result<Option<Connection>> {
    // a connection that was accepted has the name its program bound, which lies in the channel directory
    if let Some(directory) = stream.local_addr()?.as_pathname().and_then(Path::parent) {
        verify_directory(directory)?;
    }
    verify_peer(&stream)?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let speaks = format!(
        "{} {} speaks the {} {}",
        own.component, own.version, contract.name, own.protocol
    );
    let selected = match receive_up_to::<Hello>(limit, contract, &mut reader) {
        Err(error @ (ChannelError::Io(_) | ChannelError::Closed)) => {
            return Err(io::Error::other(error.to_string()));
        }
        Err(error) => {
            let told = format!("{speaks} and cannot read the hello of its peer: {error}");
            let code = match error {
                ChannelError::TooLarge => contract.too_large,
                _ => "protocol-incompatible",
            };
            Err(Failure {
                problems: faults(error),
                ..failed(code, true, told)
            })
        }
        Ok(hello) => {
            let (component, version) = (&hello.component, &hello.version);
            verify_component(own, peer, component, version, &hello.requires).and_then(|()| {
                let told = || format!("{speaks}, {}", asked(&hello));
                let selected = own.protocol.select(&hello.protocol);
                selected.ok_or_else(|| failed("protocol-incompatible", true, told()))
            })
        }
    };
    let (component, version) = (own.component.clone(), own.version.clone());
    match selected {
        Ok(protocol) => {
            let welcome = Welcome {
                component,
                version,
                requires: own.requires.clone(),
                protocol,
                capabilities: own.capabilities.clone(),
                refuses_work: refuses_work(),
            };
            write_message(&mut writer, &Greeting::Welcome(welcome))?;
            Ok(Some((reader, writer)))
        }
        Err(failure) => {
            let refusal = ConnectionRefusal {
                code: failure.code,
                description: failure.description,
                retry_safe: failure.retry_safe,
                problems: failure.problems,
                component,
                version,
                protocol: SpokenRange {
                    major: own.protocol.major,
                    min: own.protocol.min,
                    max: own.protocol.max,
                },
            };
            write_message(&mut writer, &Greeting::Refused(refusal))?;
            Ok(None)
        }
    }
}

fn failed(code: &str, retry_safe: bool, description: String) -> Failure {
    Failure {
        code: code.into(),
        description,
        retry_safe,
        problems: Vec::new(),
    }
}

fn faults(error: ChannelError) -> Vec<FieldProblem> {
    match error {
        ChannelError::Faults(faults) => faults,
        _ => Vec::new(),
    }
}

// The hello of a peer comes here once its component and its version passed, so neither has a control character.
fn asked(hello: &Hello) -> String {
    format!(
        "{} {} asked for {}",
        hello.component, hello.version, hello.protocol
    )
}

// Whether the peer is the component that belongs at the other end, in a version that each of the two works with.
fn verify_component(
    own: &Hello,
    expected: &str,
    component: &str,
    version: &str,
    requires: &str,
) -> Result<(), Failure> {
    let (component, version) = (escaped(component), escaped(version));
    if component != expected {
        let told = format!("the peer on the local channel is {component} and not {expected}");
        return Err(failed("foreign-peer", false, told));
    }
    let works = if !fits(&version, &own.requires) {
        format!(
            "{} {} works with {component} {} and not with {version}",
            own.component, own.version, own.requires
        )
    } else if !fits(&own.version, requires) {
        format!(
            "{component} {version} works with {} {} and not with {}",
            own.component,
            escaped(requires),
            own.version
        )
    } else {
        return Ok(());
    };
    Err(failed("protocol-incompatible", true, works))
}

// Connects within a limit. The standard library has none for it, and waits for good on a program that hangs once the
// queue of its socket is full.
fn reach(channel: &Path, limit: Duration) -> io::Result<UnixStream> {
    let (family, stream) = (AddressFamily::UNIX, SocketType::STREAM);
    let socket = rustix::net::socket_with(family, stream, SocketFlags::CLOEXEC, None)?;
    let stream = UnixStream::from(socket);
    stream.set_write_timeout(Some(limit))?;
    rustix::net::connect(&stream, &SocketAddrUnix::new(channel)?)?;
    Ok(stream)
}

// a channel is as private as the directory that holds it
fn verify_directory(directory: &Path) -> io::Result<()> {
    let found = fs::symlink_metadata(directory)?;
    let (user, own) = (found.uid(), rustix::process::getuid().as_raw());
    let mode = found.mode() & 0o7777;
    let fault = if found.is_symlink() {
        "is a link and no directory".into()
    } else if !found.is_dir() {
        "is no directory".into()
    } else if user != own {
        format!("belongs to user {user} and not to user {own}")
    } else if mode & 0o077 != 0 {
        format!("is open to other users: its mode is {mode:04o} and not 0700")
    } else {
        return Ok(());
    };
    let told = format!("the channel directory {} {fault}", directory.display());
    Err(io::Error::new(io::ErrorKind::PermissionDenied, told))
}

// gives the process at the other end where it runs as this user
fn verify_peer(stream: &UnixStream) -> io::Result<Pid> {
    let peer = rustix::net::sockopt::socket_peercred(stream)?;
    refuse_another_user(peer.uid.as_raw(), rustix::process::getuid().as_raw())?;
    Ok(peer.pid)
}

fn refuse_another_user(peer: u32, own: u32) -> io::Result<()> {
    if peer == own {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("the peer on the local channel runs as user {peer}, not as user {own}"),
        ))
    }
}

// Writes a line of the log of a program, which is its standard error. A line that cannot be written, as on a full disk
// or a closed terminal, is dropped: `eprintln` would panic there and end the thread, and with it the step, the order or
// the client it serves.
pub fn log(line: &str) {
    let _ = writeln!(io::stderr(), "{line}");
}

pub fn write_message(writer: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    write_up_to(MESSAGE_LIMIT, writer, message)
}

// A line past the limit is `FileTooLarge`, and no byte of it is written.
fn write_up_to(limit: u64, writer: &mut impl Write, message: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    if line.len() as u64 > limit {
        let told = ChannelError::TooLarge.to_string();
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, told));
    }
    writer.write_all(&line)?;
    writer.flush()
}

// Sends a message, and after it the content of each of its files on a line of its own, in the order of its lists.
pub fn send_message(writer: &mut impl Write, message: impl Message) -> io::Result<()> {
    send_up_to(MESSAGE_LIMIT, writer, message)
}

fn send_up_to(limit: u64, writer: &mut impl Write, mut message: impl Message) -> io::Result<()> {
    write_up_to(limit, writer, &message)?;
    for file in message.files().into_iter().flat_map(|(_, files)| files) {
        let content = mem::take(&mut file.content);
        write_up_to(limit, writer, &SentContent { content })
            .map_err(|error| io::Error::new(error.kind(), of_content(&file.path, &error)))?;
    }
    Ok(())
}

// Writes what the digest of a command runs over, before its precondition: the lines of the request as they cross, but
// without what stands around it and with sorted keys.
pub fn write_lines(writer: &mut impl Write, sent: &mut SentRequest) -> io::Result<()> {
    write_message(writer, &serde_json::to_value(&sent.request)?)?;
    let files = sent.files().into_iter().flat_map(|(_, files)| files);
    for file in files {
        let content = mem::take(&mut file.content);
        let line = SentContent { content };
        write_message(writer, &line)?;
        file.content = line.content;
    }
    Ok(())
}

fn of_content(path: &str, told: &dyn fmt::Display) -> String {
    format!("the content of `{}`: {told}", shown(path))
}

// Receives a request with the contents of its files, or tells why it cannot be read, in the refusal for its sender.
pub fn receive_request(reader: &mut impl BufRead) -> Result<SentRequest, Failure> {
    let received = receive_message(&CLIENT, reader).and_then(|sent| {
        let faults = misfits(&sent);
        faults
            .is_empty()
            .then_some(sent)
            .ok_or(ChannelError::Faults(faults))
    });
    received.map_err(|error| unread(&CLIENT, error))
}

// What is wrong with the identity and the time of a request that keeps to its document, which can neither ask for them
// by the kind of the request nor tell their form.
fn misfits(sent: &SentRequest) -> Vec<FieldProblem> {
    let mut wrong = Vec::new();
    let mut fault = |code, place: String, told: &str| {
        wrong.push(problem(code, Some(place), told.into()));
    };
    let changes = sent.request.changes_store();
    for (name, there) in [
        ("identity", sent.identity.is_some()),
        ("sent_at", sent.sent_at.is_some()),
    ] {
        match (changes, there) {
            (true, false) => fault("missing-field", name.into(), "the field is required"),
            (false, true) => {
                let told = "only a command that changes the store has this field";
                fault("unknown-field", name.into(), told);
            }
            _ => {}
        }
    }
    let (at, identity, sent_at) = match &sent.request {
        Request::ShowReceipt { identity, sent_at } => ("request/", Some(identity), sent_at),
        _ => ("", sent.identity.as_ref(), &sent.sent_at),
    };
    if identity.is_some_and(|text| !is_identity(text)) {
        let told = "the value is not 32 lowercase hexadecimal digits";
        fault("invalid-value", format!("{at}identity"), told);
    }
    if sent_at.as_ref().is_some_and(|text| !is_time(text)) {
        let told = "the value is no time in UTC such as 2026-12-01T10:15:00Z";
        fault("invalid-value", format!("{at}sent_at"), told);
    }
    wrong
}

pub fn is_identity(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

// whether a text has the form that `utc` writes, in which the earlier of two times is the lesser text
fn is_time(text: &str) -> bool {
    let form = b"0000-00-00T00:00:00Z";
    let alike = |(is, of): (u8, &u8)| match of {
        b'0' => is.is_ascii_digit(),
        of => is == *of,
    };
    text.len() == form.len()
        && text.bytes().zip(form).all(alike)
        && ("01"..="12").contains(&&text[5..7])
        && ("01"..="31").contains(&&text[8..10])
        && text[11..13] < *"24"
        && text[14..16] < *"60"
        && text[17..19] < *"60"
}

// The same for an order, or none where the engine closed the connection without one. The refusal comes with the kind that
// the text names, since it goes out in the form of the report of that kind.
pub fn receive_order(
    reader: &mut impl BufRead,
) -> Result<Option<Order>, (Option<String>, Failure)> {
    #[derive(Deserialize)]
    struct Kind {
        order: String,
    }
    let line = match read_line(MESSAGE_LIMIT, reader) {
        Err(ChannelError::Closed) => return Ok(None),
        line => line.map_err(|error| (None, unread(&MACHINE, error)))?,
    };
    let kind = serde_json::from_slice::<Kind>(&line);
    receive_after(line, MESSAGE_LIMIT, &MACHINE, reader)
        .map(Some)
        .map_err(|error| (kind.ok().map(|kind| kind.order), unread(&MACHINE, error)))
}

// the refusal of a message that cannot be read
fn unread(contract: &Contract, error: ChannelError) -> Failure {
    let told = error.to_string();
    Failure {
        problems: faults(error),
        ..failed(contract.too_large, true, told)
    }
}

// Receives a message as the document of its contract has it, with the contents of its files, or tells every fault of it.
pub fn receive_message<T: Message>(
    contract: &Contract,
    reader: &mut impl BufRead,
) -> Result<T, ChannelError> {
    receive_up_to(MESSAGE_LIMIT, contract, reader)
}

fn receive_up_to<T: Message>(
    limit: u64,
    contract: &Contract,
    reader: &mut impl BufRead,
) -> Result<T, ChannelError> {
    let line = read_line(limit, reader)?;
    receive_after(line, limit, contract, reader)
}

// the same once the line of the message is there
fn receive_after<T: Message>(
    line: Vec<u8>,
    limit: u64,
    contract: &Contract,
    reader: &mut impl BufRead,
) -> Result<T, ChannelError> {
    // The message and what is told of its contents: once they are longer than the limit, no further wrong content is
    // told. A line of a content can hold thousands of faults, and a message can announce thousands of lines.
    let mut length = line.len();
    let mut message: T = contract.read(&line).map_err(ChannelError::Faults)?;
    drop(line);
    let mut wrong = Vec::new();
    let files = message.files().into_iter().flat_map(|(list, files)| {
        let files = files.iter_mut().enumerate();
        files.map(move |(at, file)| (format!("{list}/{at}"), file))
    });
    for (place, file) in files {
        // behind a line that was read whole stands the one of the next file
        let mut whole = true;
        let content = read_line(limit, reader).and_then(|line| {
            let content = contract.read_as(T::CONTENT, &line);
            content.map_err(ChannelError::Faults)
        });
        let told = match content {
            Ok(SentContent { content }) if content.len() as u64 == file.bytes => {
                file.content = content;
                continue;
            }
            Ok(SentContent { content }) => {
                format!(
                    "its length in bytes is {} and not {}",
                    content.len(),
                    file.bytes
                )
            }
            Err(ChannelError::Io(error)) => return Err(error.into()),
            // a request or an order that ends early is refused, since its sender may still read that, and an export names
            // the file at which it ended; a report that ends early is that of an executor which is gone
            Err(ChannelError::Closed) if T::CONTENT == "ReportedContent" => {
                return Err(ChannelError::Closed);
            }
            Err(error) => {
                whole = matches!(error, ChannelError::Faults(_));
                error.to_string()
            }
        };
        let told = of_content(&file.path, &told);
        length += told.len();
        wrong.push(problem("invalid-value", Some(place), told));
        if !whole || length > LISTED {
            break;
        }
    }
    if wrong.is_empty() {
        Ok(message)
    } else {
        Err(ChannelError::Faults(wrong))
    }
}

fn read_line(limit: u64, reader: &mut impl BufRead) -> Result<Vec<u8>, ChannelError> {
    let mut line = Vec::new();
    let read = reader.take(limit + 1).read_until(b'\n', &mut line)?;
    if read == 0 {
        return Err(ChannelError::Closed);
    }
    if read as u64 > limit {
        return Err(ChannelError::TooLarge);
    }
    // the peer went in the middle of the line, which may be whole JSON by chance
    if !line.ends_with(b"\n") {
        return Err(ChannelError::Closed);
    }
    Ok(line)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::SystemTime;

    use serde_json::{Value, json};

    use super::*;
    use crate::{
        Bytes, Reply, Response, RunSession, RunSessionOrder, SentFile, SessionReport, SessionStart,
        SessionUsage, utc,
    };

    // One test at a time starts a program or takes a socket for unserved: a program that starts holds every open file
    // of this process for a moment, and so also a listener that a test has just closed.
    static ALONE: Mutex<()> = Mutex::new(());

    // an empty directory of the test and a socket in a channel directory below it, which is not there yet
    fn place(name: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("factory-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        let channel = root.join("run/engine.sock");
        (root, channel)
    }

    // a program that speaks two versions of its contract, which no build of the first version does
    fn program(component: &str, version: &str) -> Hello {
        let mut own = CLIENT.hello(component, version);
        (own.protocol.min, own.protocol.max) = (3, 4);
        own
    }

    fn client() -> Hello {
        program("factory", "0.4.2")
    }

    fn engine() -> Hello {
        program("factory-engine", "0.4.1")
    }

    // why no connection to an engine opens, within a limit that the test does not notice
    fn unopened(channel: &Path) -> Failure {
        let limit = Duration::from_millis(100);
        connect_within(limit, channel, "engine", &CLIENT, &client()).unwrap_err()
    }

    fn unreachable(description: String) -> Failure {
        failed("engine-unreachable", true, description)
    }

    fn foreign(description: String) -> Failure {
        failed("foreign-peer", false, description)
    }

    fn entries(directory: &Path) -> Vec<String> {
        let entries = fs::read_dir(directory).unwrap();
        entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn a_socket_nobody_serves_is_replaced_and_one_that_is_served_stays_with_its_process() {
        let _alone = ALONE.lock();
        let (root, channel) = place("channel-served");
        let absent = |error| unreachable(format!("no engine at {}: {error}", channel.display()));
        let missing = absent("No such file or directory (os error 2)");
        assert_eq!(unopened(&channel), missing);
        assert!(unserved(&channel));
        let serves = bind_private(&channel).unwrap();
        let directory = channel.parent().unwrap();
        let mode = fs::metadata(directory).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o700);
        assert_eq!(entries(directory), ["engine.sock"]);

        let refused = bind_private(&channel).unwrap_err().to_string();
        let own = std::process::id();
        let told = format!("process {own} already serves {}", channel.display());
        assert_eq!(refused, told);
        // it greets nobody, as one that hangs, and is there all the same
        assert!(!unserved(&channel));
        // the first took both connections, that of the second program and this one
        for _ in 0..2 {
            serves.accept().unwrap();
        }

        // the end of a program leaves its socket, and a start that was cut short its draft
        drop(serves);
        let stale = absent("Connection refused (os error 111)");
        assert_eq!(unopened(&channel), stale);
        assert!(unserved(&channel));
        fs::write(channel.with_extension("new"), "").unwrap();
        let serves = bind_private(&channel).unwrap();
        assert_eq!(entries(directory), ["engine.sock"]);
        UnixStream::connect(&channel).unwrap();
        drop(serves);

        // where nothing tells whether it is served it stays too, as here a link to itself
        fs::remove_file(&channel).unwrap();
        symlink(&channel, &channel).unwrap();
        let refused = bind_private(&channel).unwrap_err().to_string();
        let error = "Too many levels of symbolic links (os error 40)";
        let path = channel.display();
        let told = format!("cannot tell whether a process serves {path}: {error}");
        assert_eq!(refused, told);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn of_two_programs_that_start_at_once_one_serves_the_socket() {
        let _alone = ALONE.lock();
        let (root, channel) = place("channel-at-once");
        let own = std::process::id();
        let told = format!("process {own} already serves {}", channel.display());
        for round in 0..200 {
            let bound = thread::scope(|scope| {
                let starts = [(); 2].map(|()| scope.spawn(|| bind_private(&channel)));
                starts.map(|start| start.join().unwrap())
            });
            let refused = bound.iter().filter_map(|bound| bound.as_ref().err());
            let refused: Vec<_> = refused.map(io::Error::to_string).collect();
            assert_eq!(refused, [told.as_str()], "round {round}: {bound:?}");
            UnixStream::connect(&channel).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_channel_directory_that_is_not_private_is_refused_and_left_as_it_is() {
        let (root, channel) = place("channel-directory");
        let directory = channel.parent().unwrap();
        let refused = |reason: &str| {
            let told = format!("the channel directory {} {reason}", directory.display());
            assert_eq!(bind_private(&channel).unwrap_err().to_string(), told);
            assert_eq!(unopened(&channel), foreign(told.clone()));
            told
        };

        // one bit for the group or for others is enough, also once a program serves there
        let serves = bind_private(&channel).unwrap();
        for open in [0o710, 0o701] {
            fs::set_permissions(directory, fs::Permissions::from_mode(open)).unwrap();
            let reason = format!("is open to other users: its mode is {open:04o} and not 0700");
            let told = refused(&reason);
            // with no hello, an end that passed over the directory would tell of that and not wait
            drop(UnixStream::connect(&channel).unwrap());
            let (taken, _) = serves.accept().unwrap();
            let greeted = greet(taken, "factory", &CLIENT, &engine());
            assert_eq!(greeted.unwrap_err().to_string(), told);
            let mode = fs::metadata(directory).unwrap().permissions().mode();
            assert_eq!(mode & 0o7777, open);
            assert_eq!(entries(directory), ["engine.sock"]);
        }

        fs::remove_dir_all(directory).unwrap();
        fs::write(directory, "a file").unwrap();
        refused("is no directory");
        assert_eq!(fs::read(directory).unwrap(), b"a file");

        // a link, also to a private directory and also to a place that is not there
        fs::remove_file(directory).unwrap();
        let private = root.join("private");
        symlink(&private, directory).unwrap();
        refused("is a link and no directory");
        assert!(!private.exists());
        DirBuilder::new().mode(0o700).create(&private).unwrap();
        refused("is a link and no directory");
        assert!(entries(&private).is_empty());
        fs::remove_dir_all(root).unwrap();

        // one of another user, unless the tests run as that user
        let own = rustix::process::getuid().as_raw();
        if own != 0 {
            let told = verify_directory(Path::new("/usr")).unwrap_err().to_string();
            let other = format!("belongs to user 0 and not to user {own}");
            assert_eq!(told, format!("the channel directory /usr {other}"));
        }
    }

    #[test]
    fn a_program_that_hangs_is_given_up_after_the_limit_also_where_its_queue_is_full() {
        let (root, channel) = place("channel-hangs");
        let hangs = bind_private(&channel).unwrap();
        let silent = |what: String| {
            let told = format!("the engine at {} does not answer: ", channel.display());
            unreachable(told + &what)
        };
        let own = std::process::id();
        let greeting = format!("process {own} gave no greeting within 0 s");
        assert_eq!(unopened(&channel), silent(greeting));

        // the connection above stays in a queue that takes no other
        rustix::net::listen(&hangs, 0).unwrap();
        let connection = "it took no connection within 0 s".to_string();
        assert_eq!(unopened(&channel), silent(connection));

        // one that hangs in its own start keeps the turn from every other start
        let directory = channel.parent().unwrap();
        let turn = File::open(directory).unwrap();
        turn.lock().unwrap();
        let refused = bind_within(Duration::from_millis(100), &channel).unwrap_err();
        let path = directory.display();
        let told =
            format!("another program that starts has held the channel directory {path} for 0 s");
        assert_eq!(refused.to_string(), told);
        fs::remove_dir_all(root).unwrap();
    }

    // both ends of a connection between the client above and an engine that says this of itself
    fn opened(
        listener: &UnixListener,
        channel: &Path,
        own: &Hello,
    ) -> (Result<Connection, Failure>, Option<Connection>) {
        thread::scope(|scope| {
            let answers = scope.spawn(|| {
                let (stream, _) = listener.accept().unwrap();
                greet(stream, "factory", &CLIENT, own).unwrap()
            });
            let asking = connect(channel, "engine", &CLIENT, &client());
            (asking, answers.join().unwrap())
        })
    }

    #[test]
    fn a_connection_opens_on_a_version_that_both_ends_speak_and_has_no_limit_then() {
        let (root, channel) = place("channel-version");
        let listener = bind_private(&channel).unwrap();
        let speaking = |major, min, max| {
            let mut own = engine();
            own.protocol = crate::ProtocolRange { major, min, max };
            opened(&listener, &channel, &own)
        };
        let (asking, answering) = speaking(23, 2, 3);
        let (reader, writer) = asking.unwrap();
        for half in [reader.get_ref(), &writer] {
            assert_eq!(half.read_timeout().unwrap(), None);
            assert_eq!(half.write_timeout().unwrap(), None);
        }
        assert!(answering.is_some());

        for (major, min, max) in [(23, 5, 6), (24, 3, 4)] {
            let (asking, answering) = speaking(major, min, max);
            let told = format!(
                "factory-engine 0.4.1 speaks the client contract {major}.{min}..{major}.{max}, factory 0.4.2 asked for 23.3..23.4"
            );
            assert_eq!(
                asking.unwrap_err(),
                failed("protocol-incompatible", true, told)
            );
            assert!(answering.is_none());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_executor_that_takes_no_new_work_says_so_in_its_welcome_and_is_there_for_the_rest() {
        let (root, channel) = place("channel-work");
        let listener = bind_private(&channel).unwrap();
        let own = MACHINE.hello("factory-executor", "0.4.1");
        let engine = MACHINE.hello("factory-engine", "0.4.1");
        let opened = |refuses: Option<&str>, for_work: bool| {
            thread::scope(|scope| {
                scope.spawn(|| {
                    let (stream, _) = listener.accept().unwrap();
                    let refuses = || refuses.map(str::to_string);
                    greet_for_work(stream, "factory-engine", &MACHINE, &own, refuses).unwrap()
                });
                let opened = match for_work {
                    true => connect_for_work(&channel, "executor", &MACHINE, &engine),
                    false => connect(&channel, "executor", &MACHINE, &engine),
                };
                opened.map(|_| ())
            })
        };
        assert_eq!(opened(None, true), Ok(()));
        for code in [crate::EXECUTOR_DRAINING, crate::EXECUTOR_STOPPED] {
            assert_eq!(opened(Some(code), false), Ok(()));
            let refused = opened(Some(code), true).unwrap_err();
            assert_eq!((refused.code.as_str(), refused.retry_safe), (code, true));
            // only the owner ends his stop
            let names = refused.description.contains("`factory executor resume`");
            assert_eq!(names, code == crate::EXECUTOR_STOPPED, "{refused:?}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn each_end_refuses_a_component_it_does_not_expect_and_a_package_version_it_does_not_work_with()
    {
        let (root, channel) = place("channel-component");
        let listener = bind_private(&channel).unwrap();
        // the answering end refuses, and its words reach the asking one
        let mut own = engine();
        own.requires = ">=0.5.0 <1.0.0".into();
        let (asking, answering) = opened(&listener, &channel, &own);
        let told = "factory-engine 0.4.1 works with factory >=0.5.0 <1.0.0 and not with 0.4.2";
        let refused = failed("protocol-incompatible", true, told.into());
        assert_eq!(asking.unwrap_err(), refused);
        assert!(answering.is_none());

        // the asking end refuses what an answering one takes, by its welcome
        let own = program("factory-executor\n", "0.4.1");
        let (asking, answering) = opened(&listener, &channel, &own);
        let told = "the peer on the local channel is factory-executor\\u{a} and not factory-engine";
        assert_eq!(asking.unwrap_err(), foreign(told.into()));
        assert!(answering.is_some());

        // the version of the component that belongs there is told, whether it refuses or takes the connection
        let version = |component: &str, version: &str, requires: &str| {
            let mut own = program(component, version);
            own.requires = requires.into();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let (stream, _) = listener.accept().unwrap();
                    greet(stream, "factory", &CLIENT, &own).unwrap()
                });
                peer_version(&channel, "engine", &CLIENT, &client())
            })
        };
        for (component, requires, told) in [
            ("factory-engine", ">=0.5.0 <1.0.0", Some("0.4.1\\u{a}")),
            ("factory-engine", ">=0.3.0 <1.0.0", Some("0.4.1\\u{a}")),
            ("factory-executor", ">=0.3.0 <1.0.0", None),
        ] {
            assert_eq!(version(component, "0.4.1\n", requires).as_deref(), told);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_hello_past_the_limit_of_a_line_is_answered_with_the_code_of_its_contract() {
        for (contract, peer, component, code) in [
            (&CLIENT, "factory", "factory-engine", "invalid-request"),
            (
                &MACHINE,
                "factory-engine",
                "factory-executor",
                "invalid-order",
            ),
        ] {
            let own = contract.hello(component, "0.4.1");
            let mut line = Vec::new();
            write_message(&mut line, &contract.hello(peer, "0.4.2")).unwrap();
            // whether a connection opens, and all that the peer reads until its end
            let greeted = |limit: usize| {
                let (mut asking, answering) = UnixStream::pair().unwrap();
                asking.write_all(&line).unwrap();
                let opened = greet_up_to(limit as u64, answering, peer, contract, &own, || None)
                    .unwrap()
                    .is_some();
                (opened, io::read_to_string(asking).unwrap())
            };
            let (opened, _) = greeted(line.len());
            assert!(opened);
            let (opened, answer) = greeted(line.len() - 1);
            assert!(!opened);
            let Greeting::Refused(refusal) = serde_json::from_str(&answer).unwrap() else {
                panic!("{answer}");
            };
            assert_eq!(refusal.code, code);
            let told = "cannot read the hello of its peer: a message is larger than ";
            assert!(refusal.description.contains(told), "{answer}");
        }
    }

    const IDENTITY: &str = "9f2c4e0b7a6d4c1e8f3a5b2d7c9e0f1a";
    const SENT_AT: &str = "2026-12-01T10:15:00Z";

    // a request with the files of these names and contents
    fn remark(files: &[(&str, &[u8])]) -> SentRequest {
        let files = files.iter();
        let request = Request::Remark {
            work: "w1".into(),
            text: "See these.".into(),
            attachments: files
                .map(|(path, content)| SentFile::new((*path).into(), content.to_vec()))
                .collect(),
        };
        SentRequest {
            identity: Some(IDENTITY.into()),
            sent_at: Some(SENT_AT.into()),
            request,
        }
    }

    // what is sent of a request, and how that ends
    fn sent(limit: usize, request: SentRequest) -> (String, io::Result<()>) {
        let mut lines = Vec::new();
        let ended = send_up_to(limit as u64, &mut lines, request);
        (String::from_utf8(lines).unwrap(), ended)
    }

    fn received(limit: usize, lines: &str) -> Result<SentRequest, ChannelError> {
        receive_up_to(limit as u64, &CLIENT, &mut lines.as_bytes())
    }

    #[test]
    fn the_contents_of_the_files_of_a_request_cross_after_it_on_lines_of_their_own() {
        let request = remark(&[("a", b"one"), ("b", b""), ("a", b"\n\xff\0"), ("c", b"two")]);
        let (lines, ended) = sent(1000, request.clone());
        ended.unwrap();
        assert_eq!(
            lines,
            [
                r#"{"identity":"9f2c4e0b7a6d4c1e8f3a5b2d7c9e0f1a","request":{"command":"remark","attachments":[{"path":"a","bytes":3},{"path":"b","bytes":0},{"path":"a","bytes":3},{"path":"c","bytes":3}],"text":"See these.","work":"w1"},"sent_at":"2026-12-01T10:15:00Z"}"#,
                r#"{"content":"b25l"}"#,
                r#"{"content":""}"#,
                r#"{"content":"Cv8A"}"#,
                r#"{"content":"dHdv"}"#,
                "",
            ]
            .join("\n")
        );
        let mut reader = lines.as_bytes();
        assert_eq!(receive_request(&mut reader), Ok(request));
        assert!(reader.is_empty());
    }

    #[test]
    fn the_contents_of_an_export_cross_after_the_reply_and_a_line_of_one_may_hold_more() {
        let files = vec![
            SentFile::new("steps/plan.md".into(), b"plan\n".to_vec()),
            SentFile::new("empty".into(), Vec::new()),
        ];
        let reply = Response::Ok(Reply::Export { files });
        let mut lines = Vec::new();
        send_message(&mut lines, reply.clone()).unwrap();
        let lines = String::from_utf8(lines).unwrap();
        let first = r#"{"ok":{"reply":"export","files":[{"path":"steps/plan.md","bytes":5},{"path":"empty","bytes":0}]}}"#;
        let contents = "{\"content\":\"cGxhbgo=\"}\n{\"content\":\"\"}\n";
        assert_eq!(lines, format!("{first}\n{contents}"));
        let received = |lines: &str| receive_message::<Response>(&CLIENT, &mut lines.as_bytes());
        assert_eq!(received(&lines).unwrap(), reply);
        let more = lines.replace(r#""content":"""#, r#""content":"","new":1"#);
        assert_eq!(received(&more).unwrap(), reply);

        let short = lines.replace("cGxhbgo=", "cGxhbg==");
        let short = received(&short).unwrap_err().to_string();
        let told = "the content of `steps/plan.md`: its length in bytes is 4 and not 5";
        assert_eq!(short, format!("invalid message: `ok/files/0`: {told}"));
        let cut = received(&format!("{first}\n")).unwrap_err().to_string();
        assert!(cut.ends_with("the peer closed the channel"), "{cut}");
    }

    #[test]
    fn a_content_that_is_not_the_one_announced_is_refused_with_the_name_of_its_file() {
        let long = "x".repeat(120);
        // a name is told escaped and cut
        let names = ["a".to_string(), format!("b\\u{{a}}{}", &long[..98])];
        let request = format!(
            r#"{{"request":{{"command":"remark","work":"w1","text":"","attachments":[{{"path":"a","bytes":3}},{{"path":"b\n{long}","bytes":18446744073709551615}}]}}}}"#
        );
        let first = r#"{"content":"b25l"}"#;
        let closed = "the peer closed the channel";
        let no_text = r#"invalid message: `content`: the value is not of type "string"; `path`: there is no such field"#;
        // the length that it announces is reserved nowhere
        let short = "its length in bytes is 3 and not 18446744073709551615";
        for (lines, told) in [
            (format!("{first}\n{first}\n"), vec![(1, short)]),
            (
                format!("{{\"content\":\"b25lIQ==\"}}\n{first}\n"),
                vec![(0, "its length in bytes is 4 and not 3"), (1, short)],
            ),
            (
                format!("{{\"content\":5,\"path\":\"a\"}}\n{first}\n"),
                vec![(0, no_text), (1, short)],
            ),
            (String::new(), vec![(0, closed)]),
            (format!("{first}\n"), vec![(1, closed)]),
            // the end of the line is part of it
            (first.into(), vec![(0, closed)]),
            // nothing is read behind a line past the limit
            (
                format!("{{\"content\":\"{}\"}}\n{first}\n", "A".repeat(500)),
                vec![(0, "a message is larger than 1073741824 bytes")],
            ),
        ] {
            let error = received(400, &format!("{request}\n{lines}")).unwrap_err();
            let problems = told.into_iter().map(|(at, told)| {
                let name = &names[at];
                FieldProblem {
                    code: "invalid-value".into(),
                    field: Some(format!("request/attachments/{at}")),
                    description: format!("the content of `{name}`: {told}"),
                }
            });
            assert_eq!(faults(error), problems.collect::<Vec<_>>(), "{lines}");
        }
        // of a long request the first fault alone, as where its own line is wrong
        let (lines, _) = sent(
            LISTED * 2,
            remark(&[(&"x".repeat(LISTED), b"1"), ("b", b"1")]),
        );
        let lines = lines.replace("MQ==", "");
        assert_eq!(faults(received(LISTED * 2, &lines).unwrap_err()).len(), 1);
        // and of a short one none behind a content whose faults are longer than that together
        let fields: String = (0..5000).map(|name| format!(",\"{name}\":1")).collect();
        let content = format!("{{\"content\":\"\"{fields}}}\n");
        assert!(content.len() < LISTED);
        let lines = format!("{request}\n{content}{content}");
        assert_eq!(faults(received(LISTED, &lines).unwrap_err()).len(), 1);
    }

    #[test]
    fn a_line_past_the_limit_is_told_before_a_byte_of_it_is_sent() {
        let request = || remark(&[("a", b"one"), ("b\n", &[0; 300])]);
        let (lines, _) = sent(1000, request());
        let ends: Vec<_> = lines.match_indices('\n').map(|(end, _)| end + 1).collect();
        let longest = ends[2] - ends[1];
        assert_eq!(sent(longest, request()).0, lines);
        for (limit, whole, told) in [
            (longest - 1, ends[1], "the content of `b\\u{a}`: "),
            (ends[0] - 1, 0, ""),
        ] {
            let (sent, ended) = sent(limit, request());
            assert_eq!(sent, lines[..whole]);
            let error = ended.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
            let told = format!("{told}a message is larger than 1073741824 bytes");
            assert_eq!(error.to_string(), told);
        }
    }

    #[test]
    fn a_request_that_cannot_be_read_is_refused_with_all_its_faults_and_may_be_sent_again() {
        let mut line = &b"{\"request\":{\"command\":\"retry\",\"rounds\":0,\"force\":1}}\n"[..];
        let failure = receive_request(&mut line).unwrap_err();
        assert_eq!(
            (failure.code.as_str(), failure.retry_safe),
            ("invalid-request", true)
        );
        let faults = failure.problems.iter().map(|fault| fault.code.as_str());
        let mut faults: Vec<_> = faults.collect();
        faults.sort();
        assert_eq!(faults, ["invalid-value", "missing-field", "unknown-field"]);
        for fault in &failure.problems {
            assert!(failure.description.contains(&fault.description));
        }
        // the end of the connection in the middle of a line
        let line = r#"{"request":{"command":"end","work":"w1"}}"#;
        let error = received(1000, line).unwrap_err();
        assert!(matches!(error, ChannelError::Closed), "{error}");
        let error = received(line.len(), &format!("{line}\n")).unwrap_err();
        assert!(matches!(error, ChannelError::TooLarge), "{error}");
    }

    // the order of a session with nothing but these contents in the lists that every order has
    fn session_order(
        earlier: &[u8],
        folder: &[&[u8]],
        instructions: &[u8],
        skills: &[u8],
    ) -> Order {
        let file = |content: &[u8]| SentFile::new("a".into(), content.to_vec());
        Order::RunSession(RunSession {
            order: RunSessionOrder::RunSession,
            work: "w1".into(),
            filed_at: 1,
            step: "Build".into(),
            visit: 1,
            sessions: vec![7],
            harness: "stand-in".into(),
            configuration: None,
            model: None,
            effort: None,
            note: None,
            skill: None,
            skills: vec![file(skills)],
            child_works: None,
            request: String::new(),
            start: SessionStart::First,
            branch: "factory/main/w1".into(),
            toolchains: Vec::new(),
            reason: None,
            answered: Vec::new(),
            repositories: Vec::new(),
            folder: folder.iter().map(|content| file(content)).collect(),
            standing_answers: String::new(),
            instructions: vec![file(instructions)],
            earlier: vec![file(earlier)],
            parent: None,
            children: None,
        })
    }

    #[test]
    fn the_contents_of_an_order_cross_in_the_alphabet_of_its_lists_and_those_of_a_report_after_it()
    {
        // of one length, so nothing but the order of the lines pairs them with their files
        let mut order = session_order(b"one", &[b"two", b"six"], b"ten", b"end");
        if let Order::RunSession(order) = &mut order {
            let file = |path: &str, content: &[u8]| SentFile::new(path.into(), content.to_vec());
            order.parent = Some(vec![file("steps/audit.md", b"our")]);
            order.children = Some(vec![file("w2/a", b"new"), file("w3/a", b"fix")]);
        }
        let mut lines = Vec::new();
        send_message(&mut lines, order.clone()).unwrap();
        let contents: Vec<_> = lines.split(|byte| *byte == b'\n').skip(1).collect();
        let sent = [
            &b"new"[..],
            b"fix",
            b"one",
            b"two",
            b"six",
            b"ten",
            b"our",
            b"end",
        ]
        .map(|content| {
            let content = content.to_vec();
            serde_json::to_vec(&SentContent { content }).unwrap()
        });
        assert_eq!(contents[..8], sent);
        let mut reader = &lines[..];
        assert_eq!(receive_order(&mut reader), Ok(Some(order)));
        assert!(reader.is_empty());

        let report = SessionReport::HandedOver {
            result: Bytes(b"{}".to_vec()),
            files: vec![SentFile::new("steps/plan.md".into(), b"plan".to_vec())],
            removed: Vec::new(),
            commits: Vec::new(),
            usage: SessionUsage::default(),
        };
        let mut lines = Vec::new();
        send_message(&mut lines, report.clone()).unwrap();
        // a report is open, and so is each line after it
        let lines = String::from_utf8(lines).unwrap();
        let lines = lines.replace(r#"{"content""#, r#"{"new":1,"content""#);
        assert!(
            lines.contains(r#"{"new":1,"content":"cGxhbg=="}"#),
            "{lines}"
        );
        let read = receive_message::<SessionReport>(&MACHINE, &mut lines.as_bytes());
        assert_eq!(read.unwrap(), report);
        let short = lines.replace("cGxhbg==", "cGxh");
        let read = receive_message::<SessionReport>(&MACHINE, &mut short.as_bytes());
        assert_eq!(
            read.unwrap_err().to_string(),
            "invalid message: `files/0`: the content of `steps/plan.md`: its length in bytes is 3 and not 4"
        );
    }

    #[test]
    fn an_order_that_cannot_be_read_is_refused_with_all_its_faults_and_the_kind_it_names() {
        let refused = |lines: &str| {
            let (kind, failure) = receive_order(&mut lines.as_bytes()).unwrap_err();
            let retry = (failure.code.as_str(), failure.retry_safe);
            assert_eq!(retry, ("invalid-order", true));
            for fault in &failure.problems {
                assert!(failure.description.contains(&fault.description));
            }
            let places = failure.problems.into_iter().map(|fault| fault.field);
            let mut places: Vec<_> = places.map(Option::unwrap_or_default).collect();
            places.sort();
            (kind, places)
        };
        for kind in [
            "prepare-work",
            "push-branch",
            "bring-commits",
            "end-work",
            "read-unfinished",
            "list-works",
        ] {
            let line = format!("{{\"order\":\"{kind}\",\"work\":7,\"force\":1}}\n");
            let (named, places) = refused(&line);
            assert_eq!(named.as_deref(), Some(kind));
            assert!(places.contains(&"force".into()) && places.contains(&"work".into()));
        }
        let unknown = "{\"order\":\"drain\"}\n";
        assert_eq!(
            refused(unknown),
            (Some("drain".into()), vec!["order".into()])
        );
        for whole in [
            "{\"order\":\"end-work\",\"order\":\"end-work\",\"work\":\"w1\"}\n",
            "[]\n",
            "end\n",
        ] {
            assert_eq!(refused(whole), (None, vec![String::new()]), "{whole}");
        }

        // a content that is wrong, and the end of the engine before the last one
        let mut lines = Vec::new();
        send_message(&mut lines, session_order(b"one", &[b"two"], b"ten", b"end")).unwrap();
        let lines = String::from_utf8(lines).unwrap();
        let wrong = lines.replace("dHdv", "dHdvIQ==");
        let kind = Some("run-session".to_string());
        assert_eq!(refused(&wrong), (kind.clone(), vec!["folder/0".into()]));
        let (short, _) = lines.trim_end().rsplit_once('\n').unwrap();
        assert_eq!(
            refused(&format!("{short}\n")),
            (kind, vec!["skills/0".into()])
        );

        // no order at all, also where the engine ends in the middle of it
        for lines in ["", "{\"order\":\"end-work\",\"work\":\"w1\"}"] {
            assert_eq!(receive_order(&mut lines.as_bytes()), Ok(None));
        }
    }

    #[test]
    fn a_command_that_changes_the_store_alone_carries_an_identity_and_a_time_each_of_its_form() {
        let refused = |sent: Value| {
            let line = format!("{sent}\n");
            let failure = receive_request(&mut line.as_bytes()).err()?;
            assert_eq!(failure.code, "invalid-request");
            let faults = failure.problems.into_iter();
            let faults = faults.map(|fault| format!("{} {}", fault.code, fault.field.unwrap()));
            Some(faults.collect::<Vec<_>>())
        };
        let end = json!({"command": "end", "work": "w1"});
        let show = json!({"command": "show-work", "work": "w1"});
        let stop = json!({"command": "stop-engine"});
        let (identity, time) = (json!(IDENTITY), json!(SENT_AT));
        for (sent, wrong) in [
            (
                json!({"identity": identity, "sent_at": time, "request": end}),
                None,
            ),
            (
                json!({"request": end}),
                Some(vec!["missing-field identity", "missing-field sent_at"]),
            ),
            (
                json!({"identity": identity, "sent_at": null, "request": end}),
                Some(vec!["missing-field sent_at"]),
            ),
            (json!({"request": show}), None),
            (
                json!({"identity": null, "sent_at": null, "request": show}),
                None,
            ),
            (
                json!({"identity": identity, "request": show}),
                Some(vec!["unknown-field identity"]),
            ),
            (
                json!({"sent_at": time, "request": stop}),
                Some(vec!["unknown-field sent_at"]),
            ),
        ] {
            let wrong = wrong.map(|faults| faults.into_iter().map(str::to_string).collect());
            assert_eq!(refused(sent.clone()), wrong, "{sent}");
        }
        // the time of a lookup may be left out, and both have the form of those of a command
        let command = |identity: &str, sent_at: &str| json!({"identity": identity, "sent_at": sent_at, "request": end});
        let lookup = |identity: &str, sent_at: Option<&str>| json!({"request": {"command": "show-receipt", "identity": identity, "sent_at": sent_at}});
        assert_eq!(refused(lookup(IDENTITY, None)), None);
        assert_eq!(refused(lookup(IDENTITY, Some(SENT_AT))), None);
        for identity in [
            "",
            &IDENTITY[1..],
            &format!("{IDENTITY}0"),
            &IDENTITY.to_uppercase(),
            &IDENTITY.replace('9', "g"),
            &IDENTITY.replace("9f", "\u{e9}"),
        ] {
            let fault = |place: &str| Some(vec![format!("invalid-value {place}identity")]);
            assert_eq!(refused(command(identity, SENT_AT)), fault(""), "{identity}");
            assert_eq!(refused(lookup(identity, None)), fault("request/"));
        }
        for sent_at in [
            "",
            "2026-12-01T10:15:00",
            "2026-12-01T10:15:00+00:00",
            "2026-12-01T10:15:00.5Z",
            "2026-12-01 10:15:00Z",
            "2026-13-01T10:15:00Z",
            "2026-12-00T10:15:00Z",
            "2026-12-01T24:15:00Z",
            "2026-12-01T10:60:00Z",
            "2026-12-01T10:15:60Z",
            "2026-12-01T10:15:\u{e9}Z",
            "1796119200",
        ] {
            let fault = |place: &str| Some(vec![format!("invalid-value {place}sent_at")]);
            assert_eq!(refused(command(IDENTITY, sent_at)), fault(""), "{sent_at}");
            assert_eq!(refused(lookup(IDENTITY, Some(sent_at))), fault("request/"));
        }
    }

    #[test]
    fn a_client_gives_each_command_that_changes_the_store_an_identity_of_its_own() {
        let new = |request: Request| SentRequest::new(request).unwrap();
        let end = || new(Request::End { work: "w1".into() });
        let now = || {
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
            utc(now.unwrap().as_secs())
        };
        let before = now();
        let [one, other] = [end(), end()];
        assert_ne!(one.identity, other.identity);
        let sent_at = one.sent_at.clone().unwrap();
        assert!(before <= sent_at && sent_at <= now(), "{sent_at}");
        // each of the 128 bits is set in some identities and clear in others
        let (mut set, mut clear) = (0, 0);
        for _ in 0..200 {
            let identity = u128::from_str_radix(&end().identity.unwrap(), 16).unwrap();
            set |= identity;
            clear |= !identity;
        }
        assert_eq!([set, clear], [u128::MAX; 2]);
        for sent in [one, other, new(Request::ListHarnesses)] {
            let (lines, ended) = self::sent(1000, sent.clone());
            ended.unwrap();
            assert_eq!(receive_request(&mut lines.as_bytes()), Ok(sent));
        }
    }

    #[test]
    fn a_welcome_is_held_to_what_was_asked_for_and_to_the_document() {
        let (root, channel) = place("channel-welcome");
        let listener = bind_private(&channel).unwrap();
        // an engine that greets every hello with one line
        let greeted = |line: &str| {
            thread::scope(|scope| {
                let answers = scope.spawn(|| {
                    let (mut stream, _) = listener.accept().unwrap();
                    read_line(MESSAGE_LIMIT, &mut BufReader::new(&stream)).unwrap();
                    writeln!(stream, "{line}").unwrap();
                });
                let asking = connect(&channel, "engine", &CLIENT, &client());
                answers.join().unwrap();
                asking.map(|_| ())
            })
        };
        let welcome = |version: &str, requires: &str, major: u32, minor: u32| {
            format!(
                r#"{{"welcome":{{"component":"factory-engine","version":"{version}","requires":"{requires}","protocol":{{"major":{major},"minor":{minor}}},"capabilities":[],"new":1}}}}"#
            )
        };
        let served = format!("the engine at {}", channel.display());
        let asked = "factory 0.4.2 asked for 23.3..23.4";
        let incompatible = |told: String| Err(failed("protocol-incompatible", true, told));
        let any = ">=0.4.0 <1.0.0";
        assert_eq!(greeted(&welcome("0.4.1", any, 23, 4)), Ok(()));
        assert_eq!(
            greeted(&welcome("0.4.1", any, 23, 5)),
            incompatible(format!("{served} chose the client contract 23.5, {asked}"))
        );
        assert_eq!(
            greeted(&welcome("0.4.1", any, 24, 4)),
            incompatible(format!("{served} chose the client contract 24.4, {asked}"))
        );
        assert_eq!(
            greeted(&welcome("1.0.0", any, 23, 4)),
            incompatible(format!(
                "factory 0.4.2 works with factory-engine {any} and not with 1.0.0"
            ))
        );
        assert_eq!(
            greeted(&welcome("0.4.1", ">=0.3.0 <0.4.0", 23, 4)),
            incompatible(
                "factory-engine 0.4.1 works with factory >=0.3.0 <0.4.0 and not with 0.4.2".into()
            )
        );

        // what the peer made up is told with no control character in it
        assert_eq!(
            greeted(&welcome(r"0.4.1\u001b[2J", any, 23, 4)),
            incompatible(format!(
                r"factory 0.4.2 works with factory-engine {any} and not with 0.4.1\u{{1b}}[2J"
            ))
        );
        assert_eq!(
            greeted(&welcome("0.4.1", r">=0.3.0\u001b[2J", 23, 4)),
            incompatible(
                r"factory-engine 0.4.1 works with factory >=0.3.0\u{1b}[2J and not with 0.4.2"
                    .into()
            )
        );

        // a refusal comes to the caller as it was told, with its faults
        let refused = r#"{"refused":{"code":"protocol-incompatible","description":"no","retry_safe":true,"problems":[{"code":"unknown-field","field":"new","description":"the field is not known"}],"component":"factory-engine","version":"0.4.1","protocol":{"major":23,"min":3,"max":4}}}"#;
        assert_eq!(
            greeted(refused),
            Err(Failure {
                problems: vec![FieldProblem {
                    code: "unknown-field".into(),
                    field: Some("new".into()),
                    description: "the field is not known".into(),
                }],
                ..failed("protocol-incompatible", true, "no".into())
            })
        );

        // the greeting of a build of stage 2
        let unread = greeted(r#"{"welcome":{"engine_version":"0.2.0","protocol":22}}"#);
        let unread = unread.unwrap_err();
        assert_eq!(unread.code, "protocol-incompatible");
        assert!(unread.retry_safe);
        let told =
            format!("{served} gave a greeting that cannot be read, {asked}: invalid message: ");
        assert!(unread.description.starts_with(&told), "{unread:?}");
        let faults = unread.problems.iter().map(|fault| {
            let field = fault.field.as_deref().unwrap();
            (fault.code.as_str(), field)
        });
        let mut faults: Vec<_> = faults.collect();
        faults.sort();
        assert_eq!(
            faults,
            [
                ("invalid-value", "welcome/protocol"),
                ("missing-field", "welcome/capabilities"),
                ("missing-field", "welcome/component"),
                ("missing-field", "welcome/requires"),
                ("missing-field", "welcome/version"),
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_peer_of_the_same_user_passes() {
        let (one, other) = UnixStream::pair().unwrap();
        verify_peer(&one).unwrap();
        verify_peer(&other).unwrap();
    }

    #[test]
    fn a_peer_of_another_user_is_refused() {
        let refused = refuse_another_user(0, 1000).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_peer_of_another_user_is_refused_at_both_ends_and_where_a_program_starts() {
        // the socket of the system bus, at which root listens for every user; it gets no byte of this test
        let bus = Path::new("/run/dbus/system_bus_socket");
        let own = rustix::process::getuid().as_raw();
        let Some(stream) = UnixStream::connect(bus).ok().filter(|_| own != 0) else {
            eprintln!("skipped: no other user listens at {}", bus.display());
            return;
        };
        let (root, channel) = place("channel-foreign");
        let directory = channel.parent().unwrap();
        DirBuilder::new().mode(0o700).create(directory).unwrap();
        symlink(bus, &channel).unwrap();
        let told = format!("the peer on the local channel runs as user 0, not as user {own}");
        assert_eq!(unopened(&channel), foreign(told.clone()));
        assert_eq!(bind_private(&channel).unwrap_err().to_string(), told);
        // an end that passed over the user would wait for a hello
        let limit = Some(Duration::from_millis(100));
        stream.set_read_timeout(limit).unwrap();
        let greeted = greet(stream, "factory", &CLIENT, &engine());
        assert_eq!(greeted.unwrap_err().to_string(), told);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_a_plain_token_of_gh_is_taken_and_every_failure_names_the_login() {
        use std::os::unix::process::ExitStatusExt;
        let answered = |code: i32, stdout: &str, stderr: &str| {
            login_token(Ok(Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: stdout.into(),
                stderr: stderr.into(),
            }))
        };
        assert_eq!(answered(0, "gho_abc123\n", "").unwrap(), "gho_abc123");
        let failures = [
            login_token(Err(io::Error::from(io::ErrorKind::NotFound))),
            answered(1, "", "no oauth token found for github.com\n"),
            answered(0, "gho_a\nb", ""),
            answered(0, "", ""),
        ];
        for failure in failures {
            let said = failure.unwrap_err();
            assert!(
                said.starts_with("the hosting login of `gh` on this machine does not work: "),
                "{said}"
            );
        }
        assert!(
            answered(1, "", "no oauth token found for github.com")
                .unwrap_err()
                .contains("no oauth token found")
        );
        // one that ran to its time limit did start
        let ran = io::Error::new(io::ErrorKind::TimedOut, "no answer within 60 s");
        let said = login_token(Err(ran)).unwrap_err();
        assert!(
            said.ends_with(": `gh` gave no answer within 60 s"),
            "{said}"
        );
    }

    #[test]
    fn a_program_that_hangs_is_ended_at_its_limit_and_one_that_does_not_gives_its_output() {
        let _alone = ALONE.lock();
        let asked = Instant::now();
        let limit = Duration::from_millis(100);
        // a time of its own tells this program from every other one
        let time = format!("60.{}", std::process::id());
        let hangs = output_within(limit, Command::new("sleep").arg(&time)).unwrap_err();
        assert_eq!(hangs.kind(), io::ErrorKind::TimedOut);
        assert_eq!(hangs.to_string(), "no answer within 0 s");
        let command = format!("sleep\0{time}\0");
        let runs = || {
            let processes = fs::read_dir("/proc").unwrap().flatten();
            let mut commands = processes.map(|process| fs::read(process.path().join("cmdline")));
            commands.any(|read| read.is_ok_and(|read| read == command.as_bytes()))
        };
        while runs() {
            assert!(asked.elapsed() < Duration::from_secs(20), "it runs on");
            thread::sleep(Duration::from_millis(10));
        }
        // `cat` ends with its input, which is empty
        let limit = Duration::from_secs(60);
        let said = output_within(
            limit,
            Command::new("sh").args(["-c", "cat; echo a; echo b >&2"]),
        );
        let said = said.unwrap();
        assert_eq!(
            (said.stdout, said.stderr),
            (b"a\n".to_vec(), b"b\n".to_vec())
        );
        let took = asked.elapsed();
        assert!(took < Duration::from_secs(30), "ended after {took:?}");
    }
}
