//! Shared description, rendering and parsing of owner answer files.
//!
//! Workflows choose the applicable form and interpret the parsed answer. The
//! CLI supplies its input limits so the displayed limits and validation agree.

use serde_json::{json, Value};
use std::collections::BTreeMap;
use zodchi_core::util::{fail, GatewayError, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldType {
    Text,
    Integer { min: u32, max: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub description: String,
    pub kind: FieldType,
    pub required: bool,
    pub repeated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub name: String,
    pub description: String,
    /// An optional integer immediately following the choice, e.g. `continue 2`.
    pub argument: Option<(u32, u32)>,
    pub fields: Vec<Field>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerForm {
    pub choices: Vec<Choice>,
    /// Complete command-line arguments, separate from answer-file contents.
    pub command: Vec<String>,
    pub flags: Vec<String>,
    pub close_command: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedAnswer {
    pub choice: String,
    pub argument: Option<u32>,
    pub fields: BTreeMap<String, Vec<Value>>,
    pub explanation: String,
}

impl ParsedAnswer {
    pub fn to_json(&self) -> Value {
        json!({ "choice": self.choice, "argument": self.argument, "fields": self.fields, "explanation": self.explanation })
    }
}

impl AnswerForm {
    /// Return the same template and metadata for both status renderers.
    pub fn render(&self, max_chars: usize, max_bytes: usize) -> Value {
        let mut lines = vec![format!(
            "Choose one answer-file form below. Replace placeholders; descriptions are not file contents.\nAnswer file: at most {max_chars} Unicode characters and {max_bytes} bytes, including whitespace and line endings."
        )];
        for choice in &self.choices {
            let argument = choice
                .argument
                .map_or(String::new(), |(min, max)| format!(" <{min}..{max}>"));
            lines.push(format!(
                "{}{} — {}",
                choice.name, argument, choice.description
            ));
            for field in &choice.fields {
                let presence = if field.required {
                    "required"
                } else {
                    "optional"
                };
                let repeat = if field.repeated { ", repeatable" } else { "" };
                let range = match field.kind {
                    FieldType::Text => String::new(),
                    FieldType::Integer { min, max } => format!(", {min}..{max}"),
                };
                lines.push(format!(
                    "  {}: <{}> ({presence}{repeat}{range})",
                    field.name, field.description
                ));
            }
        }
        if !self.flags.is_empty() {
            lines.push(format!(
                "Command flags (not file contents): {}",
                self.flags.join(", ")
            ));
        }
        if let Some(command) = &self.close_command {
            lines.push(format!("Close command: {}", command.join(" ")));
        }
        json!({ "kind": "choices", "template": lines.join("\n"),
            "command": self.command.join(" "), "commandArgs": self.command, "flags": self.flags,
            "closeCommand": self.close_command, "maxChars": max_chars, "maxBytes": max_bytes })
    }

    pub fn parse(&self, bytes: &[u8], max_chars: usize, max_bytes: usize) -> Result<ParsedAnswer> {
        self.parse_inner(bytes, max_chars, max_bytes, false)
    }

    pub fn parse_with_explanation(
        &self,
        bytes: &[u8],
        max_chars: usize,
        max_bytes: usize,
    ) -> Result<ParsedAnswer> {
        self.parse_inner(bytes, max_chars, max_bytes, true)
    }

    fn parse_inner(
        &self,
        bytes: &[u8],
        max_chars: usize,
        max_bytes: usize,
        allow_explanation: bool,
    ) -> Result<ParsedAnswer> {
        if bytes.len() > max_bytes {
            return fail(format!("Answer exceeds {max_bytes} bytes."));
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| GatewayError("Answer is invalid UTF-8.".into()))?;
        if text.contains('\0') || text.chars().count() > max_chars {
            return fail("Answer contains NUL or exceeds the character limit.");
        }
        let mut lines = text.lines();
        let mut header = lines.next().unwrap_or_default().split_whitespace();
        let name = header.next().unwrap_or_default();
        let choice = self
            .choices
            .iter()
            .find(|choice| choice.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| GatewayError("Unknown answer choice.".into()))?;
        let argument = match choice.argument {
            Some((min, max)) => {
                let value = header
                    .next()
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|n| (min..=max).contains(n))
                    .ok_or_else(|| {
                        GatewayError(format!("Choice needs a number from {min} to {max}."))
                    })?;
                Some(value)
            }
            None => None,
        };
        if header.next().is_some() {
            return fail("Unexpected answer choice argument.");
        }
        let mut fields: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        let mut explanation = Vec::new();
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                if !allow_explanation {
                    return fail("Malformed answer field.");
                }
                explanation.push(line);
                continue;
            };
            let name = name.trim();
            let Some(field) = choice.fields.iter().find(|field| field.name == name) else {
                if !allow_explanation
                    || choice
                        .fields
                        .iter()
                        .any(|field| similar_name(name, &field.name))
                {
                    return fail("Unknown answer field.");
                }
                explanation.push(line);
                continue;
            };
            if value.contains('\r') {
                return fail("Malformed answer field.");
            }
            let value = value.trim();
            if value.is_empty() || (!field.repeated && fields.contains_key(name)) {
                return fail("Empty, repeated or malformed answer field.");
            }
            let value = match field.kind {
                FieldType::Text => json!(value),
                FieldType::Integer { min, max } => {
                    let number = value
                        .parse::<u32>()
                        .ok()
                        .filter(|n| (min..=max).contains(n))
                        .ok_or_else(|| {
                            GatewayError(format!(
                                "Field {name} needs a number from {min} to {max}."
                            ))
                        })?;
                    json!(number)
                }
            };
            fields.entry(name.to_string()).or_default().push(value);
        }
        if choice
            .fields
            .iter()
            .any(|field| field.required && !fields.contains_key(&field.name))
        {
            return fail("A required answer field is missing.");
        }
        Ok(ParsedAnswer {
            choice: choice.name.clone(),
            argument,
            fields,
            explanation: explanation.join("\n"),
        })
    }
}

fn similar_name(a: &str, b: &str) -> bool {
    let a: Vec<char> = a.to_ascii_lowercase().chars().collect();
    let b: Vec<char> = b.to_ascii_lowercase().chars().collect();
    if a.len() == b.len() {
        let differences: Vec<usize> = (0..a.len()).filter(|&i| a[i] != b[i]).collect();
        if differences.len() == 2 {
            let (i, j) = (differences[0], differences[1]);
            if j == i + 1 && a[i] == b[j] && a[j] == b[i] {
                return true;
            }
        }
    }
    if a.len().abs_diff(b.len()) > 1 {
        return false;
    }
    let (mut i, mut j, mut edits) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            i += 1;
            j += 1;
            continue;
        }
        edits += 1;
        if a.len() >= b.len() {
            i += 1;
        }
        if b.len() >= a.len() {
            j += 1;
        }
    }
    edits + (a.len() - i) + (b.len() - j) <= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn form() -> AnswerForm {
        AnswerForm {
            choices: vec![
                Choice {
                    name: "continue".into(),
                    description: "Continue the run".into(),
                    argument: Some((1, 32)),
                    fields: vec![Field {
                        name: "direction".into(),
                        description: "one sentence".into(),
                        kind: FieldType::Text,
                        required: false,
                        repeated: false,
                    }],
                },
                Choice {
                    name: "allow".into(),
                    description: "Allow listed lines".into(),
                    argument: None,
                    fields: vec![Field {
                        name: "line".into(),
                        description: "file:line:digest".into(),
                        kind: FieldType::Text,
                        required: true,
                        repeated: true,
                    }],
                },
            ],
            command: vec![
                "zodchi".into(),
                "flow".into(),
                "reply".into(),
                "run".into(),
                "--file".into(),
                "<answer.txt>".into(),
            ],
            flags: vec!["--answered all".into()],
            close_command: Some(vec![
                "zodchi".into(),
                "flow".into(),
                "close".into(),
                "run".into(),
            ]),
        }
    }

    #[test]
    fn choices_fields_and_commands_are_explicit() {
        let form = form();
        let parsed = form
            .parse(b"continue 2\ndirection: Inspect the result.\n", 100, 100)
            .unwrap();
        assert_eq!(parsed.argument, Some(2));
        assert_eq!(
            form.parse(b"CONTINUE 1", 100, 100).unwrap().choice,
            "continue"
        );
        assert_eq!(
            parsed.fields["direction"],
            vec![json!("Inspect the result.")]
        );
        assert_eq!(
            form.parse(b"allow\nline: a:1:abc\nline: b:2:def", 100, 100)
                .unwrap()
                .fields["line"]
                .len(),
            2
        );
        let rendered = form.render(123, 456);
        assert_eq!(rendered["maxChars"], 123);
        assert_eq!(rendered["maxBytes"], 456);
        let template = rendered["template"].as_str().unwrap();
        assert!(template.contains("Command flags (not file contents): --answered all"));
        assert!(template.contains("Close command: zodchi flow close run"));
        assert!(template.contains("direction: <one sentence> (optional)"));
    }

    #[test]
    fn indented_model_field_is_recognized_and_misspelling_rejected() {
        let mut form = form();
        form.choices[0].fields[0].name = "model".into();
        let parsed = form
            .parse(b"continue 1\n  model: chosen", 100, 100)
            .unwrap();
        assert_eq!(parsed.fields["model"], vec![json!("chosen")]);
        assert!(form
            .parse(b"continue 1\n  modle: chosen", 100, 100)
            .is_err());
        assert!(form
            .parse(b"continue 1\nmodel: a\n  model: b", 100, 100)
            .is_err());
    }

    #[test]
    fn explanation_lines_are_retained_and_close_field_names_rejected() {
        let mut form = form();
        form.choices.push(Choice {
            name: "accept".into(),
            description: "Accept".into(),
            argument: None,
            fields: vec![],
        });
        let answer = form
            .parse_with_explanation(b"accept\nReason: reviewed\nMore context", 100, 100)
            .unwrap();
        assert_eq!(
            answer.to_json()["explanation"],
            "Reason: reviewed\nMore context"
        );
        let answer = form
            .parse_with_explanation(
                b"continue 1\nContext: reviewed\ndirection: proceed",
                100,
                100,
            )
            .unwrap();
        assert_eq!(answer.explanation, "Context: reviewed");
        assert!(form
            .parse_with_explanation(b"continue 1\ndirecton: proceed", 100, 100)
            .is_err());
        assert!(form
            .parse_with_explanation(b"continue 1\ndireciton: proceed", 100, 100)
            .is_err());
    }

    #[test]
    fn rejects_bad_encoding_fields_and_both_limits() {
        let form = form();
        for bytes in [
            &b"\xff"[..],
            &b"continue 1\0"[..],
            &b"continue 0"[..],
            &b"continue 33"[..],
            &b"continue 1 extra"[..],
            &b"allow"[..],
            &b"continue 1\ndirection"[..],
            &b"continue 1\nother: x"[..],
            &b"continue 1\ndirection: "[..],
            &b"continue 1\ndirection: text\r"[..],
            &b"continue 1\ndirection: a\ndirection: b"[..],
            &b"continue 1\n\n"[..],
        ] {
            assert!(form.parse(bytes, 100, 100).is_err(), "{bytes:?}");
        }
        let answer = "continue 1\ndirection: é";
        let chars = answer.chars().count();
        assert!(form.parse(answer.as_bytes(), chars, answer.len()).is_ok());
        assert!(form
            .parse(answer.as_bytes(), chars - 1, answer.len())
            .is_err());
        assert!(form
            .parse(answer.as_bytes(), chars, answer.len() - 1)
            .is_err());
    }

    #[test]
    fn integer_fields_are_typed_and_range_checked() {
        let mut form = form();
        form.choices[0].fields.push(Field {
            name: "count".into(),
            description: "count".into(),
            kind: FieldType::Integer { min: 1, max: 3 },
            required: false,
            repeated: false,
        });
        let parsed = form.parse(b"continue 1\ncount: 2", 100, 100).unwrap();
        assert_eq!(parsed.to_json()["fields"]["count"][0], 2);
        assert!(form.parse(b"continue 1\ncount: 4", 100, 100).is_err());
        assert!(form.parse(b"continue 1\ncount: two", 100, 100).is_err());
    }
}
