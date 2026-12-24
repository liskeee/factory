use contracts::{
    Failure, Hello, Instance, ProtocolRange, Reply, Request, Response, read_message, write_message,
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

// The location of a harness program and the readiness check go to the executor of this machine and never to the engine.
pub fn send(instance: &Instance, request: Request) -> Result<Reply, Failure> {
    let (peer, channel) = match request {
        Request::NameHarnessProgram { .. }
        | Request::ShowHarnessProgram { .. }
        | Request::CheckReadiness => ("executor", instance.executor_control_channel_path()),
        _ => ("engine", instance.channel_path()),
    };
    let hello = Hello {
        component: "factory".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        protocol: ProtocolRange::supported(),
    };
    let (mut reader, mut writer) = contracts::connect(&channel.map_err(local)?, peer, &hello)?;
    let lost = |error: String| Failure {
        code: "connection-lost".into(),
        description: format!("{error}; the command may or may not have been applied"),
        retry_safe: false,
        problems: Vec::new(),
    };
    write_message(&mut writer, &request).map_err(|error| lost(error.to_string()))?;
    match read_message::<Response>(&mut reader).map_err(|error| lost(error.to_string()))? {
        Response::Ok(reply) => Ok(reply),
        Response::Refused(failure) => Err(failure),
    }
}
