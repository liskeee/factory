// A raised store: a log of format 1, and behind it records of format 2, made up. Each theme is a file
// `<theme>.jsonl` with such records, which stands directly behind the sample of format 1 and apart from every other
// theme. `<theme>.txt` holds what its records change in the state that the fold makes of that sample: the lines they
// take out of it and those they bring. A theme that is on `main` does not change: what it does not hold gets a file of
// its own, and what no log of this format can hold is another format.

#[path = "../format_1/sample.rs"]
mod sample;

use std::collections::BTreeSet;
use std::fs;

use domain::{Cause, Entry, Event, StartReason, StopReason, Verdict};
use sample::{FORMAT_1, assert_held, assert_kept, events, folded, is_empty, told};
use serde::de::DeserializeOwned;

const THEMES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/format_2");

// the name of each theme with its log, the sample of format 1 before it
fn themes() -> Vec<(String, String)> {
    let files = fs::read_dir(THEMES).unwrap();
    let files = files.map(|file| file.unwrap().file_name().into_string().unwrap());
    let mut themes: Vec<_> = files
        .filter_map(|file| {
            let theme = file.strip_suffix(".jsonl")?;
            let records = fs::read_to_string(format!("{THEMES}/{file}")).unwrap();
            Some((theme.to_string(), format!("{FORMAT_1}{records}")))
        })
        .collect();
    themes.sort();
    themes
}

// the lines that go, each behind `- `, and then those that come, each behind `+ `
fn changes(before: &str, after: &str) -> String {
    let mut gone: Vec<&str> = before.lines().collect();
    let mut come = String::new();
    for line in after.lines() {
        match gone.iter().position(|held| *held == line) {
            Some(place) => drop(gone.remove(place)),
            None => come += &format!("+ {line}\n"),
        }
    }
    let gone = gone.iter().map(|line| format!("- {line}\n"));
    gone.collect::<String>() + &come
}

#[test]
fn each_theme_behind_the_sample_of_format_1_is_read_folded_and_written_back_as_it_stands() {
    let before = told(FORMAT_1);
    for (theme, log) in themes() {
        let name = format!("format-2-{theme}");
        assert_kept(&name, &log);
        let held = fs::read_to_string(format!("{THEMES}/{theme}.txt")).unwrap_or_default();
        assert_held(&name, &changes(&before, &told(&log)), &held);
    }
}

// the words that the type takes in the place of the empty one
fn words<T: DeserializeOwned>(probe: &str) -> Vec<String> {
    let refused = serde_json::from_str::<T>(probe).err().unwrap().to_string();
    // "unknown variant ``, expected one of `limit`, `login`"
    let words: Vec<String> = refused
        .split('`')
        .skip(3)
        .step_by(2)
        .map(String::from)
        .collect();
    assert!(!words.is_empty(), "{refused}");
    words
}

#[test]
fn the_samples_hold_every_kind_every_value_and_every_field_of_the_format() {
    let logs: Vec<String> = themes().into_iter().map(|(_, log)| log).collect();
    for (key, words) in [
        ("event", words::<Event>(r#"{"event":""}"#)),
        ("verdict", words::<Verdict>(r#"{"verdict":""}"#)),
        ("cause", words::<Cause>(r#"{"cause":""}"#)),
        ("reason", words::<StartReason>(r#""""#)),
    ] {
        for word in words {
            let word = format!("\"{key}\":\"{word}\"");
            assert!(logs.iter().any(|log| log.contains(&word)), "no {word}");
        }
    }
    // some of the stops no event says: the fold concludes them
    let states: Vec<_> = logs.iter().map(|log| folded(log)).collect();
    let works = states.iter().flat_map(|state| &state.works);
    let stops: BTreeSet<_> = works
        .flat_map(|work| &work.history)
        .filter_map(|entry| match entry {
            Entry::Stop { reason, .. } => Some(reason.id()),
            _ => None,
        })
        .collect();
    for word in words::<StopReason>(r#"{"stop":""}"#) {
        assert!(stops.contains(&*word), "no stop `{word}`");
    }

    // A field that is empty in one event is filled in another one of its kind. It is told with all that it lies in, as
    // the types within an event share the names of their fields.
    let (mut empty, mut filled) = (BTreeSet::new(), BTreeSet::new());
    for (.., event) in logs.iter().flat_map(|log| events(log)) {
        let told = format!("{event:#?}");
        let mut within = Vec::new();
        for line in told.lines() {
            let field = line.trim_start();
            within.truncate((line.len() - field.len()) / 4);
            if let Some((name, value)) = field.split_once(": ") {
                let fields = match is_empty(value) {
                    true => &mut empty,
                    false => &mut filled,
                };
                fields.insert(format!("{} {name}", within.join(" ")));
            }
            within.push(field);
        }
    }
    let missing: Vec<_> = empty.difference(&filled).collect();
    assert!(missing.is_empty(), "never filled: {missing:?}");
}
