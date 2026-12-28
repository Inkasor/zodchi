use crate::{Fault, Format, Image};
use serde_json::{json, Value};

#[derive(Clone, PartialEq, Eq)]
pub struct Artifact(Box<Data>);

#[derive(Clone, PartialEq, Eq)]
enum Data {
    File(String),
    Inline(Image),
    Gif(Vec<u8>),
}

impl std::fmt::Debug for Artifact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Artifact(redacted)")
    }
}

fn invalid() -> Fault {
    Fault::invalid("artifact", "a file identifier or supported inline image")
}

impl Artifact {
    pub fn reference(id: &str) -> Result<Self, Fault> {
        if id.is_empty()
            || id.len() > 256
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(invalid());
        }
        Ok(Self(Box::new(Data::File(id.into()))))
    }

    /// Check container boundaries and signature without decoding pixels.
    pub fn inline(bytes: Vec<u8>, limit: usize) -> Result<Self, Fault> {
        if bytes.starts_with(b"GIF89a") || bytes.starts_with(b"GIF87a") {
            if bytes.len() > limit
                || bytes.len() < 29
                || bytes.last() != Some(&0x3b)
                || bytes.get(6..8) == Some(&[0, 0])
                || bytes.get(8..10) == Some(&[0, 0])
            {
                return Err(invalid());
            }
            return Ok(Self(Box::new(Data::Gif(bytes))));
        }
        let image = Image::new(bytes.into(), limit)?;
        let b = image.bytes();
        let valid = match image.format() {
            Format::Png => {
                b.len() > 45
                    && b.get(8..16) == Some(b"\0\0\0\rIHDR")
                    && b.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
            }
            Format::Jpeg => b.len() > 16 && b.ends_with(b"\xff\xd9"),
            Format::Webp => {
                b.len() > 20
                    && b.get(4..8)
                        == Some(
                            u32::try_from(b.len().saturating_sub(8))
                                .map_err(|_| invalid())?
                                .to_le_bytes()
                                .as_slice(),
                        )
                    && matches!(b.get(12..16), Some(b"VP8 " | b"VP8L" | b"VP8X"))
            }
        };
        if !valid {
            return Err(invalid());
        }
        Ok(Self(Box::new(Data::Inline(image))))
    }

    pub fn file_id(&self) -> Option<&str> {
        match self.0.as_ref() {
            Data::File(id) => Some(id),
            _ => None,
        }
    }
    pub fn gif(&self) -> Option<&[u8]> {
        if let Data::Gif(bytes) = self.0.as_ref() {
            Some(bytes)
        } else {
            None
        }
    }
    pub fn image(&self) -> Option<&Image> {
        match self.0.as_ref() {
            Data::Inline(image) => Some(image),
            _ => None,
        }
    }

    pub(super) fn value(&self) -> Value {
        match self.0.as_ref() {
            Data::File(id) => json!({"fileId":id}),
            Data::Gif(bytes) => json!({"hex":zodchi_json::hex(bytes)}),
            Data::Inline(image) => json!({"hex":zodchi_json::hex(image.bytes())}),
        }
    }
    pub(super) fn read(v: &Value, limit: usize) -> Result<Self, Fault> {
        if v.as_object().is_none_or(|m| m.len() != 1) {
            return Err(invalid());
        }
        if let Some(id) = v["fileId"].as_str() {
            return Self::reference(id);
        }
        let hex = v["hex"].as_str().ok_or_else(invalid)?;
        if !hex.len().is_multiple_of(2) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        let bytes = hex
            .as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                u8::from_str_radix(std::str::from_utf8(pair).map_err(|_| invalid())?, 16)
                    .map_err(|_| invalid())
            })
            .collect::<Result<Vec<_>, _>>()?;
        Self::inline(bytes, limit)
    }
}
