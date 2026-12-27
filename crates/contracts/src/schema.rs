// The two contracts. Each has one document, the only source of its messages: a line is checked against the definition
// of the message that is expected there, and only then read into the type that was made from it.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use jsonschema::error::ValidationErrorKind;
use jsonschema::{Draft, ValidationError, Validator};
use serde::Deserializer;
use serde::de::{DeserializeOwned, DeserializeSeed, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};

use crate::messages::SentContent;
use crate::{FieldProblem, Greeting, Hello, ProtocolRange, Request, SelectedVersion};

// The package versions that each program works with in its peers. The lowest one rises by hand, where an older peer no
// longer fits.
const REQUIRES: &str = ">=0.3.0 <1.0.0";

// The length up to which every fault of a line is told, and of a longer one the first alone: the validator gathers all
// of them before it gives one, and a line of 3 MB with a million faults took 1 GB.
pub(crate) const LISTED: usize = 100_000;

// how much of a name that a peer made up is told
const NAME: usize = 100;

pub static CLIENT: LazyLock<Contract> = LazyLock::new(|| Contract {
    name: "client contract",
    protocol: only(23),
    too_large: "invalid-request",
    document: document(include_str!("../schemas/client/23.0.json")),
    validators: Mutex::default(),
});

pub static MACHINE: LazyLock<Contract> = LazyLock::new(|| Contract {
    name: "machine contract",
    protocol: only(20),
    too_large: "invalid-order",
    document: document(include_str!("../schemas/machine/20.0.json")),
    validators: Mutex::default(),
});

pub struct Contract {
    pub(crate) name: &'static str,
    // the versions this build speaks
    pub protocol: ProtocolRange,
    // the code of the refusal of a line past the limit
    pub(crate) too_large: &'static str,
    document: Value,
    // one for each definition and each kind of a request that this program received, made at its first use: all of them
    // take 260 ms in a debug build
    validators: Mutex<BTreeMap<String, Arc<Validator>>>,
}

// A type with the definition it was made from, which stands under one name in each contract that has it.
pub(crate) trait Message: DeserializeOwned {
    const DEFINITION: &'static str;
}

impl Message for Hello {
    const DEFINITION: &'static str = "Hello";
}

impl Message for Greeting {
    const DEFINITION: &'static str = "Greeting";
}

impl Message for Request {
    const DEFINITION: &'static str = "Request";
}

impl Message for SentContent {
    const DEFINITION: &'static str = "SentContent";
}

fn only(major: u32) -> ProtocolRange {
    let (min, max) = (0, 0);
    ProtocolRange { major, min, max }
}

fn document(text: &str) -> Value {
    serde_json::from_str(text).expect("a document of this crate is JSON")
}

impl Contract {
    // what a program says of itself where it opens a connection of this contract, on either side
    pub fn hello(&self, component: &str, version: &str) -> Hello {
        Hello {
            component: component.into(),
            version: version.into(),
            requires: REQUIRES.into(),
            protocol: self.protocol.clone(),
            // the first version has none
            capabilities: Vec::new(),
        }
    }

    pub(crate) fn read<T: Message>(&self, line: &[u8]) -> Result<T, Vec<FieldProblem>> {
        let whole = |description: String| vec![problem("invalid-value", None, description)];
        let value = value(line).map_err(|error| whole(error.to_string()))?;
        let faults = self.faults(T::DEFINITION, &value, line.len() <= LISTED);
        if !faults.is_empty() {
            return Err(faults);
        }
        // what serde says is not told, since it quotes the value
        T::deserialize(value).map_err(|_| {
            let told = "a value has not the form of its type, such as 1.0 for a whole number or no base64 text";
            whole(told.into())
        })
    }

    // The faults of a value against a definition. In a message of several kinds the kind is chosen first, by the shared
    // tag or by the one property it has, and only the validator of that kind runs. The one of the whole message tries
    // every kind, copies the value for each and tells one fault for all of them.
    // shortcut: a message of several kinds inside another is not chosen so, until a message has one
    fn faults(&self, definition: &str, value: &Value, all: bool) -> Vec<FieldProblem> {
        let Some(kinds) = self.document["definitions"][definition]["oneOf"].as_array() else {
            return self.validated(definition, value, all);
        };
        let nameless = |field| {
            let told = "it names no kind of this message";
            vec![problem("invalid-value", field, told.into())]
        };
        if let (Some((tag, _)), Some(fields)) = (tag(&kinds[0]), value.as_object()) {
            let Some(word) = fields.get(tag) else {
                return vec![missing(None, tag)];
            };
            let named = |kind: &Value| kind["properties"][tag]["const"] == *word;
            return match kinds.iter().position(named) {
                Some(at) => self.validated(&format!("{definition}/oneOf/{at}"), value, all),
                None => nameless(Some(tag.clone())),
            };
        }
        let meant = kinds.iter().find_map(|kind| {
            let (name, inner) = kind["properties"].as_object()?.iter().next()?;
            Some((name, self::definition(inner)?, value.get(name)?))
        });
        let Some((kind, definition, inner)) = meant else {
            return nameless(None);
        };
        let inner = within(Some(kind), self.faults(definition, inner, all));
        let fields = value.as_object().into_iter().flat_map(Map::keys);
        let others = fields.filter(|name| *name != kind);
        let told = if all { usize::MAX } else { 1 };
        inner
            .into_iter()
            .chain(others.map(|name| unknown(None, name)))
            .take(told)
            .collect()
    }

    // the same against one schema, by its place below the definitions
    fn validated(&self, schema: &str, value: &Value, all: bool) -> Vec<FieldProblem> {
        let validator = self.validator(schema);
        if all {
            let errors = validator.iter_errors(value);
            return errors.flat_map(|error| self.told(error, all)).collect();
        }
        let first = validator.validate(value).err();
        first.map_or_else(Vec::new, |error| self.told(error, all))
    }

    // the faults that one error of the validator holds, in words that quote no value
    fn told(&self, error: ValidationError, all: bool) -> Vec<FieldProblem> {
        let place = error.instance_path().as_str().strip_prefix('/');
        match error.kind() {
            ValidationErrorKind::Required { property } => {
                vec![missing(place, property.as_str().unwrap_or_default())]
            }
            ValidationErrorKind::AdditionalProperties { unexpected } => {
                unexpected.iter().map(|name| unknown(place, name)).collect()
            }
            // Where a value may be absent, the validator tells that it is neither null nor right. What is wrong with it
            // is told by the definition of its reference.
            ValidationErrorKind::OneOfNotValid { .. } => {
                let reference = format!("{}/0", error.schema_path());
                let inner = self.document.pointer(&reference).and_then(definition);
                let inner = inner.expect("a choice inside a message is a reference or null");
                within(place, self.faults(inner, error.instance(), all))
            }
            _ => {
                let description = error.masked_with("the value").to_string();
                vec![problem(
                    "invalid-value",
                    place.map(str::to_string),
                    description,
                )]
            }
        }
    }

    fn validator(&self, schema: &str) -> Arc<Validator> {
        let mut validators = self
            .validators
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let made = validators.entry(schema.into()).or_insert_with(|| {
            let mut document = self.document.clone();
            document["$ref"] = format!("#/definitions/{schema}").into();
            let validator = jsonschema::options()
                .with_draft(Draft::Draft7)
                .offline()
                .build(&document);
            Arc::new(validator.expect("a document of this crate is a draft-07 schema"))
        });
        Arc::clone(made)
    }
}

fn definition(reference: &Value) -> Option<&str> {
    reference["$ref"].as_str()?.strip_prefix("#/definitions/")
}

// the faults of a value that stands at a place of its message
fn within(place: Option<&str>, faults: Vec<FieldProblem>) -> Vec<FieldProblem> {
    let faults = faults.into_iter().map(|fault| FieldProblem {
        field: match &fault.field {
            Some(field) => below(place, field),
            None => place.map(str::to_string),
        },
        ..fault
    });
    faults.collect()
}

fn missing(place: Option<&str>, name: &str) -> FieldProblem {
    problem(
        "missing-field",
        below(place, name),
        "the field is required".into(),
    )
}

// a name that a peer made up, for a sentence
pub(crate) fn shown(name: &str) -> String {
    let name: String = name.chars().take(NAME).collect();
    crate::escaped(&name)
}

fn unknown(place: Option<&str>, name: &str) -> FieldProblem {
    let name = shown(name).replace('~', "~0").replace('/', "~1");
    let description = "there is no such field".into();
    problem("unknown-field", below(place, &name), description)
}

fn below(place: Option<&str>, name: &str) -> Option<String> {
    Some(match place {
        Some(place) => format!("{place}/{name}"),
        None => name.into(),
    })
}

pub(crate) fn problem(code: &str, field: Option<String>, description: String) -> FieldProblem {
    FieldProblem {
        code: code.into(),
        field,
        description,
    }
}

// The JSON value of a line. The parser alone keeps the last of two fields of one name and tells nobody.
fn value(line: &[u8]) -> Result<Value, serde_json::Error> {
    let mut reader = serde_json::Deserializer::from_slice(line);
    let value = Once.deserialize(&mut reader)?;
    reader.end()?;
    Ok(value)
}

struct Once;

impl<'de> DeserializeSeed<'de> for Once {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, reader: D) -> Result<Value, D::Error> {
        reader.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Once {
    type Value = Value;

    fn expecting(&self, to: &mut fmt::Formatter) -> fmt::Result {
        to.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(value.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut list: A) -> Result<Value, A::Error> {
        let mut values = Vec::new();
        while let Some(value) = list.next_element_seed(Once)? {
            values.push(value);
        }
        Ok(values.into())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut object: A) -> Result<Value, A::Error> {
        let mut fields = Map::new();
        while let Some(name) = object.next_key::<String>()? {
            if fields.contains_key(&name) {
                return Err(A::Error::custom("an object names a field twice"));
            }
            fields.insert(name, object.next_value_seed(Once)?);
        }
        Ok(fields.into())
    }
}

// the shared property that names a kind, with its word
fn tag(kind: &Value) -> Option<(&String, &Value)> {
    let mut properties = kind["properties"].as_object()?.iter();
    properties.find_map(|(name, schema)| Some((name, schema.get("const")?)))
}

impl ProtocolRange {
    // the highest version that both ranges hold
    pub fn select(&self, other: &ProtocolRange) -> Option<SelectedVersion> {
        let (major, minor) = (self.major, self.max.min(other.max));
        let common = major == other.major && minor >= self.min.max(other.min);
        common.then_some(SelectedVersion { major, minor })
    }
}

impl fmt::Display for ProtocolRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ProtocolRange { major, min, max } = self;
        write!(f, "{major}.{min}..{major}.{max}")
    }
}

// Whether a package version lies in a range such as `>=0.3.0 <1.0.0`. What cannot be read fits nothing.
pub(crate) fn fits(version: &str, range: &str) -> bool {
    let numbers = |text: &str| {
        let parts: Result<Vec<u64>, _> = text.split('.').map(str::parse).collect();
        parts.ok().filter(|parts| parts.len() == 3)
    };
    let limits = range
        .strip_prefix(">=")
        .and_then(|range| range.split_once(" <"));
    let limits = limits.and_then(|(from, below)| Some(numbers(from)?..numbers(below)?));
    numbers(version).is_some_and(|version| limits.is_some_and(|limits| limits.contains(&version)))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    use serde::Serialize;
    use serde_json::json;

    use super::*;

    // the definitions that are messages, and whether one is sent to ask or to answer
    const MESSAGES: [(&str, bool); 4] = [
        ("Hello", true),
        ("Greeting", false),
        ("Request", true),
        ("SentContent", true),
    ];

    // those of a document
    fn messages(document: &Value) -> impl Iterator<Item = (&'static str, bool)> {
        let has = |(message, _): &(&str, bool)| document["definitions"].get(message).is_some();
        MESSAGES.into_iter().filter(has)
    }

    // a message of a definition as its type writes it back
    fn back(
        contract: &Contract,
        definition: &str,
        line: &[u8],
    ) -> Result<Value, Vec<FieldProblem>> {
        fn written<T: Message + Serialize>(
            contract: &Contract,
            line: &[u8],
        ) -> Result<Value, Vec<FieldProblem>> {
            let message = contract.read::<T>(line)?;
            Ok(serde_json::to_value(message).unwrap())
        }
        match definition {
            "Hello" => written::<Hello>(contract, line),
            "Greeting" => written::<Greeting>(contract, line),
            "Request" => written::<Request>(contract, line),
            "SentContent" => written::<SentContent>(contract, line),
            _ => panic!("no message is read as {definition}"),
        }
    }

    fn hello() -> Value {
        let hello = CLIENT.hello("factory", "0.3.0");
        serde_json::to_value(hello).unwrap()
    }

    // the code and the place of each fault, in the order of the alphabet
    fn places(faults: &[FieldProblem]) -> Vec<(&str, Option<&str>)> {
        let faults = faults.iter();
        let mut places: Vec<_> = faults
            .map(|fault| (fault.code.as_str(), fault.field.as_deref()))
            .collect();
        places.sort();
        places
    }

    #[test]
    fn every_fault_of_a_message_is_told_with_its_place_and_none_quotes_a_value() {
        let mut wrong = hello();
        wrong["component"] = json!({"hunter2": "hunter2"});
        wrong["protocol"] = json!({"major": -1, "max": 4_294_967_296_u64, "a/b~c\n": "hunter2"});
        wrong["capabilities"] = json!(["hunter2", 5]);
        wrong["password"] = json!("hunter2");
        wrong.as_object_mut().unwrap().remove("requires");
        let faults = CLIENT.read::<Hello>(wrong.to_string().as_bytes());
        let faults = faults.unwrap_err();
        assert_eq!(
            places(&faults),
            [
                ("invalid-value", Some("capabilities/1")),
                ("invalid-value", Some("component")),
                ("invalid-value", Some("protocol/major")),
                ("invalid-value", Some("protocol/max")),
                ("missing-field", Some("protocol/min")),
                ("missing-field", Some("requires")),
                ("unknown-field", Some("password")),
                ("unknown-field", Some("protocol/a~1b~0c\\u{a}")),
            ]
        );
        let told = format!("{faults:?}");
        assert!(!told.contains("hunter2"), "{told}");
        let of = |place: &str| {
            let at = |fault: &&FieldProblem| fault.field.as_deref() == Some(place);
            faults.iter().find(at).unwrap().description.as_str()
        };
        assert_eq!(of("component"), r#"the value is not of type "string""#);
        assert_eq!(of("requires"), "the field is required");
        assert_eq!(of("password"), "there is no such field");

        // the fault of an inner message stands below its kind, beside a field that is no part of the kind
        let greeting = json!({"welcome": {}, "": 1}).to_string();
        let faults = CLIENT.read::<Greeting>(greeting.as_bytes()).unwrap_err();
        assert_eq!(
            places(&faults),
            [
                ("missing-field", Some("welcome/capabilities")),
                ("missing-field", Some("welcome/component")),
                ("missing-field", Some("welcome/protocol")),
                ("missing-field", Some("welcome/requires")),
                ("missing-field", Some("welcome/version")),
                ("unknown-field", Some("")),
            ]
        );
    }

    #[test]
    fn a_request_is_held_to_the_kind_that_its_command_names_and_a_value_to_its_own_definition() {
        let faults = |request: Value| {
            let faults = CLIENT.read::<Request>(request.to_string().as_bytes());
            faults.unwrap_err()
        };
        // every fault of its kind, and none that only another kind would have
        let wrong = faults(
            json!({"command": "file-work", "project": 5, "harness": null,
            "repositories": [{"name": "api", "writable": true}, {"name": "web", "base": 1}],
            "attachments": [{"path": "a", "bytes": -1, "content": "hunter2"}], "work": "hunter2"}),
        );
        assert_eq!(
            places(&wrong),
            [
                ("invalid-value", Some("attachments/0/bytes")),
                ("invalid-value", Some("project")),
                ("invalid-value", Some("repositories/1/base")),
                ("missing-field", Some("repositories/1/writable")),
                ("missing-field", Some("request")),
                ("unknown-field", Some("attachments/0/content")),
                ("unknown-field", Some("work")),
            ]
        );
        assert!(!format!("{wrong:?}").contains("hunter2"), "{wrong:?}");

        // a value that may be absent, and is there, is told as its definition has it
        let entry = json!({"effort": 1, "new": 1});
        let wrong = faults(
            json!({"command": "set-harness-class", "harness": "codex", "class": 1, "entry": entry}),
        );
        assert_eq!(
            places(&wrong),
            [
                ("invalid-value", Some("class")),
                ("invalid-value", Some("entry/effort")),
                ("missing-field", Some("entry/model")),
                ("unknown-field", Some("entry/new")),
            ]
        );
        let word = faults(
            json!({"command": "answer", "work": "w1", "text": "", "keep": "hunter2",
            "attachments": []}),
        );
        let told = r#"the value is not one of "project" or "all""#;
        let word_of = |told: &str| problem("invalid-value", Some("keep".into()), told.into());
        assert_eq!(word, [word_of(told)]);

        let kind = "it names no kind of this message";
        let whole = |code, field: Option<&str>, told: &str| {
            vec![problem(code, field.map(str::to_string), told.into())]
        };
        for (request, fault) in [
            (
                json!({"command": "hunter2", "work": "w1"}),
                whole("invalid-value", Some("command"), kind),
            ),
            (
                json!({"command": 5}),
                whole("invalid-value", Some("command"), kind),
            ),
            (
                json!({"work": "w1"}),
                whole("missing-field", Some("command"), "the field is required"),
            ),
            (json!(["pending"]), whole("invalid-value", None, kind)),
        ] {
            assert_eq!(faults(request), fault);
        }
    }

    #[test]
    fn a_long_line_gets_its_first_fault_alone_and_a_long_name_is_cut() {
        let mut long = hello();
        for name in 0..20 {
            long[format!("{name}{}", "x".repeat(LISTED / 10))] = json!(1);
        }
        let faults = CLIENT.read::<Hello>(long.to_string().as_bytes());
        let faults = faults.unwrap_err();
        let field = format!("0{}", "x".repeat(NAME - 1));
        assert_eq!(places(&faults), [("unknown-field", Some(field.as_str()))]);

        let long = json!({"refused": {"code": 1}, "other": "x".repeat(LISTED)});
        let faults = CLIENT.read::<Greeting>(long.to_string().as_bytes());
        assert_eq!(faults.unwrap_err().len(), 1);

        let entry = json!({"effort": 1, "new": "x".repeat(LISTED)});
        let long = json!({"command": "set-harness-class", "harness": "codex", "class": "fast", "entry": entry});
        let faults = CLIENT.read::<Request>(long.to_string().as_bytes());
        assert_eq!(faults.unwrap_err().len(), 1);
    }

    #[test]
    fn what_no_definition_can_tell_is_one_fault_of_the_whole_message() {
        let right = hello().to_string();
        let twice = right.replacen('{', r#"{"version":"hunter2","#, 1);
        // the column where the second one ends
        let again = twice.rfind(r#":"0.3.0""#).unwrap();
        let again = format!("an object names a field twice at line 1 column {again}");
        let fraction = right.replace(r#""min":0"#, r#""min":0.0"#);
        let deep = "[".repeat(100_000);
        for (line, told) in [
            ("", "EOF while parsing a value at line 1 column 0"),
            ("{} {}", "trailing characters at line 1 column 4"),
            (&deep, "recursion limit exceeded at line 1 column 128"),
            (&twice, &again),
            (
                &fraction,
                "a value has not the form of its type, such as 1.0 for a whole number or no base64 text",
            ),
        ] {
            let fault = problem("invalid-value", None, told.into());
            assert_eq!(CLIENT.read::<Hello>(line.as_bytes()), Err(vec![fault]));
        }
        let read = CLIENT.read::<Hello>(right.as_bytes()).unwrap();
        assert_eq!(read, CLIENT.hello("factory", "0.3.0"));
    }

    #[test]
    fn two_ranges_of_one_major_select_the_highest_version_that_both_hold() {
        let range = |major, min, max| ProtocolRange { major, min, max };
        let own = range(1, 2, 5);
        for (other, minor) in [
            (range(1, 1, 3), Some(3)),
            (range(1, 5, 9), Some(5)),
            (range(1, 2, 5), Some(5)),
            (range(1, 6, 7), None),
            (range(1, 0, 1), None),
            (range(2, 2, 5), None),
        ] {
            let selected = minor.map(|minor| SelectedVersion { major: 1, minor });
            assert_eq!(own.select(&other), selected, "{other}");
        }
    }

    #[test]
    fn a_package_version_fits_a_range_from_its_lowest_to_below_its_end() {
        let range = ">=0.3.0 <1.0.0";
        for version in ["0.3.0", "0.3.1", "0.10.0", "0.99.99"] {
            assert!(fits(version, range), "{version}");
        }
        for version in ["0.2.99", "1.0.0", "1.0", "0.3.0.1", "0.4.x", ""] {
            assert!(!fits(version, range), "{version}");
        }
        for range in ["", "0.3.0", ">=0.3.0", ">=0.3.0 <1", ">0.3.0 <1.0.0"] {
            assert!(!fits("0.3.0", range), "{range}");
        }
    }

    // --- the documents

    // the definitions that one is built of, itself among them
    fn reached<'a>(document: &'a Value, name: &'a str, found: &mut BTreeSet<&'a str>) {
        fn references<'a>(schema: &'a Value, found: &mut Vec<&'a str>) {
            found.extend(definition(schema));
            let inner = schema.as_object().into_iter().flat_map(Map::values);
            inner
                .chain(schema.as_array().into_iter().flatten())
                .for_each(|inner| references(inner, found));
        }
        if found.insert(name) {
            let mut inner = Vec::new();
            references(&document["definitions"][name], &mut inner);
            for name in inner {
                reached(document, name, found);
            }
        }
    }

    // What a schema has that part 12 does not allow or that the generator or `faults` reads otherwise than the validator.
    fn walk(document: &Value, schema: &Value, at: &str, whole: bool, wrong: &mut Vec<String>) {
        let mut fault = |told: &str| wrong.push(format!("{at}: {told}"));
        let Some(fields) = schema.as_object() else {
            return fault("no schema");
        };
        let kind = match &schema["type"] {
            Value::Array(kinds) if kinds.len() == 2 && kinds[1] == "null" && !whole => &kinds[0],
            kind => kind,
        };
        let kind = kind.as_str();
        // shortcut: no `pattern`, whose generated type needs one more crate, until a field has a form that no rule of
        // the engine checks
        let allowed = match kind {
            // the validator does not read what stands beside a reference, nor `faults` what stands beside the kinds
            _ if fields.contains_key("$ref") => "$ref",
            _ if fields.contains_key("oneOf") => "oneOf",
            Some("boolean") => "type",
            Some("string") => "type enum const minLength maxLength",
            Some("integer") => "type minimum maximum format",
            Some("array") => "type items minItems maxItems",
            Some("object") => "type properties required additionalProperties",
            _ => return fault("no type of the list"),
        };
        let allowed: Vec<_> = allowed.split(' ').chain(["description"]).collect();
        for name in fields
            .keys()
            .filter(|name| !allowed.contains(&name.as_str()))
        {
            fault(&format!("the keyword {name}"));
        }
        if fields.contains_key("$ref") {
            let inner = definition(schema).and_then(|name| document["definitions"].get(name));
            match inner {
                None => fault("a reference to no definition of this document"),
                // shortcut: `faults` chooses no kind there, until a message has one inside another
                Some(inner) if inner.get("oneOf").is_some() => {
                    fault("a message of several kinds inside another");
                }
                Some(_) => {}
            }
            return;
        }
        let kinds = fields.get("oneOf").and_then(Value::as_array);
        // a reference that may be absent
        if let Some([inner, null]) = kinds.map(Vec::as_slice)
            && !whole
            && definition(inner).is_some()
            && *null == json!({"type": "null"})
        {
            return walk(document, inner, at, false, wrong);
        }
        // The generator gives two unnamed types of one name the type of the first, and says nothing.
        let named = [
            "properties",
            "enum",
            "const",
            "oneOf",
            "minLength",
            "maxLength",
        ];
        if !whole && named.iter().any(|name| fields.contains_key(*name)) {
            fault("no definition of its own");
        }
        if let Some(kinds) = kinds {
            if let Some((name, _)) = tag(&kinds[0]) {
                let mut words = BTreeSet::new();
                for kind in kinds {
                    // what is left of a kind without the shared tag is an object like any other
                    let mut rest = kind.clone();
                    let word = rest["properties"].as_object_mut().unwrap().remove(name);
                    let word = word.unwrap_or_default();
                    let word = word["const"].as_str().unwrap_or_default();
                    let named = json!({"type": "string", "const": word});
                    let required = rest["required"].as_array_mut().unwrap();
                    let before = required.len();
                    required.retain(|required| required != name);
                    if kind["properties"][name] != named
                        || required.len() == before
                        || !words.insert(word.to_string())
                    {
                        wrong.push(format!(
                            "{at}/{word}: no word of its own at the shared tag {name}"
                        ));
                    }
                    walk(document, &rest, &format!("{at}/{word}"), true, wrong);
                }
                return;
            }
            for kind in kinds {
                let properties = kind["properties"].as_object();
                let one = properties.filter(|properties| properties.len() == 1);
                let one = one.and_then(|properties| properties.iter().next());
                let right = one.is_some_and(|(name, inner)| {
                    let kind_of = |inner| {
                        json!({"type": "object", "properties": {name: inner},
                            "required": [name], "additionalProperties": false})
                    };
                    definition(inner).is_some() && *kind == kind_of(inner)
                });
                if !right {
                    fault("a kind that is no closed object with one property, a reference");
                }
            }
            return;
        }
        match kind {
            Some("string") => {
                let words = schema["enum"].as_array().into_iter().flatten();
                if words
                    .chain(fields.get("const"))
                    .any(|word| !word.is_string())
                {
                    fault("a word that is no string");
                }
            }
            Some("integer") => {
                let limits = schema["minimum"].is_u64() && schema["maximum"].is_u64();
                if !limits
                    || !["uint32", "uint64"]
                        .iter()
                        .any(|width| schema["format"] == *width)
                {
                    fault("an integer with no width or no limits");
                }
            }
            Some("array") => {
                if schema["items"]["type"].is_array() || schema["items"].get("oneOf").is_some() {
                    fault("a list whose values may be null");
                }
                walk(
                    document,
                    &schema["items"],
                    &format!("{at}/items"),
                    false,
                    wrong,
                );
            }
            Some("object") => {
                if !matches!(
                    schema.get("additionalProperties"),
                    None | Some(Value::Bool(false))
                ) {
                    fault("additionalProperties is not false");
                }
                let required = schema["required"].as_array().map_or(&[][..], Vec::as_slice);
                let properties = schema["properties"].as_object().unwrap();
                for name in required {
                    if !properties.contains_key(name.as_str().unwrap()) {
                        fault(&format!("{name} is required and no property"));
                    }
                }
                for (name, inner) in properties {
                    let place = format!("{at}/{name}");
                    let null = inner["type"].is_array() || inner.get("oneOf").is_some();
                    if null == required.contains(&json!(name)) {
                        wrong.push(format!("{place}: required and null, or neither"));
                    }
                    walk(document, inner, &place, false, wrong);
                }
            }
            _ => {}
        }
    }

    // everything that is wrong with a document, by its place
    fn wrong(document: &Value) -> Vec<String> {
        let mut wrong = Vec::new();
        let root: Vec<_> = document.as_object().unwrap().keys().collect();
        if root != ["$schema", "definitions", "title"]
            || document["$schema"] != "http://json-schema.org/draft-07/schema#"
            || !jsonschema::meta::is_valid(document)
        {
            wrong.push("no draft-07 document of definitions alone".into());
        }
        let definitions = document["definitions"].as_object().unwrap();
        for (name, schema) in definitions {
            walk(document, schema, name, true, &mut wrong);
        }
        let mut used = BTreeSet::new();
        for (message, asks) in messages(document) {
            let mut found = BTreeSet::new();
            reached(document, message, &mut found);
            for name in &found {
                let schema = definitions.get(*name).unwrap_or(&Value::Null);
                let kinds = schema["oneOf"].as_array();
                let kinds = kinds.into_iter().flatten();
                // the object whose one property names its kind is closed in both
                let kinds = kinds.filter(|kind| tag(kind).is_some());
                for object in kinds.chain([schema]) {
                    let closed = object["additionalProperties"] == false;
                    if object["type"] == "object" && closed != asks {
                        let form = if asks { "closed" } else { "open" };
                        wrong.push(format!("{name}: not {form} in {message}"));
                    }
                }
            }
            used.append(&mut found);
        }
        let spare = definitions
            .keys()
            .filter(|name| !used.contains(name.as_str()));
        wrong.extend(spare.map(|name| format!("{name}: in no message")));
        wrong
    }

    #[test]
    fn both_documents_keep_to_the_list_of_constructs_and_carry_the_version_of_their_contract() {
        for contract in [&*CLIENT, &*MACHINE] {
            assert_eq!(wrong(&contract.document), [""; 0]);
            let ProtocolRange { major, min, max } = &contract.protocol;
            assert_eq!(min, max);
            let title = format!("{} {major}.{max}", contract.name);
            assert_eq!(contract.document["title"], title);
        }
        // The types of the opening are made from the document of the Machine contract and serve both. Its welcome alone
        // tells whether new work is taken.
        let mut opening = MACHINE.document.clone();
        let welcome = opening["definitions"]["Welcome"]["properties"].as_object_mut();
        welcome.unwrap().remove("refuses_work").unwrap();
        for message in ["Hello", "Greeting"] {
            let [client, machine] = [&CLIENT.document, &opening].map(|document| {
                let mut found = BTreeSet::new();
                reached(document, message, &mut found);
                let of = |name| (name, &document["definitions"][name]);
                found.into_iter().map(of).collect::<Vec<_>>()
            });
            assert_eq!(client, machine);
        }
    }

    #[test]
    fn a_document_with_another_construct_fails_the_check() {
        let number = json!({"type": "integer", "format": "uint32", "minimum": 0});
        let object = json!({"type": "object", "properties": {}});
        for (place, schema, told) in [
            (
                "Hello/properties/version",
                json!({"type": "string", "pattern": "^0"}),
                "Hello/version: the keyword pattern",
            ),
            (
                "Hello/properties/version",
                json!({"type": "string", "maxLength": 9}),
                "Hello/version: no definition of its own",
            ),
            (
                "Welcome/properties/version",
                json!({"type": "string", "enum": ["a", "b"]}),
                "Welcome/version: no definition of its own",
            ),
            (
                "Welcome/properties/version",
                object,
                "Welcome/version: no definition of its own",
            ),
            (
                "Welcome/properties/version",
                json!({"type": "number"}),
                "Welcome/version: no type of the list",
            ),
            (
                "Welcome/properties/version",
                json!({"type": ["string", "null"]}),
                "Welcome/version: required and null, or neither",
            ),
            (
                "FieldProblem/required",
                json!(["code"]),
                "FieldProblem/description: required and null, or neither",
            ),
            (
                "FieldProblem/required",
                json!(["code", "description", "place"]),
                "FieldProblem: \"place\" is required and no property",
            ),
            (
                "ProtocolRange/properties/major",
                number,
                "ProtocolRange/major: an integer with no width or no limits",
            ),
            (
                "Hello/properties/protocol",
                json!({"$ref": "#/definitions/ProtocolRange", "maxLength": 3}),
                "Hello/protocol: the keyword maxLength",
            ),
            (
                "Hello/properties/capabilities/items",
                json!({"$ref": "#/definitions/Capability"}),
                "Hello/capabilities/items: a reference to no definition of this document",
            ),
            (
                "Hello/additionalProperties",
                json!({"type": "string"}),
                "Hello: additionalProperties is not false",
            ),
            (
                "Welcome/additionalProperties",
                json!(false),
                "Welcome: not open in Greeting",
            ),
            (
                "Greeting/oneOf/0/additionalProperties",
                json!(true),
                "Greeting: a kind that is no closed object with one property, a reference",
            ),
            (
                "Greeting/oneOf/1/properties/refused",
                json!({"type": "string"}),
                "Greeting: a kind that is no closed object with one property, a reference",
            ),
            ("Spare", json!({"type": "string"}), "Spare: in no message"),
            (
                "Welcome/properties/version",
                json!({"type": "string", "const": "a"}),
                "Welcome/version: no definition of its own",
            ),
            (
                "Welcome/properties/version",
                json!({"type": "string", "format": "date-time"}),
                "Welcome/version: the keyword format",
            ),
            (
                "Spare",
                json!({"type": "string", "enum": ["a", 1]}),
                "Spare: a word that is no string",
            ),
            (
                "Spare",
                json!({"type": "string", "const": 1}),
                "Spare: a word that is no string",
            ),
            (
                "Welcome/properties/capabilities/items",
                json!({"type": ["string", "null"]}),
                "Welcome/capabilities: a list whose values may be null",
            ),
            (
                "Welcome/properties/capabilities/maximum",
                json!(1),
                "Welcome/capabilities: the keyword maximum",
            ),
            (
                "Greeting/required",
                json!(["identity"]),
                "Greeting: the keyword required",
            ),
            (
                "Welcome/properties/version",
                json!({"$ref": "#/definitions/Greeting"}),
                "Welcome/version: a message of several kinds inside another",
            ),
            (
                "Request/oneOf/1/properties/command/const",
                json!("add-project"),
                "Request/add-project: no word of its own at the shared tag command",
            ),
            (
                "Request/oneOf/1/properties/command",
                json!({"type": "string"}),
                "Request/: no word of its own at the shared tag command",
            ),
            (
                "Request/oneOf/1/required",
                json!(["project", "repository"]),
                "Request/set-repository: no word of its own at the shared tag command",
            ),
            (
                "Request/oneOf/1/properties/a",
                json!({"type": "string", "const": "a"}),
                "Request/set-repository/a: no definition of its own",
            ),
            (
                "Request/oneOf/1/properties/project",
                json!({"type": "string", "maxLength": 9}),
                "Request/set-repository/project: no definition of its own",
            ),
            (
                "Request/oneOf/1/additionalProperties",
                json!(true),
                "Request: not closed in Request",
            ),
            (
                "ClassEntry/properties/effort",
                json!({"oneOf": [{"type": "null"}, {"$ref": "#/definitions/Keep"}]}),
                "ClassEntry/effort: no definition of its own",
            ),
            (
                "ClassEntry/properties/effort",
                json!({"oneOf": [{"$ref": "#/definitions/Greeting"}, {"type": "null"}]}),
                "ClassEntry/effort: a message of several kinds inside another",
            ),
            (
                "ClassEntry/properties/model",
                json!({"oneOf": [{"$ref": "#/definitions/Keep"}, {"type": "null"}]}),
                "ClassEntry/model: required and null, or neither",
            ),
            (
                "Hello/properties/capabilities/items",
                json!({"oneOf": [{"$ref": "#/definitions/Keep"}, {"type": "null"}]}),
                "Hello/capabilities: a list whose values may be null",
            ),
        ] {
            let mut document = CLIENT.document.clone();
            let (parent, name) = place.rsplit_once('/').unwrap_or(("", place));
            let parent = format!("/definitions/{parent}");
            let parent = document.pointer_mut(parent.trim_end_matches('/')).unwrap();
            match parent {
                Value::Array(kinds) => kinds[name.parse::<usize>().unwrap()] = schema,
                parent => parent[name] = schema,
            }
            let found = wrong(&document);
            assert!(found.iter().any(|found| found == told), "{told}: {found:?}");
        }
    }

    // --- the examples

    // The schema that a value is held to: the one a reference names, also a reference that may be absent, and in a
    // message with a shared tag that of its kind.
    fn resolved<'a>(document: &'a Value, schema: &'a Value, value: &Value) -> &'a Value {
        if let Some(name) = definition(schema) {
            return resolved(document, &document["definitions"][name], value);
        }
        let kinds = schema["oneOf"].as_array().map_or(&[][..], Vec::as_slice);
        match kinds {
            [inner, _] if definition(inner).is_some() => resolved(document, inner, value),
            kinds => {
                let meant = |kind: &&Value| {
                    tag(kind).is_some_and(|(name, word)| value.get(name) == Some(word))
                };
                kinds.iter().find(meant).unwrap_or(schema)
            }
        }
    }

    // the schema of a field, in a message whose one property names its kind that of the kind which has it
    fn property<'a>(schema: &'a Value, name: &str) -> Option<&'a Value> {
        let kinds = schema["oneOf"].as_array();
        let kinds = kinds.map_or(std::slice::from_ref(schema), Vec::as_slice);
        kinds.iter().find_map(|kind| kind["properties"].get(name))
    }

    // A message without its nulls and, where it is not what a type wrote, without what the type drops: the fields that
    // its definition does not name.
    fn kept(document: &Value, schema: &Value, value: &Value, written: bool) -> Value {
        let schema = resolved(document, schema, value);
        match value {
            Value::Object(fields) => {
                let fields = fields.iter().filter(|(_, value)| !value.is_null());
                let fields = fields.filter_map(|(name, value)| {
                    let value = match property(schema, name) {
                        Some(schema) => kept(document, schema, value, written),
                        None => written.then(|| value.clone())?,
                    };
                    Some((name.clone(), value))
                });
                Value::Object(fields.collect())
            }
            Value::Array(values) => {
                let values = values.iter();
                values
                    .map(|value| kept(document, &schema["items"], value, written))
                    .collect()
            }
            value => value.clone(),
        }
    }

    // whether a message holds every property that it may have, and a whole value in each of its lists
    fn is_whole(document: &Value, schema: &Value, value: &Value) -> bool {
        let schema = resolved(document, schema, value);
        match (value, schema["properties"].as_object()) {
            (Value::Object(fields), Some(properties)) => properties.iter().all(|(name, schema)| {
                let value = fields.get(name);
                value.is_some_and(|value| is_whole(document, schema, value))
            }),
            (Value::Object(fields), None) => fields.iter().all(|(name, value)| {
                let schema = property(schema, name);
                schema.is_some_and(|schema| is_whole(document, schema, value))
            }),
            (Value::Array(values), _) => {
                let mut values = values.iter();
                values.any(|value| is_whole(document, &schema["items"], value))
            }
            (value, _) => !value.is_null(),
        }
    }

    // The forms of a message that differ from it in one place: a property left out, one null and one too many, a number
    // at and past each of its limits, and another word, which is base64 text too.
    fn derived(document: &Value, schema: &Value, value: &Value) -> Vec<Value> {
        let schema = resolved(document, schema, value);
        let mut forms = Vec::new();
        match value {
            Value::Object(fields) => {
                let mut more = fields.clone();
                more.insert("one too many".into(), 1.into());
                forms.push(more.into());
                for (name, inner) in fields {
                    let mut less = fields.clone();
                    less.remove(name);
                    forms.push(less.into());
                    let inner = property(schema, name).map(|of| derived(document, of, inner));
                    for inner in inner.into_iter().flatten().chain([Value::Null]) {
                        let mut other = fields.clone();
                        other[name] = inner;
                        forms.push(other.into());
                    }
                }
            }
            Value::Array(values) => {
                for (place, inner) in values.iter().enumerate() {
                    for inner in derived(document, &schema["items"], inner) {
                        let mut other = values.clone();
                        other[place] = inner;
                        forms.push(other.into());
                    }
                }
            }
            Value::Number(_) => {
                let (min, max) = (&schema["minimum"], &schema["maximum"]);
                let below = json!(min.as_i64().unwrap() - 1);
                // 2^64 is a float to serde_json, as it is in a line that holds it
                let above = max.as_u64().unwrap().checked_add(1);
                let above = above.map_or(json!(u64::MAX as f64), Value::from);
                forms.extend([min.clone(), max.clone(), below, above]);
            }
            Value::String(_) => forms.push("another+word".into()),
            _ => {}
        }
        forms
    }

    #[test]
    fn a_number_is_tried_past_the_greatest_limit_too() {
        let schema =
            json!({"type": "integer", "format": "uint64", "minimum": 0, "maximum": u64::MAX});
        let validator = jsonschema::draft7::new(&schema).unwrap();
        let forms = derived(&Value::Null, &schema, &json!(1));
        let taken: Vec<_> = forms.iter().map(|form| validator.is_valid(form)).collect();
        assert_eq!(taken, [true, true, false, false], "{forms:?}");
    }

    // the word or the name of a kind, or none where its message has one form
    fn kind_of(kind: &Value) -> Option<&str> {
        match tag(kind) {
            Some((_, word)) => word.as_str(),
            None => kind["required"][0].as_str(),
        }
    }

    // Every example is a file `<definition>.<name>.json`. A valid one is read and written back, and so is each form of it
    // that the validator of the whole definition takes; the others are refused. One of each kind is whole, so that each
    // property has such forms. A wrong example has one fault, with whose code its name begins.
    #[test]
    fn every_kind_of_a_message_has_a_right_and_a_wrong_example_and_each_is_read_or_refused() {
        for contract in [&*CLIENT, &*MACHINE] {
            let directory = contract.name.strip_suffix(" contract").unwrap();
            let directory = format!(
                "{}/examples/{directory}/{}.{}",
                env!("CARGO_MANIFEST_DIR"),
                contract.protocol.major,
                contract.protocol.max
            );
            // the definitions of messages, each with the kinds it has
            let definitions = &contract.document["definitions"];
            let kinds = messages(&contract.document).flat_map(|(message, _)| {
                let kinds = definitions[message]["oneOf"].as_array();
                let kinds = kinds.map_or(&[][..], Vec::as_slice).iter();
                let mut kinds: Vec<_> = kinds.map(kind_of).collect();
                if kinds.is_empty() {
                    kinds.push(None);
                }
                kinds.into_iter().map(|kind| (message.to_string(), kind))
            });
            let kinds: BTreeSet<_> = kinds.collect();
            for (part, valid) in [("valid", true), ("invalid", false)] {
                let mut met = BTreeSet::new();
                for file in fs::read_dir(Path::new(&directory).join(part)).unwrap() {
                    let file = file.unwrap().path();
                    let line = fs::read(&file).unwrap();
                    let example: Value = serde_json::from_slice(&line).unwrap();
                    let name = file.file_name().unwrap().to_str().unwrap();
                    let (message, name) = name.split_once('.').unwrap();
                    let (document, schema) = (&contract.document, &definitions[message]);
                    if !valid || is_whole(document, schema, &example) {
                        let kind = kinds.iter().filter(|(of, _)| of == message);
                        let named = resolved(document, schema, &example);
                        met.extend(kind.filter(|(_, kind)| {
                            // a kind of a shared tag may have the name of a field of another kind
                            kind.is_none_or(|kind| match tag(named) {
                                Some((_, word)) => word == kind,
                                None => example.get(kind).is_some(),
                            })
                        }));
                    }
                    if valid {
                        let validator = contract.validator(message);
                        assert!(validator.is_valid(&example), "{file:?}");
                        let forms = derived(document, schema, &example);
                        for form in forms.iter().chain([&example]) {
                            let read = back(contract, message, form.to_string().as_bytes());
                            let read = read.map(|read| kept(document, schema, &read, true));
                            let right = validator.is_valid(form);
                            let right = right.then(|| kept(document, schema, form, false));
                            assert_eq!(
                                read.as_ref().ok(),
                                right.as_ref(),
                                "{file:?}: {form}: {read:?}"
                            );
                        }
                    } else {
                        let faults = back(contract, message, &line).unwrap_err();
                        assert!(
                            faults.len() == 1 && name.starts_with(&faults[0].code),
                            "{file:?}: {faults:?}"
                        );
                    }
                }
                let met: Vec<_> = met.into_iter().collect();
                assert_eq!(met, kinds.iter().collect::<Vec<_>>(), "{directory}/{part}");
            }
        }
    }

    // The list of files of a request is found by hand in `Request::files`, and one that it misses would cross without its
    // contents.
    #[test]
    fn a_request_gives_the_list_of_files_that_its_document_has() {
        let kinds = CLIENT.document["definitions"]["Request"]["oneOf"].as_array();
        for kind in kinds.unwrap() {
            let properties = kind["properties"].as_object().unwrap().iter();
            let lists = properties.filter(|(_, of)| definition(&of["items"]) == Some("SentFile"));
            let lists: Vec<_> = lists.map(|(name, _)| name.as_str()).collect();
            let example = format!(
                "{}/examples/client/23.0/valid/Request.{}.json",
                env!("CARGO_MANIFEST_DIR"),
                kind_of(kind).unwrap()
            );
            let mut request: Request = CLIENT.read(&fs::read(example).unwrap()).unwrap();
            let given: Vec<_> = request.files().map(|(name, _)| name).into_iter().collect();
            assert_eq!(given, lists, "{request:?}");
        }
    }
}
