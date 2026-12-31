// What the tests of the samples share. A sample is a log, and its held state is the text that `told` makes of its fold.

use std::fmt::Debug;
use std::fs;
use std::mem::take;

use domain::{Event, State};
use serde_json::Value;
use workspace::Store;

pub const FORMAT_1: &str = include_str!("events.jsonl");

// each event of the log with the number and the time of its record
pub fn events(log: &str) -> Vec<(u64, u64, Event)> {
    let mut events = Vec::new();
    for line in log.lines() {
        let record: Value = serde_json::from_str(line).unwrap();
        let [number, at] = ["record", "at"].map(|key| record[key].as_u64().unwrap());
        let held: Vec<Event> = serde_json::from_value(record["events"].clone()).unwrap();
        events.extend(held.into_iter().map(|event| (number, at, event)));
    }
    events
}

pub fn folded(log: &str) -> State {
    let events = events(log);
    let events = events.iter();
    State::fold(events.map(|(record, at, event)| (*record, *at, event)))
}

// A store that holds the log reads it, writes each of its lines back as it stands, and leaves them where it records on.
pub fn assert_kept(name: &str, log: &str) {
    let root = std::env::temp_dir().join(format!("factory-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let store = Store::open(&root).unwrap();
    // the log takes the place of the empty one, and the record comes behind it
    let sample = ("events.jsonl".to_string(), log.as_bytes().to_vec());
    let event = Event::FactorySuspended;
    store.record(&[sample], &[], &[event], "suspend").unwrap();
    drop(store);

    let store = Store::open(&root).unwrap();
    let mut records = store.records().unwrap().into_iter().peekable();
    for line in log.lines() {
        let (record, at, _) = *records.peek().unwrap();
        let mut events = Vec::new();
        while let Some((.., event)) = records.next_if(|next| next.0 == record) {
            events.push(event);
        }
        let events = serde_json::to_string(&events).unwrap();
        let written = format!("{{\"record\":{record},\"at\":{at},\"events\":{events}}}");
        assert_eq!(written, line);
    }
    let last = log.lines().count() as u64 + 1;
    let (record, at, event) = records.next().unwrap();
    assert_eq!((record, event), (last, Event::FactorySuspended));
    assert!(records.next().is_none());
    let line = format!(
        "{{\"record\":{last},\"at\":{at},\"events\":[{{\"event\":\"factory-suspended\"}}]}}\n"
    );
    let kept = fs::read_to_string(root.join("events.jsonl")).unwrap();
    assert_eq!(kept.strip_prefix(log), Some(line.as_str()));
    drop(store);
    fs::remove_dir_all(root).unwrap();
}

// What the fold makes of the log, but for the flows of the library: a line for each entry of a work, each field of a
// work, each receipt and each field of the rest of the state.
pub fn told(log: &str) -> String {
    let mut state = folded(log);
    assert_eq!(state.fault, None);
    let library = folded("").owner_flows;
    let own = &mut state.owner_flows;
    own.retain(|name, _| !library.contains_key(name));
    let mut told = String::new();
    for mut work in take(&mut state.works) {
        for entry in take(&mut work.history) {
            told += &format!("{} {}\n", work.id, lines(&entry).join(" "));
        }
        for line in lines(&work) {
            told += &format!("{} {line}\n", work.id);
        }
    }
    for receipt in take(&mut state.receipts) {
        told += &(lines(&receipt).join(" ") + "\n");
    }
    told + &lines(&state).join("\n") + "\n"
}

// The text of the value, with a line for each of its own fields. A field that holds nothing is left out wherever it
// stands, so one that the state gains changes no held state of a log that says nothing of it.
fn lines(value: &impl Debug) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in format!("{value:#?}").lines() {
        let text = line.trim_start();
        let named = text.starts_with(char::is_alphabetic);
        if named && text.split_once(": ").is_some_and(|field| is_empty(field.1)) {
            continue;
        }
        let depth = (line.len() - text.len()) / 4;
        match lines.last_mut() {
            Some(last) if depth > 1 || depth == 1 && !named => *last += &format!(" {text}"),
            _ => lines.push(text.into()),
        }
    }
    lines
}

// whether the value of a field, as the long debug text ends its line, holds nothing
pub fn is_empty(value: &str) -> bool {
    matches!(value, "None," | "[]," | "{}," | "false," | "0,")
}

// The test fails where the text is not the held one, and leaves it for a comparison then.
pub fn assert_held(name: &str, told: &str, held: &str) {
    if told != held {
        let file = format!("factory-{name}-{}.txt", std::process::id());
        let place = std::env::temp_dir().join(file);
        fs::write(&place, told).unwrap();
        panic!(
            "the fold makes {} of the sample, which is not its held state",
            place.display()
        );
    }
}
