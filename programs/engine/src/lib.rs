mod core;
mod executor;
mod findings;
mod restore;
mod server;
mod store;
mod views;

pub use executor::LocalExecutor;
pub use restore::restore;
pub use server::{Engine, Options, VERSION, start};

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::thread::{self, ThreadId};

    // the root of a test, which the test makes and removes
    pub fn root(name: &str) -> PathBuf {
        // all tests run in one process, so a second of the same name would remove the root of the first as it runs; each
        // has a thread of its own, and may take its root again
        static TAKEN: Mutex<BTreeMap<String, ThreadId>> = Mutex::new(BTreeMap::new());
        let own = thread::current().id();
        let first = *TAKEN.lock().unwrap().entry(name.into()).or_insert(own);
        assert_eq!(first, own, "two tests take the root {name}");
        std::env::temp_dir().join(format!("factory-engine-{name}-{}", std::process::id()))
    }
}
