use std::process::ExitCode;

fn main() -> ExitCode {
    if let Some(argument) = std::env::args_os().nth(1) {
        let argument = contracts::escaped(&argument.to_string_lossy());
        contracts::log(&format!(
            "factory-engine: unexpected `{argument}`: the program takes no argument"
        ));
        return ExitCode::from(2);
    }
    let started = contracts::Instance::from_env().and_then(|instance| {
        let options = factory_engine::Options::of(&instance)?;
        let executor = factory_engine::LocalExecutor::from_env(
            instance.executor_channel_path()?,
            options.instance.clone(),
        )?;
        factory_engine::start(options, executor).map_err(|error| error.to_string())
    });
    match started {
        Ok(engine) => {
            // over only where the thread that takes the clients died
            engine.wait();
            ExitCode::FAILURE
        }
        Err(error) => {
            // an error of the store takes several lines or quotes its log
            let error = contracts::escaped(&error);
            contracts::log(&format!("factory-engine: {error}"));
            ExitCode::FAILURE
        }
    }
}
