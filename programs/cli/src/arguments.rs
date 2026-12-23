pub struct Arguments {
    rest: Vec<String>,
}

impl Arguments {
    pub fn new(rest: Vec<String>) -> Arguments {
        Arguments { rest }
    }

    pub fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    // takes the first one alone: a flag given twice leaves a surplus argument on the line
    pub fn flag(&mut self, name: &str) -> bool {
        let at = self.rest.iter().position(|argument| argument == name);
        at.map(|at| self.rest.remove(at)).is_some()
    }

    pub fn option(&mut self, name: &str) -> Option<String> {
        let index = self.rest.iter().position(|argument| argument == name)?;
        if index + 1 >= self.rest.len() {
            return None;
        }
        self.rest.remove(index);
        Some(self.rest.remove(index))
    }

    pub fn all(&mut self, name: &str) -> Vec<String> {
        let mut values = Vec::new();
        while let Some(value) = self.option(name) {
            values.push(value);
        }
        values
    }

    pub fn word(&mut self, what: &str) -> Result<String, String> {
        match self.rest.first() {
            Some(first) if !first.starts_with("--") => Ok(self.rest.remove(0)),
            Some(first) => Err(format!("expected {what}, found `{first}`")),
            None => Err(format!("expected {what}")),
        }
    }

    // every word left, for a command that states a whole list
    pub fn words(&mut self) -> Vec<String> {
        let mut words = Vec::new();
        while let Ok(word) = self.word("") {
            words.push(word);
        }
        words
    }

    pub fn number(&mut self, what: &str) -> Result<u32, String> {
        let word = self.word(what)?;
        word.parse()
            .map_err(|_| format!("expected {what}, found `{word}`"))
    }

    pub fn expect(&mut self, word: &str) -> Result<(), String> {
        match self.word(&format!("`{word}`"))? {
            found if found == word => Ok(()),
            found => Err(format!("expected `{word}`, found `{found}`")),
        }
    }

    pub fn finish(&self) -> Result<(), String> {
        match self.rest.first() {
            None => Ok(()),
            Some(extra) => Err(format!("unexpected `{extra}`")),
        }
    }
}
