use std::process::ExitCode;

fn main() -> ExitCode {
    let started = factory_engine::Options::from_env().and_then(|options| {
        let executor = factory_engine::LocalExecutor::from_env(
            contracts::executor_channel_path()?,
            options.instance.clone(),
        );
        factory_engine::start(options, executor).map_err(|error| error.to_string())
    });
    match started {
        Ok(engine) => {
            // over only where the thread that takes the clients died
            engine.wait();
            ExitCode::FAILURE
        }
        Err(error) => {
            contracts::log(&format!("factory-engine: {error}"));
            ExitCode::FAILURE
        }
    }
}
