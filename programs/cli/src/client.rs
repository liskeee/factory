use std::io::BufReader;
use std::os::unix::net::UnixStream;
use std::path::Path;

use contracts::{
    Failure, Greeting, Hello, Instance, MachineGreeting, ProtocolRange, Reply, Request, Response,
    read_message, write_message,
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

fn unreachable(code: &str) -> impl Fn(String) -> Failure + '_ {
    move |description| Failure {
        code: code.into(),
        description,
        retry_safe: true,
        problems: Vec::new(),
    }
}

// The location of a harness program and the readiness check go to the executor of this machine and never to the engine.
pub fn send(instance: &Instance, request: Request) -> Result<Reply, Failure> {
    match request {
        Request::NameHarnessProgram { .. }
        | Request::ShowHarnessProgram { .. }
        | Request::CheckReadiness => {
            let unreachable = unreachable("executor-unreachable");
            let channel = instance.executor_control_channel_path().map_err(local)?;
            exchange(
                &channel,
                request,
                "executor",
                &unreachable,
                |reader| match read_message(reader)
                    .map_err(|error| unreachable(error.to_string()))?
                {
                    MachineGreeting::Welcome { .. } => Ok(()),
                    MachineGreeting::Refused(failure) => Err(failure),
                },
            )
        }
        request => {
            let unreachable = unreachable("engine-unreachable");
            let channel = instance.channel_path().map_err(local)?;
            exchange(
                &channel,
                request,
                "engine",
                &unreachable,
                |reader| match read_message(reader)
                    .map_err(|error| unreachable(error.to_string()))?
                {
                    Greeting::Welcome { .. } => Ok(()),
                    Greeting::Refused(failure) => Err(failure),
                },
            )
        }
    }
}

// `welcomed` reads the greeting of the peer
fn exchange(
    channel: &Path,
    request: Request,
    peer: &str,
    unreachable: &impl Fn(String) -> Failure,
    welcomed: impl FnOnce(&mut BufReader<UnixStream>) -> Result<(), Failure>,
) -> Result<Reply, Failure> {
    let stream = UnixStream::connect(channel)
        .map_err(|error| unreachable(format!("no {peer} at {}: {error}", channel.display())))?;
    contracts::verify_peer(&stream).map_err(|error| Failure {
        code: "foreign-peer".into(),
        description: error.to_string(),
        retry_safe: false,
        problems: Vec::new(),
    })?;
    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|error| unreachable(error.to_string()))?,
    );
    let mut writer = stream;
    let hello = Hello {
        component: "factory".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        protocol: ProtocolRange::supported(),
    };
    let lost = |error: String| Failure {
        code: "connection-lost".into(),
        description: format!("{error}; the command may or may not have been applied"),
        retry_safe: false,
        problems: Vec::new(),
    };
    write_message(&mut writer, &hello).map_err(|error| unreachable(error.to_string()))?;
    welcomed(&mut reader)?;
    write_message(&mut writer, &request).map_err(|error| lost(error.to_string()))?;
    match read_message::<Response>(&mut reader).map_err(|error| lost(error.to_string()))? {
        Response::Ok(reply) => Ok(reply),
        Response::Refused(failure) => Err(failure),
    }
}
