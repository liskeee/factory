use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    match &arguments[..] {
        [] => run(),
        [mode, file] if mode == "restore" => restore(Path::new(file)),
        [unexpected, rest @ ..] => {
            // a restore takes the first file
            let unexpected = match rest.get(1) {
                Some(surplus) if unexpected == "restore" => surplus,
                _ => unexpected,
            };
            let argument = contracts::escaped(&unexpected.to_string_lossy());
            contracts::log(&format!(
                "factory-engine: unexpected `{argument}`: the program takes no argument but `restore <file>`"
            ));
            ExitCode::from(2)
        }
    }
}

// What `factory restore` starts. The one line on standard output is its answer: where the replaced data is, or the
// failure.
fn restore(file: &Path) -> ExitCode {
    let restored = factory_engine::restore(file);
    let told = serde_json::to_string(&restored).map_err(std::io::Error::from);
    let told = told.and_then(|told| writeln!(std::io::stdout(), "{told}"));
    match restored.is_ok() && told.is_ok() {
        true => ExitCode::SUCCESS,
        false => ExitCode::FAILURE,
    }
}

fn run() -> ExitCode {
    let ended = contracts::Instance::from_env().and_then(|instance| {
        // before a client can reach the engine, so that the signal never ends one that serves
        let stop_asked = contracts::end_signal().map_err(|error| error.to_string())?;
        let options = factory_engine::Options::of(&instance)?;
        let executor = factory_engine::LocalExecutor::from_env(
            instance.executor_channel_path()?,
            instance.state()?,
            instance.service("executor")?,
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
