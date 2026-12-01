use std::io::BufReader;
use std::os::unix::net::UnixStream;

use contracts::{
    Failure, Greeting, Hello, ProtocolRange, Reply, Request, Response, channel_path, read_message,
    write_message,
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

fn unreachable(description: String) -> Failure {
    Failure {
        code: "engine-unreachable".into(),
        description,
        retry_safe: true,
        problems: Vec::new(),
    }
}

pub fn send(request: Request) -> Result<Reply, Failure> {
    let channel = channel_path().map_err(unreachable)?;
    let stream = UnixStream::connect(&channel)
        .map_err(|error| unreachable(format!("no engine at {}: {error}", channel.display())))?;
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
    match read_message::<Greeting>(&mut reader).map_err(|error| unreachable(error.to_string()))? {
        Greeting::Welcome { .. } => {}
        Greeting::Refused(failure) => return Err(failure),
    }
    write_message(&mut writer, &request).map_err(|error| lost(error.to_string()))?;
    match read_message::<Response>(&mut reader).map_err(|error| lost(error.to_string()))? {
        Response::Ok(reply) => Ok(reply),
        Response::Refused(failure) => Err(failure),
    }
}
