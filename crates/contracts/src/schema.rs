// The two contracts. Each has one document, the only source of its messages: a line is checked against the definition
// of the message that is expected there, and only then read into the type that was made from it.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use jsonschema::error::ValidationErrorKind;
use jsonschema::{Draft, ValidationError, Validator};
use serde::de::{DeserializeOwned, DeserializeSeed, Error, MapAccess, SeqAccess, Visitor};
use serde::{Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::{
    BringReport, EndReport, FieldProblem, Greeting, HeldReport, Hello, Order, PrepareReport,
    ProtocolRange, PushReport, Reply, Request, Response, SelectedVersion, SentFile, SentRequest,
    SessionReport, UnfinishedReport,
};

// The package versions that each program works with in its peers. The lowest one rises by hand, where an older peer no
// longer fits.
const REQUIRES: &str = ">=0.4.0 <1.0.0";

// The length up to which every fault of a line is told, and of a longer one the first alone: the validator gathers all
// of them before it gives one, and a line of 3 MB with a million faults took 1 GB.
pub(crate) const LISTED: usize = 100_000;

// The schema of `SentRequest` with its request left open, which is held to its own kind apart from it.
const ENVELOPE: &str = "Envelope";

// how much of a name that a peer made up is told
const NAME: usize = 100;

pub static CLIENT: LazyLock<Contract> = LazyLock::new(|| Contract {
    name: "client contract",
    protocol: only(23, 1),
    too_large: "invalid-request",
    document: document(include_str!("../schemas/client/23.1.json")),
    validators: Mutex::default(),
});

pub static MACHINE: LazyLock<Contract> = LazyLock::new(|| Contract {
    name: "machine contract",
    protocol: only(20, 1),
    too_large: "invalid-order",
    document: document(include_str!("../schemas/machine/20.1.json")),
    validators: Mutex::default(),
});

pub struct Contract {
    pub(crate) name: &'static str,
    // the versions this build speaks
    pub protocol: ProtocolRange,
    // the code of the refusal of a message that cannot be read, and of any line past the limit
    pub(crate) too_large: &'static str,
    document: Value,
    // one for each definition and each kind of a message that this program received, made at its first use: all those of
    // the requests take 260 ms in a debug build
    validators: Mutex<BTreeMap<String, Arc<Validator>>>,
}

// A type with the definition it was made from, which stands under one name in each contract that has it.
pub trait Message: Serialize + DeserializeOwned {
    const DEFINITION: &'static str;
    // the definition of the line that carries the content of one of its files
    const CONTENT: &'static str = "SentContent";

    // Its lists of files with their places, in the order in which its text has them, which is that of the alphabet. The
    // contents cross after it.
    fn files(&mut self) -> Vec<(&'static str, &mut Vec<SentFile>)> {
        Vec::new()
    }
}

impl Message for Hello {
    const DEFINITION: &'static str = "Hello";
}

impl Message for Greeting {
    const DEFINITION: &'static str = "Greeting";
}

impl Message for SentRequest {
    const DEFINITION: &'static str = "SentRequest";

    fn files(&mut self) -> Vec<(&'static str, &mut Vec<SentFile>)> {
        match &mut self.request {
            Request::AddSkill { files, .. } => vec![("request/files", files)],
            Request::FileWork { attachments, .. }
            | Request::Answer { attachments, .. }
            | Request::Consent { attachments, .. }
            | Request::Remark { attachments, .. }
            | Request::Back { attachments, .. } => vec![("request/attachments", attachments)],
            _ => Vec::new(),
        }
    }
}

impl Message for Response {
    const DEFINITION: &'static str = "Response";
    const CONTENT: &'static str = "ExportedContent";

    fn files(&mut self) -> Vec<(&'static str, &mut Vec<SentFile>)> {
        match self {
            Response::Ok(Reply::Export { files }) => vec![("ok/files", files)],
            _ => Vec::new(),
        }
    }
}

impl Message for Order {
    const DEFINITION: &'static str = "Order";

    fn files(&mut self) -> Vec<(&'static str, &mut Vec<SentFile>)> {
        match self {
            Order::RunSession(order) => [
                ("children", order.children.as_mut()),
                ("earlier", Some(&mut order.earlier)),
                ("folder", Some(&mut order.folder)),
                ("instructions", Some(&mut order.instructions)),
                ("parent", order.parent.as_mut()),
                ("skills", Some(&mut order.skills)),
            ]
            .into_iter()
            .filter_map(|(list, files)| Some((list, files?)))
            .collect(),
            _ => Vec::new(),
        }
    }
}

impl Message for PrepareReport {
    const DEFINITION: &'static str = "PrepareReport";
}

impl Message for SessionReport {
    const DEFINITION: &'static str = "SessionReport";
    const CONTENT: &'static str = "ReportedContent";

    fn files(&mut self) -> Vec<(&'static str, &mut Vec<SentFile>)> {
        match self {
            SessionReport::HandedOver { files, .. } => vec![("files", files)],
            _ => Vec::new(),
        }
    }
}

impl Message for PushReport {
    const DEFINITION: &'static str = "PushReport";
}

impl Message for BringReport {
    const DEFINITION: &'static str = "BringReport";
}

impl Message for EndReport {
    const DEFINITION: &'static str = "EndReport";
}

impl Message for UnfinishedReport {
    const DEFINITION: &'static str = "UnfinishedReport";
}

impl Message for HeldReport {
    const DEFINITION: &'static str = "HeldReport";
}

fn only(major: u32, minor: u32) -> ProtocolRange {
    let (min, max) = (minor, minor);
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
        self.read_as(T::DEFINITION, line)
    }

    // the same for a type that serves more than one definition
    pub(crate) fn read_as<T: DeserializeOwned>(
        &self,
        definition: &str,
        line: &[u8],
    ) -> Result<T, Vec<FieldProblem>> {
        let whole = |description: String| vec![problem("invalid-value", None, description)];
        let value = value(line).map_err(|error| whole(error.to_string()))?;
        let faults = self.faults(definition, &value, line.len() <= LISTED);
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
    // every kind, copies the value for each and tells one fault for all of them. So a request is taken out of its
    // envelope first.
    fn faults(&self, definition: &str, value: &Value, all: bool) -> Vec<FieldProblem> {
        let told = if all { usize::MAX } else { 1 };
        if let (SentRequest::DEFINITION, Some(request)) = (definition, value.get("request")) {
            let inner = within(Some("request"), self.faults("Request", request, all));
            let envelope = self.validated(ENVELOPE, value, all);
            return inner.into_iter().chain(envelope).take(told).collect();
        }
        let Some(kinds) = self.document["definitions"][definition]["oneOf"].as_array() else {
            return self.validated(definition, value, all);
        };
        let nameless = |field| {
            let told = "it names no kind of this message";
            vec![problem("invalid-value", field, told.into())]
        };
        let written_out = |kind| written_out(&self.document, kind);
        if let (Some((tag, _)), Some(fields)) = (tag(written_out(&kinds[0])), value.as_object()) {
            let Some(word) = fields.get(tag) else {
                return vec![missing(None, tag)];
            };
            let named = |kind| written_out(kind)["properties"][tag]["const"] == *word;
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
            // Where a value may be absent, the validator tells that it is neither null nor right, and of a message of
            // several kinds that it is none of them. What is wrong with it is told by the definition of its reference
            // or by that of the message.
            ValidationErrorKind::OneOfNotValid { .. } => {
                let choice = error.schema_path().as_str();
                let message = choice.strip_prefix("/definitions/");
                let message = message.and_then(|path| path.strip_suffix("/oneOf"));
                let message = message.filter(|name| !name.contains('/'));
                let reference = self.document.pointer(&format!("{choice}/0"));
                let inner = message.or_else(|| reference.and_then(definition));
                let inner = inner.expect("a choice inside a message has a definition");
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
            if schema == ENVELOPE {
                let mut envelope = document["definitions"][SentRequest::DEFINITION].clone();
                envelope["properties"]["request"] = true.into();
                document["definitions"][ENVELOPE] = envelope;
            }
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

// a kind of a message, which stands in its place or has a definition of its own
fn written_out<'a>(document: &'a Value, kind: &'a Value) -> &'a Value {
    definition(kind).map_or(kind, |name| &document["definitions"][name])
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

// the schema that a reference names, also a reference that may be absent
fn referred<'a>(document: &'a Value, schema: &'a Value) -> &'a Value {
    let kinds = schema["oneOf"].as_array().map_or(&[][..], Vec::as_slice);
    match kinds {
        [inner, null] if null["type"] == "null" => written_out(document, inner),
        _ => written_out(document, schema),
    }
}

fn kinds<'a>(document: &'a Value, schema: &'a Value) -> Vec<&'a Value> {
    let kinds = referred(document, schema)["oneOf"].as_array();
    let kinds = kinds.into_iter().flatten();
    kinds.map(|kind| written_out(document, kind)).collect()
}

// The schema that a value is held to: the one a reference names, and in a message with a shared tag that of its kind.
fn resolved<'a>(document: &'a Value, schema: &'a Value, value: &Value) -> &'a Value {
    let mut kinds = kinds(document, schema).into_iter();
    let meant = |kind: &&Value| tag(kind).is_some_and(|(name, word)| value.get(name) == Some(word));
    kinds
        .find(meant)
        .unwrap_or_else(|| referred(document, schema))
}

// the schema of a field, in a message whose one property names its kind that of the kind which has it
fn property<'a>(schema: &'a Value, name: &str) -> Option<&'a Value> {
    let kinds = schema["oneOf"].as_array();
    let kinds = kinds.map_or(std::slice::from_ref(schema), Vec::as_slice);
    kinds.iter().find_map(|kind| kind["properties"].get(name))
}

impl Response {
    // The object that the command line program prints. The message itself leaves out what is absent, and here it is
    // null.
    pub fn with_nulls(&self) -> Value {
        let document = &CLIENT.document;
        let mut value = serde_json::to_value(self).expect("a response is JSON");
        fill(
            document,
            &document["definitions"][Self::DEFINITION],
            &mut value,
        );
        value
    }
}

fn fill(document: &Value, schema: &Value, value: &mut Value) {
    let schema = resolved(document, schema, value);
    match value {
        Value::Object(fields) => {
            for (name, value) in fields.iter_mut() {
                if let Some(schema) = property(schema, name) {
                    fill(document, schema, value);
                }
            }
            for name in schema["properties"]
                .as_object()
                .into_iter()
                .flat_map(Map::keys)
            {
                fields.entry(name).or_insert(Value::Null);
            }
        }
        Value::Array(values) => {
            for value in values {
                fill(document, &schema["items"], value);
            }
        }
        _ => {}
    }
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

    use serde_json::json;

    use super::*;
    use crate::messages::SentContent;
    use crate::{Asked, ExecutorView, StatusView, WorkLine};

    // the definitions that are messages, and whether one is sent to ask or to answer
    const MESSAGES: [(&str, bool); 15] = [
        ("Hello", true),
        ("Greeting", false),
        ("SentRequest", true),
        ("Order", true),
        ("SentContent", true),
        ("Response", false),
        ("ExportedContent", false),
        ("PrepareReport", false),
        ("SessionReport", false),
        ("PushReport", false),
        ("BringReport", false),
        ("EndReport", false),
        ("UnfinishedReport", false),
        ("HeldReport", false),
        ("ReportedContent", false),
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
        fn written(message: impl Serialize) -> Value {
            serde_json::to_value(message).unwrap()
        }
        match definition {
            "Hello" => contract.read::<Hello>(line).map(written),
            "Greeting" => contract.read::<Greeting>(line).map(written),
            "SentRequest" => contract.read::<SentRequest>(line).map(written),
            // it stands inside the one before, and has an example of each of its kinds
            "Request" => contract.read_as::<Request>("Request", line).map(written),
            "Response" => contract.read::<Response>(line).map(written),
            "Order" => contract.read::<Order>(line).map(written),
            "PrepareReport" => contract.read::<PrepareReport>(line).map(written),
            "SessionReport" => contract.read::<SessionReport>(line).map(written),
            "PushReport" => contract.read::<PushReport>(line).map(written),
            "BringReport" => contract.read::<BringReport>(line).map(written),
            "EndReport" => contract.read::<EndReport>(line).map(written),
            "UnfinishedReport" => contract.read::<UnfinishedReport>(line).map(written),
            "HeldReport" => contract.read::<HeldReport>(line).map(written),
            SentRequest::CONTENT | Response::CONTENT | SessionReport::CONTENT => {
                let content = contract.read_as::<SentContent>(definition, line);
                content.map(written)
            }
            _ => panic!("no message is read as {definition}"),
        }
    }

    fn hello() -> Value {
        let hello = CLIENT.hello("factory", "0.4.0");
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
            let sent = json!({"request": request}).to_string();
            let mut faults = CLIENT.read::<SentRequest>(sent.as_bytes()).unwrap_err();
            for fault in &mut faults {
                let place = fault.field.take().unwrap();
                let inside = place.strip_prefix("request").unwrap();
                fault.field = inside.strip_prefix('/').map(str::to_string);
            }
            faults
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
    fn a_fault_deep_inside_a_reply_is_told_by_the_kind_that_it_stands_in() {
        let line = |status: Value| json!({"work": "w1", "project": "p", "flow": "f", "harness": "h", "status": status});
        let stop = json!({"state": "stopped", "step": "Build", "stop": "hunter2", "commands": []});
        let works = [
            line(json!({"state": "hunter2", "step": "Build"})),
            line(stop),
            line(json!("hunter2")),
            line(json!({"state": "running", "step": "Build", "hunter2": 1})),
        ];
        let reply = json!({"ok": {"reply": "works", "works": works}});
        let faults = CLIENT.read::<Response>(reply.to_string().as_bytes());
        let faults = faults.unwrap_err();
        assert_eq!(
            places(&faults),
            [
                ("invalid-value", Some("ok/works/0/status/state")),
                ("invalid-value", Some("ok/works/1/status/stop")),
                ("invalid-value", Some("ok/works/2/status")),
                ("missing-field", Some("ok/works/1/status/reason")),
            ]
        );
        assert!(!format!("{faults:?}").contains("hunter2"), "{faults:?}");

        // the first one alone in a long reply
        let works = vec![line(json!({"state": "hunter2"})); LISTED / 50];
        let reply = json!({"ok": {"reply": "works", "works": works}});
        let faults = CLIENT.read::<Response>(reply.to_string().as_bytes());
        assert_eq!(
            places(&faults.unwrap_err()),
            [("invalid-value", Some("ok/works/0/status/state"))]
        );
    }

    // an order, whose kinds are definitions of their own, and a message of several kinds inside another
    #[test]
    fn an_order_is_held_to_the_kind_it_names_and_so_is_a_message_of_several_kinds_inside_another() {
        let example = include_str!("../examples/machine/20.0/valid/Order.run-session.json");
        let mut order: Value = serde_json::from_str(example).unwrap();
        order["note"] = json!(7);
        order["class"] = json!("hunter2");
        order["folder"][1]["content"] = json!("hunter2");
        let faults = |start: Value| {
            let mut order = order.clone();
            order["start"] = start;
            let faults = MACHINE.read::<Order>(order.to_string().as_bytes());
            let faults = faults.unwrap_err();
            assert!(!format!("{faults:?}").contains("hunter2"), "{faults:?}");
            faults
        };
        let others = [
            ("invalid-value", Some("note")),
            ("unknown-field", Some("class")),
            ("unknown-field", Some("folder/1/content")),
        ];
        for (start, at_start) in [
            (
                json!({"start": "fresh", "interrupted": 7, "new": "hunter2"}),
                &[
                    ("invalid-value", Some("start/interrupted")),
                    ("unknown-field", Some("start/new")),
                ][..],
            ),
            (
                json!({"start": "hunter2"}),
                &[("invalid-value", Some("start/start"))],
            ),
            (json!({}), &[("missing-field", Some("start/start"))]),
            (json!("hunter2"), &[("invalid-value", Some("start"))]),
        ] {
            let mut right = [&others[..], at_start].concat();
            right.sort();
            assert_eq!(places(&faults(start)), right);
        }

        // the same where it may be absent
        let cause = json!({"cause": "limit", "resets_at": "hunter2"});
        let report = json!({"session": "unfinished", "reason": "", "known": true, "cause": cause,
            "usage": {"seconds": 1, "limits": []}});
        let faults = MACHINE.read::<SessionReport>(report.to_string().as_bytes());
        assert_eq!(
            places(&faults.unwrap_err()),
            [("invalid-value", Some("cause/resets_at"))]
        );
    }

    #[test]
    fn a_value_that_a_response_leaves_out_is_filled_in_as_null_wherever_the_document_names_it() {
        let asked = Asked {
            question: "Which?".into(),
            recommendation: None,
        };
        let line = WorkLine {
            work: "w1".into(),
            project: "bookshop".into(),
            flow: "build".into(),
            harness: "codex".into(),
            parent: None,
            status: StatusView::WaitingAnswer {
                step: "Build".into(),
                questions: vec![asked],
            },
        };
        let works = Response::Ok(Reply::Works { works: vec![line] });
        let question = json!({"question": "Which?", "recommendation": null});
        let status = json!({"state": "waiting-answer", "step": "Build", "questions": [question]});
        let line = json!({"work": "w1", "project": "bookshop", "flow": "build", "harness": "codex",
            "parent": null, "status": status});
        assert_eq!(
            works.with_nulls(),
            json!({"ok": {"reply": "works", "works": [line]}})
        );

        let executor = ExecutorView {
            state: "stopped".into(),
            version: None,
            stopped_by_owner: false,
            sessions: Some(Vec::new()),
        };
        let status = Response::Ok(Reply::Status {
            engine: None,
            executor: Some(executor),
            suspended: None,
            store_bytes: None,
            last_backup: None,
            findings: None,
        });
        let executor = json!({"state": "stopped", "version": null, "stopped_by_owner": false,
            "sessions": []});
        let reply = json!({"reply": "status", "engine": null, "executor": executor,
            "suspended": null, "store_bytes": null, "last_backup": null, "findings": null});
        assert_eq!(status.with_nulls(), json!({ "ok": reply }));
        // the message itself leaves them out
        let written = serde_json::to_value(&status).unwrap();
        let fields: Vec<_> = written["ok"].as_object().unwrap().keys().collect();
        assert_eq!(fields, ["executor", "reply"]);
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
        let request = json!({"command": "set-harness-class", "harness": "codex", "class": "fast", "entry": entry});
        let long = json!({"request": request, "other": 1});
        let contract = Contract {
            document: CLIENT.document.clone(),
            validators: Mutex::default(),
            protocol: CLIENT.protocol.clone(),
            ..*CLIENT
        };
        let faults = contract.read::<SentRequest>(long.to_string().as_bytes());
        assert_eq!(faults.unwrap_err().len(), 1);
        // no validator ran that holds the other kinds, each of which would copy the request
        let ran = contract.validators.into_inner().unwrap();
        let ran: Vec<_> = ran.into_keys().collect();
        let kinds = CLIENT.document["definitions"]["Request"]["oneOf"].as_array();
        let named = |kind: &Value| kind["properties"]["command"]["const"] == "set-harness-class";
        let at = kinds.unwrap().iter().position(named).unwrap();
        assert_eq!(
            ran,
            ["ClassEntry", ENVELOPE, &format!("Request/oneOf/{at}")]
        );
    }

    #[test]
    fn what_no_definition_can_tell_is_one_fault_of_the_whole_message() {
        let right = hello().to_string();
        let twice = right.replacen('{', r#"{"version":"hunter2","#, 1);
        // the column where the second one ends
        let again = twice.rfind(r#":"0.4.0""#).unwrap();
        let again = format!("an object names a field twice at line 1 column {again}");
        let fraction = right.replace(r#""min":1"#, r#""min":1.0"#);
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
        assert_eq!(read, CLIENT.hello("factory", "0.4.0"));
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
            if inner.is_none() {
                fault("a reference to no definition of this document");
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
            if let Some((name, _)) = tag(written_out(document, &kinds[0])) {
                let mut words = BTreeSet::new();
                for kind in kinds {
                    let kind = written_out(document, kind);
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
        // a kind with a definition of its own is checked with its message, which knows the shared tag
        let kinds = definitions
            .values()
            .filter_map(|schema| schema["oneOf"].as_array());
        let kinds: Vec<_> = kinds.flatten().filter_map(definition).collect();
        for (name, schema) in definitions {
            if !kinds.contains(&name.as_str()) {
                walk(document, schema, name, true, &mut wrong);
            }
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
        // The types that serve both contracts are made from the document of the Machine contract. Its welcome alone
        // tells whether new work is taken.
        let mut machine = MACHINE.document.clone();
        let welcome = machine["definitions"]["Welcome"]["properties"].as_object_mut();
        welcome.unwrap().remove("refuses_work").unwrap();
        for shared in ["Hello", "Greeting", "Failure", "RepositoryCommit"] {
            let [client, machine] = [&CLIENT.document, &machine].map(|document| {
                let mut found = BTreeSet::new();
                reached(document, shared, &mut found);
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
                "Request: not closed in SentRequest",
            ),
            (
                "StatusView/oneOf/0/additionalProperties",
                json!(false),
                "StatusView: not open in Response",
            ),
            (
                "ClassEntry/properties/effort",
                json!({"oneOf": [{"type": "null"}, {"$ref": "#/definitions/Keep"}]}),
                "ClassEntry/effort: no definition of its own",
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
            // a kind that is a reference
            (
                "EndWork/properties/order/const",
                json!("run-session"),
                "Order/run-session: no word of its own at the shared tag order",
            ),
            (
                "EndWork/properties/work",
                json!({"type": "string", "maxLength": 9}),
                "Order/end-work/work: no definition of its own",
            ),
            (
                "EndWork/additionalProperties",
                json!(true),
                "EndWork: not closed in Order",
            ),
            (
                "Order/oneOf/0",
                json!({"$ref": "#/definitions/Hello"}),
                "Order: a kind that is no closed object with one property, a reference",
            ),
        ] {
            let of_order = place.starts_with("EndWork") || place.starts_with("Order");
            let contract = if of_order { &MACHINE } else { &CLIENT };
            let mut document = contract.document.clone();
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

    // The forms of a message that differ from it in one place: a property left out, one null and one too many, also one
    // that another kind has, a number at and past each of its limits, and another word, which is base64 text too.
    fn derived(document: &Value, schema: &Value, value: &Value) -> Vec<Value> {
        let others = kinds(document, schema).into_iter();
        let others = others.filter_map(|kind| kind["properties"].as_object());
        let others: BTreeSet<_> = others.flat_map(Map::keys).collect();
        let schema = resolved(document, schema, value);
        let mut forms = Vec::new();
        match value {
            Value::Object(fields) => {
                let others = others.into_iter().map(String::as_str);
                for name in others.chain(["one too many"]) {
                    if !fields.contains_key(name) {
                        let mut more = fields.clone();
                        more.insert(name.into(), 1.into());
                        forms.push(more.into());
                    }
                }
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

    // the word or the name of a kind
    fn kind_of(kind: &Value) -> Option<&str> {
        match tag(kind) {
            Some((_, word)) => word.as_str(),
            None => kind["required"][0].as_str(),
        }
    }

    // Each kind of every definition that the messages of a document are built of, and each message that has one form. Of
    // an open kind of a message itself with nothing but its name no example is wrong.
    fn forms(document: &Value, valid: bool) -> BTreeSet<(&str, &str)> {
        let mut forms = BTreeSet::new();
        for (message, _) in messages(document) {
            let mut names = BTreeSet::new();
            reached(document, message, &mut names);
            for name in names {
                let schema = &document["definitions"][name];
                if name == message && schema.get("oneOf").is_none() {
                    forms.insert((name, ""));
                }
                let kinds = kinds(document, schema).into_iter().filter(|kind| {
                    let fields = kind["properties"].as_object().unwrap().len();
                    valid || name != message || fields > 1 || kind["additionalProperties"] == false
                });
                forms.extend(kinds.filter_map(kind_of).map(|kind| (name, kind)));
            }
        }
        forms
    }

    // the same of those that a value has, and of a valid one those alone in which it is whole
    fn met<'a>(
        document: &'a Value,
        name: &'a str,
        value: &Value,
        valid: bool,
        found: &mut BTreeSet<(&'a str, &'a str)>,
    ) {
        let of = &document["definitions"][name];
        let schema = resolved(document, of, value);
        let kind = match (tag(schema), of["oneOf"].as_array()) {
            (Some((_, word)), _) => word.as_str(),
            (None, Some(_)) => {
                // a kind of a shared tag may have the name of a field of another kind
                let kinds = kinds(document, of).into_iter();
                let mut kinds = kinds.filter(|kind| tag(kind).is_none());
                kinds.find_map(|kind| kind_of(kind).filter(|kind| value.get(kind).is_some()))
            }
            (None, None) => Some(""),
        };
        if let Some(kind) = kind
            && (!valid || is_whole(document, of, value))
        {
            found.insert((name, kind));
        }
        for (field, value) in value.as_object().into_iter().flatten() {
            let Some(schema) = property(schema, field) else {
                continue;
            };
            let values = value
                .as_array()
                .map_or(std::slice::from_ref(value), Vec::as_slice);
            let of = schema.get("items").unwrap_or(schema);
            if let Some(name) = definition(of).or_else(|| definition(&of["oneOf"][0])) {
                for value in values {
                    met(document, name, value, valid, found);
                }
            }
        }
    }

    // The directories of the examples: that of each minor of the major up to the one this build speaks. One holds only
    // what is new in its minor, so it may miss.
    fn examples(contract: &Contract) -> Vec<String> {
        let name = contract.name.strip_suffix(" contract").unwrap();
        let ProtocolRange { major, max, .. } = contract.protocol;
        let directory = concat!(env!("CARGO_MANIFEST_DIR"), "/examples");
        let minors = 0..=max;
        minors
            .map(|minor| format!("{directory}/{name}/{major}.{minor}"))
            .collect()
    }

    // Every example is a file `<definition>.<name>.json`. A valid one is read and written back, and so is each form of it
    // that the validator of the whole definition takes; the others are refused. One of each kind is whole, so that each
    // property has such forms. A wrong example has one fault, with whose code its name begins. One of an earlier minor
    // that is read otherwise now shows a change that is none of a minor.
    #[test]
    fn every_kind_of_a_message_has_a_right_and_a_wrong_example_and_each_is_read_or_refused() {
        for contract in [&*CLIENT, &*MACHINE] {
            let document = &contract.document;
            let definitions = document["definitions"].as_object().unwrap();
            for (part, valid) in [("valid", true), ("invalid", false)] {
                let forms = forms(document, valid);
                let mut found = BTreeSet::new();
                let directories = examples(contract).into_iter();
                let files =
                    directories.filter_map(|of| fs::read_dir(Path::new(&of).join(part)).ok());
                for file in files.flatten() {
                    let file = file.unwrap().path();
                    let line = fs::read(&file).unwrap();
                    let example: Value = serde_json::from_slice(&line).unwrap();
                    let name = file.file_name().unwrap().to_str().unwrap();
                    let (message, name) = name.split_once('.').unwrap();
                    let (message, schema) = definitions.get_key_value(message).unwrap();
                    met(document, message, &example, valid, &mut found);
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
                let without: Vec<_> = forms.difference(&found).collect();
                assert_eq!(without, [&("", ""); 0], "{part} of the {}", contract.name);
            }
        }
    }

    // The lists of files of a message are found by hand in `Message::files`, and one that it misses would cross without
    // its contents.
    #[test]
    fn a_message_gives_the_lists_of_files_that_its_document_has_in_the_order_of_its_text() {
        // the places it gives, and its text
        fn given<T: Message>(contract: &Contract, line: &[u8]) -> (Vec<&'static str>, String) {
            let mut message = contract.read::<T>(line).unwrap();
            let text = serde_json::to_string(&message).unwrap();
            (
                message.files().iter().map(|(place, _)| *place).collect(),
                text,
            )
        }
        // a request stands in its envelope
        fn given_sent(contract: &Contract, line: &[u8]) -> (Vec<&'static str>, String) {
            let sent = SentRequest {
                identity: None,
                sent_at: None,
                request: contract.read_as("Request", line).unwrap(),
            };
            given::<SentRequest>(contract, &serde_json::to_vec(&sent).unwrap())
        }
        type Given = fn(&Contract, &[u8]) -> (Vec<&'static str>, String);
        for (contract, message, given) in [
            (&*CLIENT, "Request", given_sent as Given),
            (&*CLIENT, "Response", given::<Response>),
            (&*MACHINE, "Order", given::<Order>),
            (&*MACHINE, "PrepareReport", given::<PrepareReport>),
            (&*MACHINE, "SessionReport", given::<SessionReport>),
            (&*MACHINE, "PushReport", given::<PushReport>),
            (&*MACHINE, "BringReport", given::<BringReport>),
            (&*MACHINE, "EndReport", given::<EndReport>),
            (&*MACHINE, "UnfinishedReport", given::<UnfinishedReport>),
            (&*MACHINE, "HeldReport", given::<HeldReport>),
        ] {
            let document = &contract.document;
            let (name, place) = match message {
                "Request" => (message, "request/"),
                "Response" => ("Reply", "ok/"),
                _ => (message, ""),
            };
            for kind in kinds(document, &document["definitions"][name]) {
                let properties = kind["properties"].as_object().unwrap().iter();
                let lists = properties.filter(|(_, of)| {
                    let file = definition(&of["items"]);
                    matches!(file, Some("SentFile" | "ExportedFile" | "ReportedFile"))
                });
                let lists: Vec<_> = lists.map(|(name, _)| format!("{place}{name}")).collect();
                let example = format!("valid/{message}.{}.json", kind_of(kind).unwrap());
                // the newest first, which is whole where a later minor gave the kind a field
                let mut directories = examples(contract).into_iter().rev();
                let example =
                    directories.find_map(|of| fs::read(Path::new(&of).join(&example)).ok());
                let (given, text) = given(contract, &example.unwrap());
                assert_eq!(given, lists, "{text}");
                let place = |name| text.find(&format!("\"{name}\":["));
                assert!(given.is_sorted_by_key(place), "{text}");
            }
        }
    }
}
