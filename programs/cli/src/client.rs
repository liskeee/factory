use std::io::{self, BufReader, ErrorKind};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use contracts::{CLIENT, Failure, Instance, Reply, Request, Response, read_message, send_request};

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

pub fn send(instance: &Instance, request: Request) -> Result<Reply, Failure> {
    exchange(instance, request).map(|(reply, _)| reply)
}

// The same with the connection, on which nothing comes after the reply but its end.
pub fn exchange(
    instance: &Instance,
    request: Request,
) -> Result<(Reply, BufReader<UnixStream>), Failure> {
    let (peer, channel) = peer(instance, &request)?;
    let own = CLIENT.hello("factory", env!("CARGO_PKG_VERSION"));
    let (mut reader, mut writer) = contracts::connect(&channel, peer, &CLIENT, &own)?;
    if let Err(error) = send_request(&mut writer, request) {
        return Err(unsent(&error, &mut reader, &writer));
    }
    match read_message::<Response>(&mut reader).map_err(|error| lost(error.to_string()))? {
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

fn lost(error: String) -> Failure {
    Failure {
        code: "connection-lost".into(),
        description: format!("{error}; the command may or may not have been applied"),
        retry_safe: false,
        problems: Vec::new(),
    }
}

// Why a request did not go out whole.
fn unsent(error: &io::Error, reader: &mut BufReader<UnixStream>, writer: &UnixStream) -> Failure {
    if error.kind() == ErrorKind::FileTooLarge {
        return local(error.to_string());
    }
    // A peer that refuses the request does not take the rest of it, and its answer may be here. One that still waits
    // for the rest reads the end and answers too.
    let _ = writer.shutdown(Shutdown::Write);
    match read_message::<Response>(reader) {
        Ok(Response::Refused(failure)) => failure,
        _ => lost(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_past_the_limit_is_told_by_the_client_itself_and_any_other_failure_by_the_peer() {
        let refusal = Failure {
            code: "invalid-request".into(),
            ..local("the refusal of the peer".into())
        };
        for (kind, told) in [
            (ErrorKind::FileTooLarge, local("the line".into())),
            (ErrorKind::BrokenPipe, refusal.clone()),
        ] {
            let (writer, mut peer) = UnixStream::pair().unwrap();
            contracts::write_message(&mut peer, &Response::Refused(refusal.clone())).unwrap();
            let mut reader = BufReader::new(writer.try_clone().unwrap());
            let error = io::Error::new(kind, "the line");
            assert_eq!(unsent(&error, &mut reader, &writer), told);
        }
    }
}
