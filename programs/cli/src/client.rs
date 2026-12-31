use std::fmt::Display;
use std::io::{self, BufReader, ErrorKind};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use contracts::{
    CLIENT, Failure, Hello, Instance, Reply, Request, RequestRefusal, Response, SentRequest,
    receive_message, send_message,
};

use crate::interrupt::Interrupt;
use crate::receipts;

pub fn local(description: String) -> Failure {
    Failure {
        code: "client-failed".into(),
        description,
        retry_safe: false,
        problems: Vec::new(),
    }
}

pub fn unexpected(reply: &Reply) -> Failure {
    local(format!("the engine sent an unexpected reply: {reply:?}"))
}

// The program that takes the request, and its channel. The location of a harness program, the readiness check and the
// stop, the state and the resume of the executor go to the executor of this machine and never to the engine.
fn peer(instance: &Instance, request: &Request) -> Result<(&'static str, PathBuf), Failure> {
    let (peer, channel) = match request {
        Request::NameHarnessProgram { .. }
        | Request::CheckReadiness
        | Request::StopExecutor
        | Request::ShowExecutor
        | Request::ResumeExecutor => ("executor", instance.executor_control_channel_path()),
        _ => ("engine", instance.channel_path()),
    };
    Ok((peer, channel.map_err(local)?))
}

fn own() -> Hello {
    CLIENT.hello("factory", env!("CARGO_PKG_VERSION"))
}

type Connection = (BufReader<UnixStream>, UnixStream);

pub fn send(instance: &Instance, request: Request) -> Result<Reply, RequestRefusal> {
    exchange(instance, request, &mut None)
}

// Asks the program that takes the request. An engine that does not run is started for it, and the request leaves only
// once that has greeted this program. `identity` becomes that of a command that changes the store as the command leaves
// this program.
pub fn exchange(
    instance: &Instance,
    request: Request,
    identity: &mut Option<String>,
) -> Result<Reply, RequestRefusal> {
    let connection = connect_on_demand(instance, &request)?;
    ask(instance, connection, request, identity).map(|(reply, _)| reply)
}

// The same for the view that a waiting command asks for. It starts nothing, and gives nothing where Ctrl-C comes before
// the answer, which an engine holds for as long as Git works on its store.
// shortcut: Ctrl-C waits for the greeting, at most its limit of 10 s; end that wait too when an engine holds it as well
pub fn look(
    instance: &Instance,
    request: Request,
    interrupt: &Interrupt,
) -> Result<Option<Reply>, RequestRefusal> {
    let (mut reader, mut writer) = connect(instance, &request)?;
    let sent = SentRequest::new(request).and_then(|sent| send_message(&mut writer, sent));
    let heard = sent.and_then(|()| interrupt.until_heard(&mut reader));
    if !heard.map_err(|error| lost(&error, true, None))? {
        return Ok(None);
    }
    match receive_message(&CLIENT, &mut reader).map_err(|error| lost(&error, true, None))? {
        Response::Ok(reply) => Ok(Some(reply)),
        Response::Refused(refusal) => Err(refusal),
    }
}

fn connect(instance: &Instance, request: &Request) -> Result<Connection, Failure> {
    let (peer, channel) = peer(instance, request)?;
    let connected = contracts::connect(&channel, peer, &CLIENT, &own());
    connected.map_err(|failure| match failure.code.as_str() {
        "protocol-incompatible" => Failure {
            description: format!(
                "{}; `factory {peer} stop --wait` stops it in another version too",
                failure.description
            ),
            ..failure
        },
        _ => failure,
    })
}

// Gives the connection, or in its place why there is none where no program runs. A connection can meet the end of one
// program while the next takes the socket. Nothing was asked on it yet, so it is made again within a second, which a
// program that hangs has used up already.
fn connect_if_it_runs(
    instance: &Instance,
    request: &Request,
) -> Result<Result<Connection, Failure>, Failure> {
    let (_, channel) = peer(instance, request)?;
    let asked = Instant::now();
    loop {
        let failure = match connect(instance, request) {
            Err(failure) if failure.code.ends_with("-unreachable") => failure,
            connected => return connected.map(Ok),
        };
        if contracts::unserved(&channel) {
            return Ok(Err(failure));
        }
        if asked.elapsed() > Duration::from_secs(1) {
            return Err(failure);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn connect_on_demand(instance: &Instance, request: &Request) -> Result<Connection, Failure> {
    let absent = match connect_if_it_runs(instance, request)? {
        Ok(connection) => return Ok(connection),
        Err(absent) => absent,
    };
    let (peer, _) = peer(instance, request)?;
    let told = if !instance.service(peer).map_err(local)?.is_installed() {
        contracts::not_installed(peer).description
    } else if peer == "engine" {
        return started(instance, peer, request);
    } else {
        "`factory executor start` starts it".into()
    };
    Err(Failure {
        description: format!("{}; {told}", absent.description),
        ..absent
    })
}

// Starts the service of a program that does not run, and gives the connection for the request once the program is ready.
fn started(
    instance: &Instance,
    program: &'static str,
    request: &Request,
) -> Result<Connection, Failure> {
    let service = instance.service(program).map_err(local)?;
    let open = || connect(instance, request);
    service.start(&Mutex::default(), Duration::ZERO, true, open, || None)
}

// The start of a program that does not run by the word of the owner, also of one whose service has failed. `request` is
// one that the program takes: it logs a connection on which none comes as a failure.
pub fn start(
    instance: &Instance,
    program: &'static str,
    request: Request,
) -> Result<(), RequestRefusal> {
    let service = instance.service(program).map_err(local)?;
    if !service.is_installed() {
        return Err(contracts::not_installed(program).into());
    }
    service.reset()?;
    let connection = started(instance, program, &request)?;
    ask(instance, connection, request, &mut None).map(|_| ())
}

// Gives the reply with the connection, on which nothing comes after it but its end.
fn ask(
    instance: &Instance,
    (mut reader, mut writer): Connection,
    request: Request,
    identity: &mut Option<String>,
) -> Result<(Reply, BufReader<UnixStream>), RequestRefusal> {
    let view = changes_nothing(&request);
    let sent = SentRequest::new(request)
        .map_err(|error| local(format!("cannot make the identity of the command: {error}")))?;
    let kept = match &sent.identity {
        Some(identity) => {
            let file = receipts::keep(instance, identity, &sent)?;
            Some((identity.clone(), file))
        }
        None => None,
    };
    identity.clone_from(&sent.identity);
    let answer = match send_message(&mut writer, sent) {
        Ok(()) => receive_message(&CLIENT, &mut reader)
            .map_err(|error| lost(&error, view, identity.as_deref())),
        Err(error) => unsent(&error, view, identity, &mut reader, &writer),
    };
    let uncertain = |refusal: &RequestRefusal| refusal.state.as_deref() == Some("uncertain");
    let answer = answer.and_then(|answer| match answer {
        Response::Ok(reply) => Ok(reply),
        Response::Refused(mut refusal) => {
            if let Some(identity) = identity
                && uncertain(&refusal)
            {
                refusal.description = in_doubt(&refusal.description, identity);
            }
            Err(refusal)
        }
    });
    // its file is held until here
    if let Some((identity, _file)) = kept
        && !answer.as_ref().is_err_and(uncertain)
    {
        receipts::forget(instance, &identity);
    }
    answer.map(|reply| (reply, reader))
}

// The same for a request that starts nothing, or `None` where the program does not run.
pub fn exchange_if_it_runs(
    instance: &Instance,
    request: Request,
) -> Result<Option<(Reply, BufReader<UnixStream>)>, RequestRefusal> {
    let Ok(connection) = connect_if_it_runs(instance, &request)? else {
        return Ok(None);
    };
    let (_, channel) = peer(instance, &request)?;
    let asked = Instant::now();
    // an engine that goes away while it interrupts its sessions has confirmed no end
    let may_be_lost = !matches!(request, Request::InterruptSessions);
    match ask(instance, connection, request, &mut None) {
        Err(failure)
            if may_be_lost
                && failure.code == "connection-lost"
                && contracts::gone(&channel, asked) =>
        {
            Ok(None)
        }
        answer => answer.map(Some),
    }
}

// the version that the program which takes the request tells, also where the two do not work together
pub fn other_version(instance: &Instance, request: &Request) -> Option<String> {
    let (peer, channel) = peer(instance, request).ok()?;
    contracts::peer_version(&channel, peer, &CLIENT, &own())
}

// the process of the program that takes the request, if one still runs
pub fn process(instance: &Instance, request: &Request) -> Result<Option<i32>, Failure> {
    let (_, channel) = peer(instance, request)?;
    contracts::serving_process(&channel)
        .map_err(|error| local(format!("{}: {error}", channel.display())))
}

// Whether a request is a view, which may be sent again whatever became of it.
fn changes_nothing(request: &Request) -> bool {
    matches!(
        request,
        Request::ShowProject { .. }
            | Request::ShowFlow { .. }
            | Request::ListFlows { .. }
            | Request::ListSkills { .. }
            | Request::ListStandingAnswers { .. }
            | Request::ShowWork { .. }
            | Request::ListWorks { .. }
            | Request::ListFiles { .. }
            | Request::ReadFile { .. }
            | Request::UnfinishedFiles { .. }
            | Request::ExportWork { .. }
            | Request::Pending { .. }
            | Request::ListHarnesses
            | Request::ShowHarness { .. }
            | Request::ShowReceipt { .. }
            | Request::CheckReadiness
            | Request::ShowEngine
            | Request::ShowExecutor
    )
}

fn in_doubt(told: &dyn Display, identity: &str) -> String {
    format!(
        "{told}; the command {identity} may or may not have been applied: see factory receipt show {identity}"
    )
}

// the answer to a request did not come, or it breaks the document
pub fn lost(error: &dyn Display, view: bool, identity: Option<&str>) -> RequestRefusal {
    let description = match identity {
        _ if view => error.to_string(),
        None => format!("{error}; the command may or may not have been applied"),
        Some(identity) => in_doubt(error, identity),
    };
    let failure = Failure {
        code: "connection-lost".into(),
        description,
        retry_safe: view,
        problems: Vec::new(),
    };
    RequestRefusal {
        state: identity.map(|_| "uncertain".into()),
        ..failure.into()
    }
}

// Why a request did not go out whole. No peer carries out one of which it has a part.
fn unsent(
    error: &io::Error,
    view: bool,
    identity: &mut Option<String>,
    reader: &mut BufReader<UnixStream>,
    writer: &UnixStream,
) -> Result<Response, RequestRefusal> {
    let failure = if error.kind() == ErrorKind::FileTooLarge {
        local(error.to_string())
    } else {
        // A peer that refuses the request does not take the rest of it, and its answer may be here. One that still
        // waits for the rest reads the end and answers too.
        let _ = writer.shutdown(Shutdown::Write);
        if let Ok(answer @ Response::Refused(_)) = receive_message(&CLIENT, reader) {
            return Ok(answer);
        }
        if view {
            // there was nothing to carry out
            return Err(lost(error, view, None));
        }
        Failure {
            code: "connection-lost".into(),
            description: format!(
                "{error}; the request did not go out whole, so nothing was carried out"
            ),
            retry_safe: true,
            problems: Vec::new(),
        }
    };
    *identity = None;
    Err(failure.into())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::Value;

    use super::*;

    #[test]
    fn the_requests_that_show_something_are_the_views_and_no_other_is() {
        let major = CLIENT.protocol.major;
        // a minor without a new request has none of them
        let examples = (0..=CLIENT.protocol.max).filter_map(|minor| {
            let root = env!("CARGO_MANIFEST_DIR");
            let examples = "../../crates/contracts/examples/client";
            fs::read_dir(format!("{root}/{examples}/{major}.{minor}/valid")).ok()
        });
        let mut met = 0;
        for file in examples.flatten() {
            let file = file.unwrap().path();
            let name = file.file_name().unwrap().to_str().unwrap();
            if !name.starts_with("Request.") {
                continue;
            }
            let example = fs::read(&file).unwrap();
            let command = serde_json::from_slice::<Value>(&example).unwrap()["command"].take();
            let command = command.as_str().unwrap();
            let view = command.starts_with("show-")
                || command.starts_with("list-")
                || [
                    "check-readiness",
                    "export-work",
                    "pending",
                    "read-file",
                    "unfinished-files",
                ]
                .contains(&command);
            let request = serde_json::from_slice(&example).unwrap();
            assert_eq!(changes_nothing(&request), view, "{command}");
            met += 1;
        }
        assert_ne!(met, 0, "no example of a request was found");
    }

    #[test]
    fn a_line_past_the_limit_is_told_by_the_client_itself_and_any_other_failure_by_the_peer() {
        let refusal: RequestRefusal = local("the refusal of the peer".into()).into();
        let error = |kind| io::Error::new(kind, "the line");
        let broken = Failure {
            code: "connection-lost".into(),
            description: "the line; the request did not go out whole, so nothing was carried out"
                .into(),
            retry_safe: true,
            problems: Vec::new(),
        };
        for (kind, answer, view, told, stays) in [
            (
                ErrorKind::FileTooLarge,
                Some(&refusal),
                false,
                Err(local("the line".into()).into()),
                false,
            ),
            (
                ErrorKind::BrokenPipe,
                Some(&refusal),
                false,
                Ok(Response::Refused(refusal.clone())),
                true,
            ),
            (
                ErrorKind::BrokenPipe,
                None,
                false,
                Err(broken.into()),
                false,
            ),
            (
                ErrorKind::BrokenPipe,
                None,
                true,
                Err(lost(&"the line", true, None)),
                false,
            ),
        ] {
            let (writer, mut peer) = UnixStream::pair().unwrap();
            if let Some(answer) = answer {
                contracts::write_message(&mut peer, &Response::Refused(answer.clone())).unwrap();
            }
            drop(peer);
            let mut reader = BufReader::new(writer.try_clone().unwrap());
            let mut identity = (!view).then(|| "9f2c".to_string());
            let answer = unsent(&error(kind), view, &mut identity, &mut reader, &writer);
            assert_eq!(answer, told);
            assert_eq!(identity.is_some(), stays);
        }
    }
}
