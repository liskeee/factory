use std::process::ExitCode;

fn main() -> ExitCode {
    if let Some(argument) = std::env::args_os().nth(1) {
        let argument = contracts::escaped(&argument.to_string_lossy());
        contracts::log(&format!(
            "factory-engine: unexpected `{argument}`: the program takes no argument"
        ));
        return ExitCode::from(2);
    }
    let ended = contracts::Instance::from_env().and_then(|instance| {
        // before a client can reach the engine, so that the signal never ends one that serves
        let stop_asked = contracts::end_signal().map_err(|error| error.to_string())?;
        let options = factory_engine::Options::of(&instance)?;
        let executor = factory_engine::LocalExecutor::from_env(
            instance.executor_channel_path()?,
            instance.state()?,
            options.instance.clone(),
        )?;
        let engine = factory_engine::start(options, executor).map_err(|error| error.to_string())?;
        let stopping = engine.clone();
        std::thread::spawn(move || {
            stop_asked();
            stopping.stop();
        });
        engine.wait()
    });
    match ended {
        // the supervision starts an engine again that ends with any other status
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // an error of the store takes several lines or quotes its log
            let error = contracts::escaped(&error);
            contracts::log(&format!("factory-engine: {error}"));
            ExitCode::FAILURE
        }
    }
}
