//! What a tool takes. Each argument is described once, here in Havn's own
//! terms: the schema a client reads and the check of what it sends are both
//! made from that.

use std::ops::RangeInclusive;

use serde_json::{Map, Value, json};

use super::protocol::Fields;

pub(super) struct Param {
    pub name: &'static str,
    kind: Kind,
    /// What it is, for the agent and in the words of a refusal.
    says: &'static str,
    needed: bool,
}

pub(super) enum Kind {
    Text,
    /// A whole number between the two.
    Number(RangeInclusive<u32>),
    /// One of these words.
    OneOf(&'static [&'static str]),
    /// Names, each with a text.
    Texts,
    /// A list of names.
    Names,
}

impl Param {
    pub const fn needed(name: &'static str, kind: Kind, says: &'static str) -> Self {
        Self {
            name,
            kind,
            says,
            needed: true,
        }
    }

    pub const fn optional(name: &'static str, kind: Kind, says: &'static str) -> Self {
        Self {
            name,
            kind,
            says,
            needed: false,
        }
    }

    fn schema(&self) -> Value {
        let text = json!({ "type": "string" });
        let mut schema = match &self.kind {
            Kind::Text => text,
            Kind::Number(range) => {
                json!({ "type": "integer", "minimum": range.start(), "maximum": range.end() })
            }
            Kind::OneOf(words) => json!({ "type": "string", "enum": words }),
            Kind::Texts => json!({ "type": "object", "additionalProperties": text }),
            Kind::Names => json!({ "type": "array", "items": text }),
        };
        schema["description"] = json!(self.says);
        schema
    }

    /// What `value` has to be instead, if it does not fit.
    fn problem(&self, value: &Value) -> Option<String> {
        let (fits, wanted) = match &self.kind {
            Kind::Text => (
                value.as_str().is_some_and(|text| !text.trim().is_empty()),
                "text that is not empty".to_owned(),
            ),
            Kind::Number(range) => (
                value
                    .as_u64()
                    .and_then(|number| u32::try_from(number).ok())
                    .is_some_and(|number| range.contains(&number)),
                format!("a whole number from {} to {}", range.start(), range.end()),
            ),
            Kind::OneOf(words) => (
                value.as_str().is_some_and(|word| words.contains(&word)),
                format!("one of {}", words.join(", ")),
            ),
            Kind::Texts => (
                value
                    .as_object()
                    .is_some_and(|texts| texts.values().all(Value::is_string)),
                "an object with a text for each name".to_owned(),
            ),
            Kind::Names => (
                value
                    .as_array()
                    .is_some_and(|names| names.iter().all(Value::is_string)),
                "a list of names".to_owned(),
            ),
        };
        (!fits).then(|| format!("{} is {wanted}.", self.name))
    }
}

/// The JSON Schema of a tool's arguments.
pub(super) fn schema(params: &[Param]) -> Value {
    if params.is_empty() {
        return json!({ "type": "object", "additionalProperties": false });
    }
    let properties: Map<String, Value> = params
        .iter()
        .map(|param| (param.name.to_owned(), param.schema()))
        .collect();
    let needed = params.iter().filter(|param| param.needed);
    let needed: Vec<&str> = needed.map(|param| param.name).collect();
    json!({
        "type": "object",
        "properties": properties,
        "required": needed,
        "additionalProperties": false,
    })
}

/// The arguments of one call, checked against what its tool takes.
#[derive(Debug)]
pub(super) struct Args(Fields);

impl Args {
    /// Checks `given`, or says in words what is wrong with it.
    pub fn check(params: &[Param], given: Fields) -> Result<Self, String> {
        for name in given.keys() {
            if !params.iter().any(|param| param.name == name) {
                let known: Vec<&str> = params.iter().map(|param| param.name).collect();
                return Err(if known.is_empty() {
                    format!("There is no argument {name}: this tool takes none.")
                } else {
                    format!(
                        "There is no argument {name}. This tool takes {}.",
                        known.join(", ")
                    )
                });
            }
        }
        for param in params {
            match given.get(param.name) {
                None if param.needed => {
                    return Err(format!("{} is missing. {}", param.name, param.says));
                }
                None => {}
                Some(value) => {
                    if let Some(problem) = param.problem(value) {
                        return Err(problem);
                    }
                }
            }
        }
        Ok(Self(given))
    }

    /// The text of an argument, without spaces around it. Empty when it was
    /// left out, which one that is needed never is.
    pub fn text(&self, name: &str) -> &str {
        let value = self.0.get(name).and_then(Value::as_str);
        value.unwrap_or_default().trim()
    }

    /// A number, or `otherwise` when it was left out.
    pub fn number(&self, name: &str, otherwise: u32) -> u32 {
        let value = self.0.get(name).and_then(Value::as_u64);
        value
            .and_then(|number| u32::try_from(number).ok())
            .unwrap_or(otherwise)
    }

    pub fn texts(&self, name: &str) -> impl Iterator<Item = (&str, &str)> {
        let texts = self.0.get(name).and_then(Value::as_object);
        let texts = texts.into_iter().flatten();
        texts.filter_map(|(name, text)| Some((name.as_str(), text.as_str()?)))
    }

    pub fn names(&self, name: &str) -> impl Iterator<Item = &str> {
        let names = self.0.get(name).and_then(Value::as_array);
        names.into_iter().flatten().filter_map(Value::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARAMS: [Param; 3] = [
        Param::needed("app", Kind::Text, "The app's name."),
        Param::optional("replicas", Kind::Number(1..=50), "How many."),
        Param::optional("range", Kind::OneOf(&["live", "hour"]), "How far back."),
    ];

    fn said(given: Value) -> String {
        let Value::Object(given) = given else {
            panic!("arguments are an object")
        };
        Args::check(&PARAMS, given).unwrap_err()
    }

    #[test]
    fn what_does_not_fit_is_said_in_words() {
        assert_eq!(said(json!({})), "app is missing. The app's name.");
        assert_eq!(
            said(json!({ "app": " " })),
            "app is text that is not empty."
        );
        for wrong in [json!(0), json!(51), json!(1.5), json!("3")] {
            assert_eq!(
                said(json!({ "app": "shop", "replicas": wrong })),
                "replicas is a whole number from 1 to 50."
            );
        }
        assert_eq!(
            said(json!({ "app": "shop", "range": "year" })),
            "range is one of live, hour."
        );
        assert_eq!(
            said(json!({ "app": "shop", "force": true })),
            "There is no argument force. This tool takes app, replicas, range."
        );
    }

    #[test]
    fn the_schema_says_what_the_check_goes_by() {
        let schema = schema(&PARAMS);
        assert_eq!(schema["required"], json!(["app"]));
        assert_eq!(schema["properties"]["replicas"]["maximum"], json!(50));
        assert_eq!(schema["additionalProperties"], json!(false));
    }
}
