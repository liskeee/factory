use std::fmt::Display;
use std::io::{self, BufReader, ErrorKind};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use contracts::{
    CLIENT, Failure, Hello, Instance, Reply, Request, RequestRefusal, Response, SentRequest,
    receive_message, send_message,
};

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

pub fn send(instance: &Instance, request: Request) -> Result<Reply, RequestRefusal> {
    exchange(instance, request, &mut None).map(|(reply, _)| reply)
}

// The same with the connection, on which nothing comes after the reply but its end. `identity` becomes that of a command
// that changes the store as the command leaves this program.
pub fn exchange(
    instance: &Instance,
    request: Request,
    identity: &mut Option<String>,
) -> Result<(Reply, BufReader<UnixStream>), RequestRefusal> {
    let (peer, channel) = peer(instance, &request)?;
    let (mut reader, mut writer) = contracts::connect(&channel, peer, &CLIENT, &own())?;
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
    let answer = answer.and_then(|answer| match answer {
        Response::Ok(reply) => Ok(reply),
        Response::Refused(refusal) => Err(refusal),
    });
    let uncertain = |refusal: &RequestRefusal| refusal.state.as_deref() == Some("uncertain");
    // its file is held until here
    if let Some((identity, _file)) = kept
        && !answer.as_ref().is_err_and(uncertain)
    {
        receipts::forget(instance, &identity);
    }
    answer.map(|reply| (reply, reader))
}

// The same, or `None` where the program does not run.
pub fn exchange_if_it_runs(
    instance: &Instance,
    request: Request,
) -> Result<Option<(Reply, BufReader<UnixStream>)>, RequestRefusal> {
    let (_, channel) = peer(instance, &request)?;
    let start = Instant::now();
    // an engine that goes away while it interrupts its sessions has confirmed no end
    let may_be_lost = !matches!(request, Request::InterruptSessions);
    let failure = match exchange(instance, request, &mut None) {
        Err(failure)
            if match failure.code.as_str() {
                "engine-unreachable" | "executor-unreachable" => true,
                "connection-lost" => may_be_lost,
                _ => false,
            } =>
        {
            failure
        }
        asked => return asked.map(Some),
    };
    // One that ends in this moment closes the connection with no reply, and the socket on which it listens a moment
    // later. One that hangs has used up the second already.
    while !contracts::unserved(&channel) {
        if start.elapsed() > Duration::from_secs(1) {
            return Err(failure);
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(None)
}

// the version that the program which takes the request tells, also where the two do not work together
pub fn other_version(instance: &Instance, request: &Request) -> Option<String> {
    let (peer, channel) = peer(instance, request).ok()?;
    contracts::peer_version(&channel, peer, &CLIENT, &own())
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

// the answer to a request did not come, or it breaks the document
pub fn lost(error: &dyn Display, view: bool, identity: Option<&str>) -> RequestRefusal {
    let description = match identity {
        _ if view => error.to_string(),
        None => format!("{error}; the command may or may not have been applied"),
        Some(identity) => format!(
            "{error}; the command {identity} may or may not have been applied: see factory receipt show {identity}"
        ),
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
            // `wait-lost` quotes it beside a command that was carried out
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
        let examples = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/contracts/examples/client/23.0/valid"
        );
        for file in fs::read_dir(examples).unwrap() {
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
        }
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
