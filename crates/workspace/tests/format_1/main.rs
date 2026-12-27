// A store of format 1, whose log holds every kind of event, every field and every value of that format, made up. The
// sample does not change: what it cannot hold is another format of the store, with a sample of its own. `state.txt` is
// what the fold makes of it, but for the flows of the library. It is written anew only where the state gains, loses or
// renames a field: another value in it is another transition of the fold, and so another format too.

use std::collections::BTreeSet;
use std::fs;
use std::mem::take;

use domain::{Cause, Entry, Event, StartReason, State, StopReason, Verdict};
use serde::de::DeserializeOwned;
use serde_json::Value;
use workspace::Store;

const SAMPLE: &str = include_str!("events.jsonl");
const STATE: &str = include_str!("state.txt");

// each event of the sample with the number and the time of its record
fn events() -> Vec<(u64, u64, Event)> {
    let mut events = Vec::new();
    for line in SAMPLE.lines() {
        let record: Value = serde_json::from_str(line).unwrap();
        let [number, at] = ["record", "at"].map(|key| record[key].as_u64().unwrap());
        let held: Vec<Event> = serde_json::from_value(record["events"].clone()).unwrap();
        events.extend(held.into_iter().map(|event| (number, at, event)));
    }
    events
}

fn folded(events: &[(u64, u64, Event)]) -> State {
    State::fold(
        events
            .iter()
            .map(|(record, at, event)| (*record, *at, event)),
    )
}

#[test]
fn the_sample_is_read_folded_and_written_back_as_it_stands() {
    let root = std::env::temp_dir().join(format!("factory-format-1-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let store = Store::open(&root).unwrap();
    // the sample takes the place of the empty log, and the record comes behind it
    let sample = ("events.jsonl".to_string(), SAMPLE.as_bytes().to_vec());
    let event = Event::FactorySuspended;
    store.record(&[sample], &[], &[event], "suspend").unwrap();
    drop(store);

    let store = Store::open(&root).unwrap();
    let mut records = store.records().unwrap().into_iter().peekable();
    for line in SAMPLE.lines() {
        let (record, at, _) = *records.peek().unwrap();
        let mut events = Vec::new();
        while let Some((.., event)) = records.next_if(|next| next.0 == record) {
            events.push(event);
        }
        let events = serde_json::to_string(&events).unwrap();
        let written = format!("{{\"record\":{record},\"at\":{at},\"events\":{events}}}");
        assert_eq!(written, line);
    }
    let last = SAMPLE.lines().count() as u64 + 1;
    let (record, at, event) = records.next().unwrap();
    assert_eq!((record, event), (last, Event::FactorySuspended));
    assert!(records.next().is_none());
    let line = format!(
        "{{\"record\":{last},\"at\":{at},\"events\":[{{\"event\":\"factory-suspended\"}}]}}\n"
    );
    let log = fs::read_to_string(root.join("events.jsonl")).unwrap();
    assert_eq!(log.strip_prefix(SAMPLE), Some(line.as_str()));

    let mut state = folded(&events());
    assert_eq!(state.fault, None);
    let library = folded(&[]).owner_flows;
    state
        .owner_flows
        .retain(|name, _| !library.contains_key(name));
    // a line for each entry of a work, each work and each receipt, and one for the rest of the state
    let mut told = String::new();
    for mut work in take(&mut state.works) {
        for entry in take(&mut work.history) {
            told += &format!("{} {entry:?}\n", work.id);
        }
        told += &format!("{work:?}\n");
    }
    for receipt in take(&mut state.receipts) {
        told += &format!("{receipt:?}\n");
    }
    told += &format!("{state:?}\n");
    // it stays for a comparison where the test fails
    let place = root.join("state.txt");
    fs::write(&place, &told).unwrap();
    assert!(
        told == STATE,
        "the fold makes {} of the sample, which is not `state.txt`",
        place.display()
    );

    drop(store);
    fs::remove_dir_all(root).unwrap();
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
fn the_sample_holds_every_kind_every_value_and_every_field_of_the_format() {
    for (key, words) in [
        ("event", words::<Event>(r#"{"event":""}"#)),
        ("verdict", words::<Verdict>(r#"{"verdict":""}"#)),
        ("cause", words::<Cause>(r#"{"cause":""}"#)),
        ("reason", words::<StartReason>(r#""""#)),
    ] {
        for word in words {
            let held = SAMPLE.contains(&format!("\"{key}\":\"{word}\""));
            assert!(held, "no {key} `{word}`");
        }
    }
    // some of the stops no event says: the fold concludes them
    let events = events();
    let state = folded(&events);
    let entries = state.works.iter().flat_map(|work| &work.history);
    let stops: BTreeSet<_> = entries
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
    for (.., event) in &events {
        let told = format!("{event:#?}");
        let mut within = Vec::new();
        for line in told.lines() {
            let field = line.trim_start();
            within.truncate((line.len() - field.len()) / 4);
            if let Some((name, value)) = field.split_once(": ") {
                let fields = match value {
                    "None," | "[]," | "false," | "0," => &mut empty,
                    _ => &mut filled,
                };
                fields.insert(format!("{} {name}", within.join(" ")));
            }
            within.push(field);
        }
    }
    let missing: Vec<_> = empty.difference(&filled).collect();
    assert!(missing.is_empty(), "never filled: {missing:?}");
}
