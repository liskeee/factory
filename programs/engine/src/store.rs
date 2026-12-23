use domain::Event;

pub struct GitStore(pub workspace::Store);

impl workflow::Store for GitStore {
    fn records(&self) -> Result<Vec<(u64, u64, Event)>, String> {
        self.0.records().map_err(|error| error.to_string())
    }

    fn read(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        self.0.read(path).map_err(|error| error.to_string())
    }

    fn read_at(&self, record: u64, path: &str) -> Result<Option<Vec<u8>>, String> {
        self.0
            .read_at(record, path)
            .map_err(|error| error.to_string())
    }

    fn list(&self, directory: &str) -> Result<Vec<String>, String> {
        self.0.list(directory).map_err(|error| error.to_string())
    }

    fn record(
        &self,
        files: &[(String, Vec<u8>)],
        removed: &[String],
        events: &[Event],
        message: &str,
    ) -> Result<(), String> {
        self.0
            .record(files, removed, events, message)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
}
