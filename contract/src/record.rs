use crate::{
    strict, Answer, Failure, FailureKind, Fault, Format, Image, Kind, Limits, Parts, Request,
    Schema, Spent, Usage,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::time::Duration;

type Object = Map<String, Value>;

fn encode(mut value: Value) -> Vec<u8> {
    value.sort_all_objects();
    value.to_string().into_bytes()
}

fn record(bytes: &[u8], limit: usize, root: &str, fields: &[&str]) -> Result<Object, Fault> {
    if bytes.len() > limit {
        return Err(Fault::limit(root));
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Fault::syntax(root))?;
    let Value::Object(map) = strict(text, limit, root)? else {
        return Err(Fault::invalid(root, "a record object"));
    };
    if map.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(Fault::new(
            Kind::Version,
            "version",
            "Expected integer record version 1",
            "Supply a record in version 1",
        ));
    }
    if map
        .keys()
        .any(|key| key != "version" && !fields.contains(&key.as_str()))
    {
        return Err(Fault::invalid(root, "only the declared record fields"));
    }
    Ok(map)
}

fn field<'a>(map: &'a Object, key: &str) -> Result<&'a Value, Fault> {
    map.get(key)
        .ok_or_else(|| Fault::invalid(key, "a required field"))
}

fn string(map: &Object, key: &str) -> Result<String, Fault> {
    field(map, key)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Fault::invalid(key, "a string"))
}

fn nonblank(map: &Object, key: &str) -> Result<String, Fault> {
    let value = string(map, key)?;
    if value.trim().is_empty() {
        return Err(Fault::invalid(key, "a nonblank string"));
    }
    Ok(value)
}

fn boolean(map: &Object, key: &str) -> Result<bool, Fault> {
    field(map, key)?
        .as_bool()
        .ok_or_else(|| Fault::invalid(key, "a boolean"))
}

fn array<'a>(map: &'a Object, key: &str) -> Result<&'a [Value], Fault> {
    field(map, key)?
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| Fault::invalid(key, "an array"))
}

fn duration(value: Duration) -> Value {
    json!([value.as_secs(), value.subsec_nanos()])
}

fn read_duration(map: &Object, key: &str) -> Result<Duration, Fault> {
    let invalid = || Fault::invalid(key, "integer seconds and nanoseconds below one billion");
    let [seconds, nanos] = array(map, key)? else {
        return Err(invalid());
    };
    let seconds = seconds.as_u64().ok_or_else(invalid)?;
    let nanos = nanos
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n < 1_000_000_000)
        .ok_or_else(invalid)?;
    Ok(Duration::new(seconds, nanos))
}

fn image_record(image: &Image) -> Value {
    let format = match image.format() {
        Format::Png => "png",
        Format::Jpeg => "jpeg",
        Format::Webp => "webp",
    };
    json!({
        "format": format,
        "length": image.bytes().len(),
        "sha256": zodchi_json::hex(&Sha256::digest(image.bytes())),
    })
}

fn image_error(place: &str) -> Fault {
    Fault::new(
        Kind::Image,
        place,
        "The supplied images do not match the record",
        "Supply the original images in their recorded order",
    )
}

fn check_images(records: &[Value], images: &[Image]) -> Result<(), Fault> {
    if records.len() != images.len() {
        return Err(image_error("images"));
    }
    for (i, (record, image)) in records.iter().zip(images).enumerate() {
        let place = format!("images[{i}]");
        let map = record
            .as_object()
            .ok_or_else(|| Fault::invalid(&place, "an image descriptor object"))?;
        if map
            .keys()
            .any(|key| !matches!(key.as_str(), "format" | "length" | "sha256"))
        {
            return Err(Fault::invalid(&place, "only format, length and sha256"));
        }
        for key in ["format", "length", "sha256"] {
            let valid = map.get(key).is_some_and(|v| match key {
                "length" => v.is_u64(),
                _ => v.is_string(),
            });
            if !valid {
                return Err(Fault::invalid(
                    &format!("{place}.{key}"),
                    "a correctly typed image descriptor field",
                ));
            }
        }
        // Compare against actual bytes, never allocate from a declared length.
        if record != &image_record(image) {
            return Err(image_error(&place));
        }
    }
    Ok(())
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        let p = self.parts();
        let images: Vec<_> = p.images.iter().map(image_record).collect();
        let mut value = json!({
            "constant": p.constant,
            "effort": p.effort,
            "fast": p.fast,
            "images": images,
            "instructions": p.instructions,
            "model": p.model,
            "provider": p.provider,
            "schema": p.schema.as_ref().map(Schema::value),
            "timeout": duration(p.timeout),
            "varying": p.varying,
            "version": 1,
            "web": p.web,
        });
        if let (true, Value::Object(map)) = (self.generates_image(), &mut value) {
            map.insert("output".into(), "image".into());
        }
        encode(value)
    }

    pub fn digest(&self) -> [u8; 32] {
        Sha256::digest(self.encode()).into()
    }

    pub fn decode(bytes: &[u8], images: Vec<Image>, limits: Limits) -> Result<Self, Fault> {
        let limit = 70_000_usize
            .saturating_add(limits.text.saturating_mul(6))
            .saturating_add(limits.images.saturating_mul(160));
        let fields = [
            "output",
            "constant",
            "effort",
            "fast",
            "images",
            "instructions",
            "model",
            "provider",
            "schema",
            "timeout",
            "varying",
            "web",
        ];
        let map = record(bytes, limit, "request", &fields)?;
        let effort = match field(&map, "effort")? {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            _ => return Err(Fault::invalid("effort", "a string or null")),
        };
        let schema = match field(&map, "schema")? {
            Value::Null => None,
            value @ Value::Object(_) => Some(Schema::from_value(value.clone())?),
            _ => return Err(Fault::invalid("schema", "an object or null")),
        };
        let records = array(&map, "images")?;
        let parts = Parts {
            provider: string(&map, "provider")?,
            model: string(&map, "model")?,
            effort,
            fast: boolean(&map, "fast")?,
            web: boolean(&map, "web")?,
            instructions: string(&map, "instructions")?,
            constant: string(&map, "constant")?,
            varying: string(&map, "varying")?,
            schema,
            images,
            timeout: read_duration(&map, "timeout")?,
        };
        let request = Self::new(parts, limits)?;
        check_images(records, &request.parts().images)?;
        match map.get("output") {
            None => Ok(request),
            Some(v) if v == "image" => request.generate_image(),
            _ => Err(Fault::invalid("output", "image")),
        }
    }
}

impl Usage {
    fn value(self) -> Value {
        let mut value = json!({
            "cache_write": self.cache_write,
            "cached": self.cached,
            "input": self.input,
            "output": self.output,
            "reasoning": self.reasoning,
        });
        if let Some(map) = value.as_object_mut() {
            for (name, amount) in [("write_5m", self.write_5m), ("write_1h", self.write_1h)] {
                if let Some(n) = amount {
                    map.insert(name.into(), n.into());
                }
            }
        }
        value
    }

    fn read(value: &Value) -> Result<Self, Fault> {
        let map = value
            .as_object()
            .ok_or_else(|| Fault::invalid("usage", "a usage object"))?;
        let fields = [
            "input",
            "output",
            "cached",
            "cache_write",
            "reasoning",
            "write_5m",
            "write_1h",
        ];
        if map.keys().any(|key| !fields.contains(&key.as_str())) {
            return Err(Fault::invalid("usage", "only known usage fields"));
        }
        let count = |key: &str| -> Result<Option<u64>, Fault> {
            match map.get(key) {
                Some(Value::Null) => Ok(None),
                Some(value) if value.is_u64() => Ok(value.as_u64()),
                _ => Err(Fault::invalid(
                    &format!("usage.{key}"),
                    "an unsigned integer or null",
                )),
            }
        };
        Ok(Self {
            input: count("input")?,
            output: count("output")?,
            cached: count("cached")?,
            cache_write: count("cache_write")?,
            write_5m: map
                .get("write_5m")
                .map(|_| count("write_5m"))
                .transpose()?
                .flatten(),
            write_1h: map
                .get("write_1h")
                .map(|_| count("write_1h"))
                .transpose()?
                .flatten(),
            reasoning: count("reasoning")?,
        })
    }
}

impl Answer {
    pub fn encode(&self) -> Vec<u8> {
        let mut value = json!({
            "elapsed": duration(self.elapsed),
            "fast": self.fast,
            "models": self.models,
            "text": self.text,
            "usage": self.usage.value(),
            "version": 1,
        });
        if let (Some(artifact), Value::Object(map)) = (&self.artifact, &mut value) {
            map.insert("artifact".into(), artifact.value());
        }
        encode(value)
    }

    pub fn decode(bytes: &[u8], limit: usize) -> Result<Self, Fault> {
        let fields = ["elapsed", "fast", "models", "text", "usage", "artifact"];
        let map = record(bytes, limit, "answer", &fields)?;
        let fast = match field(&map, "fast")? {
            Value::Null => None,
            Value::Bool(value) => Some(*value),
            _ => return Err(Fault::invalid("fast", "a boolean or null")),
        };
        let models = array(&map, "models")?
            .iter()
            .enumerate()
            .map(|(i, value)| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| Fault::invalid(&format!("models[{i}]"), "a string"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            artifact: map
                .get("artifact")
                .map(|v| super::Artifact::read(v, limit))
                .transpose()?,
            text: string(&map, "text")?,
            models,
            usage: Usage::read(field(&map, "usage")?)?,
            fast,
            elapsed: read_duration(&map, "elapsed")?,
        })
    }
}

impl FailureKind {
    fn read(value: &Value) -> Result<Self, Fault> {
        match value.as_str() {
            Some("Missing") => Ok(Self::Missing),
            Some("Auth") => Ok(Self::Auth),
            Some("Limited") => Ok(Self::Limited),
            Some("Safety") => Ok(Self::Safety),
            Some("Unsupported") => Ok(Self::Unsupported),
            Some("Timeout") => Ok(Self::Timeout),
            Some("Cancelled") => Ok(Self::Cancelled),
            Some("Interrupted") => Ok(Self::Interrupted),
            Some("Closed") => Ok(Self::Closed),
            Some("Protocol") => Ok(Self::Protocol),
            Some("Refused") => Ok(Self::Refused),
            Some("Image") => Ok(Self::Image),
            _ => Err(Fault::invalid("kind", "a known failure kind")),
        }
    }
}

impl Spent {
    fn read(value: &Value) -> Result<Self, Fault> {
        match value.as_str() {
            Some("No") => Ok(Self::No),
            Some("Yes") => Ok(Self::Yes),
            Some("Unknown") => Ok(Self::Unknown),
            _ => Err(Fault::invalid("spent", "No, Yes or Unknown")),
        }
    }
}

impl Failure {
    pub fn encode(&self) -> Vec<u8> {
        encode(json!({
            "kind": format!("{:?}", self.kind),
            "next": self.next,
            "place": self.place,
            "reason": self.reason,
            "spent": format!("{:?}", self.spent),
            "usage": self.usage.map(Usage::value),
            "version": 1,
        }))
    }

    pub fn decode(bytes: &[u8], limit: usize) -> Result<Self, Fault> {
        let fields = ["kind", "next", "place", "reason", "spent", "usage"];
        let map = record(bytes, limit, "failure", &fields)?;
        let usage = match field(&map, "usage")? {
            Value::Null => None,
            value => Some(Usage::read(value)?),
        };
        Ok(Self {
            kind: FailureKind::read(field(&map, "kind")?)?,
            place: nonblank(&map, "place")?,
            reason: nonblank(&map, "reason")?,
            next: nonblank(&map, "next")?,
            spent: Spent::read(field(&map, "spent")?)?,
            usage,
        })
    }
}
