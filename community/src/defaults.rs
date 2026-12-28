//! Compare a project's measured values, not the spelling of its source or a particular UI.
use serde_json::Number;
use std::collections::BTreeMap;

pub(crate) type Baseline = BTreeMap<String, Snapshot>;

struct Reading {
    initial: Number,
    readback: Number,
    reset: Number,
}

pub(crate) struct Snapshot(BTreeMap<String, Reading>);

impl Snapshot {
    /// The observer writes just one nonempty object. Never accept a partial stream or
    /// echo arbitrary output from a successful program into a correction request.
    pub(crate) fn read(output: &zodchi_proc::Output, limit: usize) -> Option<Self> {
        if output.omitted != 0 {
            return None;
        }
        let text = std::str::from_utf8(&output.bytes).ok()?;
        let value = zodchi_json::parse(text, limit).ok()?;
        let mut fields = BTreeMap::new();
        for (name, row) in value.as_object()? {
            if !zodchi_json::slug(name) || row.as_object()?.len() != 3 {
                return None;
            }
            let number = |key: &str| row.get(key)?.as_number().cloned();
            fields.insert(
                name.clone(),
                Reading {
                    initial: number("initial")?,
                    readback: number("readback")?,
                    reset: number("reset")?,
                },
            );
        }
        (!fields.is_empty()).then_some(Self(fields))
    }

    /// An old mismatch must be repairable, not silently grandfathered. Even if
    /// all three new values agree, their target is the *original intent*.
    pub(crate) fn verify(&self, after: &Self) -> Result<(), String> {
        let mut errors = Vec::new();
        for (name, old) in &self.0 {
            let Some(new) = after.0.get(name) else {
                return Err(format!("Missing observation for {name}"));
            };
            let wanted = &old.initial;
            if new.initial != *wanted || new.readback != *wanted || new.reset != *wanted {
                errors.push(format!(
                    "{name}: expected {wanted}; before: readback {}, reset {}; after: initial {}, readback {}, reset {}",
                    old.readback, old.reset, new.initial, new.readback, new.reset
                ));
            }
        }
        if let Some(name) = after.0.keys().find(|key| !self.0.contains_key(*key)) {
            return Err(format!("No original observation for {name}"));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }
}
