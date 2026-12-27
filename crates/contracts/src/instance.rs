use std::collections::HashMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use crate::Service;

// An installation of the factory on this machine, by the environment that a program started with. Every program takes
// the places and the names of an installation from here alone, so that all of them mean the same one.
pub struct Instance {
    // `None` for the default one
    name: Option<String>,
    environment: HashMap<OsString, OsString>,
}

impl Instance {
    pub fn from_env() -> Result<Instance, String> {
        Instance::of(env::vars_os().collect())
    }

    fn of(environment: HashMap<OsString, OsString>) -> Result<Instance, String> {
        let mut instance = Instance {
            name: None,
            environment,
        };
        if let Some(value) = instance.variable("FACTORY_INSTANCE") {
            let name = value.to_str().filter(|name| names_an_instance(name));
            let name = name.ok_or_else(|| {
                format!(
                    "FACTORY_INSTANCE is `{}`, which is no name of an instance: a name has 1 to 32 characters of a to z, 0 to 9 and `-`, begins with a letter or a digit and is not `main`",
                    crate::escaped(&value.to_string_lossy())
                )
            })?;
            instance.name = Some(name.to_string());
        }
        Ok(instance)
    }

    // as the branch of a work carries it, where the default instance is `main`
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or("main")
    }

    pub fn home(&self) -> Result<PathBuf, String> {
        let home = self.environment.get(OsStr::new("HOME"));
        absolute("HOME", home.ok_or("HOME is not set")?)
    }

    pub fn data(&self) -> Result<PathBuf, String> {
        self.directory("XDG_DATA_HOME", ".local/share")
    }

    pub fn state(&self) -> Result<PathBuf, String> {
        self.directory("XDG_STATE_HOME", ".local/state")
    }

    pub fn configuration(&self) -> Result<PathBuf, String> {
        self.directory("XDG_CONFIG_HOME", ".config")
    }

    // the programs of an installation
    pub fn components(&self) -> Result<PathBuf, String> {
        Ok(self.data()?.join("components"))
    }

    // where the service manager of the user finds a unit, also beside an XDG_CONFIG_HOME that only a shell may know
    pub fn units(&self) -> Result<PathBuf, String> {
        Ok(self.home()?.join(".config/systemd/user"))
    }

    pub fn store(&self) -> Result<PathBuf, String> {
        Ok(self.data()?.join("workspace"))
    }

    // held by the engine for as long as it runs
    pub fn store_lock(&self) -> Result<PathBuf, String> {
        Ok(self.store()?.join(".git/factory.lock"))
    }

    // held by the executor for as long as it runs
    pub fn executor_lock(&self) -> Result<PathBuf, String> {
        Ok(self.state()?.join("executor.lock"))
    }

    pub fn channel_path(&self) -> Result<PathBuf, String> {
        Ok(self.channels()?.join("engine.sock"))
    }

    pub fn executor_channel_path(&self) -> Result<PathBuf, String> {
        Ok(self.channels()?.join("executor.sock"))
    }

    pub fn executor_control_channel_path(&self) -> Result<PathBuf, String> {
        Ok(self.channels()?.join("executor-control.sock"))
    }

    // the unit of the `engine` or of the `executor`
    pub fn unit(&self, program: &str) -> String {
        format!("{}-{program}.service", self.stem())
    }

    pub fn service(&self, program: &'static str) -> Result<Service, String> {
        Ok(Service::new(
            program,
            self.units()?.join(self.unit(program)),
        ))
    }

    // the name of each directory of the instance, with which its units begin
    fn stem(&self) -> String {
        match &self.name {
            Some(name) => format!("factory-{name}"),
            None => "factory".into(),
        }
    }

    fn channels(&self) -> Result<PathBuf, String> {
        let runtime = self
            .variable("XDG_RUNTIME_DIR")
            .ok_or("XDG_RUNTIME_DIR is not set, so the private local channel has no place")?;
        Ok(absolute("XDG_RUNTIME_DIR", runtime)?.join(self.stem()))
    }

    // below the directory that the variable names, or below its default in the home
    fn directory(&self, variable: &str, default: &str) -> Result<PathBuf, String> {
        let base = match self.variable(variable) {
            Some(value) => absolute(variable, value)?,
            None => self.home()?.join(default),
        };
        Ok(base.join(self.stem()))
    }

    // an empty one stands for one that is not there
    pub fn variable(&self, name: &str) -> Option<&OsString> {
        let value = self.environment.get(OsStr::new(name));
        value.filter(|value| !value.is_empty())
    }
}

fn names_an_instance(name: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-';
    name.bytes().all(plain) && name.len() <= 32 && !name.starts_with('-') && name != "main"
}

// a relative path would name another place in each directory that a program is started in
fn absolute(variable: &str, value: &OsStr) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    match path.is_absolute() {
        true => Ok(path),
        false => Err(format!(
            "{variable} is `{}`, which is no absolute path",
            crate::escaped(&value.to_string_lossy())
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStrExt;

    use super::*;

    fn instance(variables: &[(&str, &str)]) -> Instance {
        let variables = variables
            .iter()
            .map(|(name, value)| (name.into(), value.into()));
        Instance::of(variables.collect()).ok().unwrap()
    }

    #[test]
    fn a_name_has_1_to_32_lower_case_letters_digits_and_hyphens_and_is_not_main() {
        let named = |value: &[u8]| {
            let value = OsStr::from_bytes(value).to_os_string();
            Instance::of(HashMap::from([("FACTORY_INSTANCE".into(), value)]))
                .map(|instance| instance.name().to_string())
        };
        let longest = "a".repeat(32);
        for name in ["a", "dev", "7", "2-b-", "mains", &longest] {
            assert_eq!(named(name.as_bytes()), Ok(name.to_string()));
        }
        let too_long = "a".repeat(33);
        for name in [
            "main", "Main", "a_b", "-a", "a.b", "a b", "../a", "ą", &too_long,
        ] {
            let refused = named(name.as_bytes()).unwrap_err();
            let told = format!("FACTORY_INSTANCE is `{name}`, which is no name of an instance: ");
            assert!(refused.starts_with(&told), "{refused}");
        }
        let refused = named(b"a\xff\x1b[2J").unwrap_err();
        let told = "FACTORY_INSTANCE is `a\u{fffd}\\u{1b}[2J`, which is ";
        assert!(refused.starts_with(told), "{refused}");
        assert_eq!(named(b""), Ok("main".into()));
        assert_eq!(instance(&[]).name(), "main");
    }

    #[test]
    fn the_name_stands_in_every_place_and_unit_of_an_instance() {
        let places = |variables: &[(&str, &str)]| {
            let instance = instance(variables);
            let paths = [
                instance.data(),
                instance.state(),
                instance.configuration(),
                instance.components(),
                instance.store_lock(),
                instance.executor_lock(),
                instance.channel_path(),
                instance.executor_channel_path(),
                instance.executor_control_channel_path(),
            ];
            let mut places =
                Vec::from(paths.map(|path| path.unwrap().into_os_string().into_string().unwrap()));
            places.extend(["engine", "executor"].map(|program| instance.unit(program)));
            places
        };
        let in_home = |stem: &str| {
            [
                format!("/home/owner/.local/share/{stem}"),
                format!("/home/owner/.local/state/{stem}"),
                format!("/home/owner/.config/{stem}"),
                format!("/home/owner/.local/share/{stem}/components"),
                format!("/home/owner/.local/share/{stem}/workspace/.git/factory.lock"),
                format!("/home/owner/.local/state/{stem}/executor.lock"),
                format!("/run/user/1000/{stem}/engine.sock"),
                format!("/run/user/1000/{stem}/executor.sock"),
                format!("/run/user/1000/{stem}/executor-control.sock"),
                format!("{stem}-engine.service"),
                format!("{stem}-executor.service"),
            ]
        };
        let named = [
            "/data/factory-dev",
            "/state/factory-dev",
            "/config/factory-dev",
            "/data/factory-dev/components",
            "/data/factory-dev/workspace/.git/factory.lock",
            "/state/factory-dev/executor.lock",
            "/run/user/1000/factory-dev/engine.sock",
            "/run/user/1000/factory-dev/executor.sock",
            "/run/user/1000/factory-dev/executor-control.sock",
            "factory-dev-engine.service",
            "factory-dev-executor.service",
        ];
        let runtime = ("XDG_RUNTIME_DIR", "/run/user/1000");
        let home = [("HOME", "/home/owner"), runtime];
        let empty = ["XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME"].map(|name| (name, ""));
        let set = [
            ("XDG_DATA_HOME", "/data"),
            ("XDG_STATE_HOME", "/state"),
            ("XDG_CONFIG_HOME", "/config"),
        ];
        let dev = [("FACTORY_INSTANCE", "dev")];
        assert_eq!(places(&home), in_home("factory"));
        assert_eq!(places(&[&home[..], &empty].concat()), in_home("factory"));
        assert_eq!(places(&[&home[..], &dev].concat()), in_home("factory-dev"));
        // no home is needed where every directory has a variable of its own
        assert_eq!(places(&[&[runtime][..], &set, &dev].concat()), named);
        // the units of every instance lie in the home, whatever the variables say
        let units = instance(&[&home[..], &set, &dev].concat()).units();
        assert_eq!(units, Ok("/home/owner/.config/systemd/user".into()));
    }

    #[test]
    fn a_variable_that_gives_no_place_is_named_by_what_needs_it_alone() {
        type Case<'a> = (
            &'a [(&'a str, &'a str)],
            fn(&Instance) -> Result<PathBuf, String>,
            String,
        );
        let relative = |variable: &str, value: &str| {
            format!("{variable} is `{value}`, which is no absolute path")
        };
        let no_channel = "XDG_RUNTIME_DIR is not set, so the private local channel has no place";
        let cases: [Case; 10] = [
            (&[], Instance::home, "HOME is not set".into()),
            (&[], Instance::data, "HOME is not set".into()),
            (&[("HOME", "")], Instance::state, relative("HOME", "")),
            (
                &[("HOME", "owner")],
                Instance::configuration,
                relative("HOME", "owner"),
            ),
            (
                &[("XDG_DATA_HOME", "data")],
                Instance::data,
                relative("XDG_DATA_HOME", "data"),
            ),
            (
                &[("XDG_STATE_HOME", "./state")],
                Instance::state,
                relative("XDG_STATE_HOME", "./state"),
            ),
            (
                &[("XDG_CONFIG_HOME", "~/.config")],
                Instance::configuration,
                relative("XDG_CONFIG_HOME", "~/.config"),
            ),
            (&[], Instance::channel_path, no_channel.into()),
            (
                &[("XDG_RUNTIME_DIR", "")],
                Instance::executor_channel_path,
                no_channel.into(),
            ),
            (
                &[("XDG_RUNTIME_DIR", "run")],
                Instance::executor_control_channel_path,
                relative("XDG_RUNTIME_DIR", "run"),
            ),
        ];
        for (variables, place, told) in cases {
            assert_eq!(place(&instance(variables)), Err(told));
        }
        // and by nothing else: a place whose own variable is right is found
        let instance = instance(&[
            ("HOME", ""),
            ("XDG_STATE_HOME", "/state"),
            ("XDG_DATA_HOME", "data"),
        ]);
        assert_eq!(instance.state(), Ok("/state/factory".into()));
    }
}
