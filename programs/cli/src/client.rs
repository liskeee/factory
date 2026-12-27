use std::fmt::Display;
use std::io::{self, BufReader, ErrorKind};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use contracts::{
    CLIENT, Failure, Hello, Instance, Reply, Request, Response, SentRequest, receive_message,
    send_message,
};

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

pub fn send(instance: &Instance, request: Request) -> Result<Reply, Failure> {
    exchange(instance, request).map(|(reply, _)| reply)
}

// The same with the connection, on which nothing comes after the reply but its end.
pub fn exchange(
    instance: &Instance,
    request: Request,
) -> Result<(Reply, BufReader<UnixStream>), Failure> {
    let (peer, channel) = peer(instance, &request)?;
    let (mut reader, mut writer) = contracts::connect(&channel, peer, &CLIENT, &own())?;
    let view = changes_nothing(&request);
    let request = SentRequest::new(request)
        .map_err(|error| local(format!("cannot make the identity of the command: {error}")))?;
    if let Err(error) = send_message(&mut writer, request) {
        return Err(unsent(&error, view, &mut reader, &writer));
    }
    match receive_message(&CLIENT, &mut reader).map_err(|error| lost(&error, view))? {
        Response::Ok(reply) => Ok((reply, reader)),
        Response::Refused(failure) => Err(failure),
    }
}

// The same, or `None` where the program does not run.
pub fn exchange_if_it_runs(
    instance: &Instance,
    request: Request,
) -> Result<Option<(Reply, BufReader<UnixStream>)>, Failure> {
    let (_, channel) = peer(instance, &request)?;
    let start = Instant::now();
    let failure = match exchange(instance, request) {
        Err(failure)
            if matches!(
                failure.code.as_str(),
                "engine-unreachable" | "executor-unreachable" | "connection-lost"
            ) =>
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
pub fn lost(error: &dyn Display, view: bool) -> Failure {
    let description = match view {
        true => error.to_string(),
        false => format!("{error}; the command may or may not have been applied"),
    };
    Failure {
        code: "connection-lost".into(),
        description,
        retry_safe: view,
        problems: Vec::new(),
    }
}

// Why a request did not go out whole.
fn unsent(
    error: &io::Error,
    view: bool,
    reader: &mut BufReader<UnixStream>,
    writer: &UnixStream,
) -> Failure {
    if error.kind() == ErrorKind::FileTooLarge {
        return local(error.to_string());
    }
    // A peer that refuses the request does not take the rest of it, and its answer may be here. One that still waits
    // for the rest reads the end and answers too.
    let _ = writer.shutdown(Shutdown::Write);
    match receive_message(&CLIENT, reader) {
        Ok(Response::Refused(failure)) => failure,
        _ => lost(error, view),
    }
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
        let refusal = Failure {
            code: "invalid-request".into(),
            ..local("the refusal of the peer".into())
        };
        let error = |kind| io::Error::new(kind, "the line");
        let broken = error(ErrorKind::BrokenPipe);
        for (kind, answer, view, told) in [
            (
                ErrorKind::FileTooLarge,
                Some(&refusal),
                false,
                local("the line".into()),
            ),
            (
                ErrorKind::BrokenPipe,
                Some(&refusal),
                false,
                refusal.clone(),
            ),
            (ErrorKind::BrokenPipe, None, false, lost(&broken, false)),
            (ErrorKind::BrokenPipe, None, true, lost(&broken, true)),
        ] {
            let (writer, mut peer) = UnixStream::pair().unwrap();
            if let Some(answer) = answer {
                contracts::write_message(&mut peer, &Response::Refused(answer.clone())).unwrap();
            }
            drop(peer);
            let mut reader = BufReader::new(writer.try_clone().unwrap());
            assert_eq!(unsent(&error(kind), view, &mut reader, &writer), told);
        }
    }
}
