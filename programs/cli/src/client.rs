use std::io::BufReader;
use std::os::unix::net::UnixStream;

use contracts::{CLIENT, Failure, Instance, Reply, Request, Response, read_message, write_message};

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

// The location of a harness program and the readiness check go to the executor of this machine and never to the engine.
pub fn send(instance: &Instance, request: Request) -> Result<Reply, Failure> {
    exchange(instance, request).map(|(reply, _)| reply)
}

// The same with the connection, on which nothing comes after the reply but its end.
pub fn exchange(
    instance: &Instance,
    request: Request,
) -> Result<(Reply, BufReader<UnixStream>), Failure> {
    let (peer, channel) = match request {
        Request::NameHarnessProgram { .. }
        | Request::ShowHarnessProgram { .. }
        | Request::CheckReadiness => ("executor", instance.executor_control_channel_path()),
        _ => ("engine", instance.channel_path()),
    };
    let own = CLIENT.hello("factory", env!("CARGO_PKG_VERSION"));
    let channel = channel.map_err(local)?;
    let (mut reader, mut writer) = contracts::connect(&channel, peer, &CLIENT, &own)?;
    let lost = |error: String| Failure {
        code: "connection-lost".into(),
        description: format!("{error}; the command may or may not have been applied"),
        retry_safe: false,
        problems: Vec::new(),
    };
    write_message(&mut writer, &request).map_err(|error| lost(error.to_string()))?;
    match read_message::<Response>(&mut reader).map_err(|error| lost(error.to_string()))? {
        Response::Ok(reply) => Ok((reply, reader)),
        Response::Refused(failure) => Err(failure),
    }
}
