use base64::{engine::general_purpose::STANDARD, write::EncoderWriter};
use std::io::{self, Write};
use zodchi_contract::{FailureKind as K, Format, Request};

struct Line {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for Line {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Line {
    fn image(&mut self, format: Format, bytes: &[u8]) -> io::Result<()> {
        let media = match format {
            Format::Png => "image/png",
            Format::Jpeg => "image/jpeg",
            Format::Webp => "image/webp",
        };
        self.write_all(br#",{"type":"image","source":{"type":"base64","media_type":"#)?;
        serde_json::to_writer(&mut *self, media)?;
        self.write_all(br#","data":""#)?;
        {
            let mut encoder = EncoderWriter::new(&mut *self, &STANDARD);
            encoder.write_all(bytes)?;
            encoder.finish()?;
        }
        self.write_all(br#""}}"#)
    }

    fn build(&mut self, request: &Request, first: bool) -> io::Result<()> {
        let p = request.parts();
        self.write_all(
            br#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"#,
        )?;
        let instructions = first && !p.instructions.is_empty();
        let prefix = if instructions {
            p.instructions.len().saturating_add(2)
        } else {
            0
        };
        // Reject oversized raw text before constructing the joined prompt.
        let raw = prefix
            .saturating_add(p.constant.len())
            .saturating_add(p.varying.len());
        if raw > self.limit.saturating_sub(self.bytes.len()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let prompt = request.prompt();
        if instructions {
            let mut text = String::new();
            text.push_str(&p.instructions);
            text.push_str("\n\n");
            text.push_str(&prompt);
            serde_json::to_writer(&mut *self, &text)?;
        } else {
            serde_json::to_writer(&mut *self, &prompt)?;
        }
        self.write_all(b"}")?;
        for image in &p.images {
            self.image(image.format(), image.bytes())?;
        }
        self.write_all(b"]}}\n")
    }
}

pub(super) fn encode(request: &Request, first: bool, limit: usize) -> Result<Vec<u8>, K> {
    let mut line = Line {
        bytes: Vec::new(),
        limit,
    };
    line.build(request, first).map_err(|_| K::Unsupported)?;
    Ok(line.bytes)
}
