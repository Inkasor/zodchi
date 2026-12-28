mod artifact;
pub use artifact::Artifact;
mod record;
mod schema;

pub use schema::Schema;
use std::sync::{atomic::AtomicBool, Arc};
use std::time::Duration;

#[derive(Clone, Copy)]
pub struct Limits {
    pub text: usize,
    pub images: usize,
    pub image_bytes: usize,
    pub timeout: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Invalid,
    Limit,
    Syntax,
    Version,
    Image,
    Schema,
    Mismatch,
    Conversation,
}

#[derive(Debug)]
pub struct Fault {
    pub kind: Kind,
    pub place: String,
    pub reason: String,
    pub next: String,
}

impl Fault {
    fn new(kind: Kind, place: &str, reason: &str, next: &str) -> Self {
        Self {
            kind,
            place: place.into(),
            reason: reason.into(),
            next: next.into(),
        }
    }

    fn invalid(place: &str, expected: &str) -> Self {
        Self::new(
            Kind::Invalid,
            place,
            &format!("Expected {expected}"),
            "Correct the field and its type",
        )
    }

    fn limit(place: &str) -> Self {
        Self::new(
            Kind::Limit,
            place,
            "The allowed limit was exceeded",
            "Reduce the size, count or duration",
        )
    }

    fn syntax(place: &str) -> Self {
        Self::new(
            Kind::Syntax,
            place,
            "Expected one valid JSON value without duplicate keys",
            "Correct the JSON syntax and remove duplicate keys",
        )
    }
}

fn strict(text: &str, limit: usize, place: &str) -> Result<serde_json::Value, Fault> {
    zodchi_json::any(text, limit).map_err(|_| Fault::syntax(place))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Png,
    Jpeg,
    Webp,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    format: Format,
    bytes: Arc<[u8]>,
}

impl Image {
    pub fn new(bytes: Arc<[u8]>, limit: usize) -> Result<Self, Fault> {
        if bytes.len() > limit {
            return Err(Fault::limit("image"));
        }
        let format = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Format::Png
        } else if bytes.starts_with(b"\xff\xd8\xff") {
            Format::Jpeg
        } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
            Format::Webp
        } else {
            return Err(Fault::new(
                Kind::Image,
                "image",
                "Expected a PNG, JPEG or WebP signature",
                "Supply an image with a supported signature",
            ));
        };
        Ok(Self { format, bytes })
    }

    pub fn format(&self) -> Format {
        self.format
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Clone)]
pub struct Parts {
    pub provider: String,
    pub model: String,
    pub effort: Option<String>,
    pub fast: bool,
    pub web: bool,
    pub instructions: String,
    pub constant: String,
    pub varying: String,
    pub schema: Option<Schema>,
    pub images: Vec<Image>,
    pub timeout: Duration,
}

pub struct Request {
    pub window: usize,
    parts: Parts,
    generation: bool,
    image_limit: usize,
}

impl Request {
    pub fn new(parts: Parts, limits: Limits) -> Result<Self, Fault> {
        if parts.provider.len() > 32 || !zodchi_json::slug(&parts.provider) {
            return Err(Fault::invalid(
                "provider",
                "1 to 32 lowercase ASCII letters, digits or hyphens",
            ));
        }
        if !(1..=128).contains(&parts.model.len())
            || !parts.model.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(Fault::invalid("model", "1 to 128 visible ASCII bytes"));
        }
        if let Some(effort) = &parts.effort {
            if !(1..=32).contains(&effort.len()) || !effort.bytes().all(|b| b.is_ascii_lowercase())
            {
                return Err(Fault::invalid("effort", "1 to 32 lowercase ASCII letters"));
            }
        }
        if parts.constant.is_empty() && parts.varying.is_empty() {
            return Err(Fault::invalid("prompt", "a nonempty combined prompt"));
        }
        let size = parts
            .instructions
            .len()
            .checked_add(parts.constant.len())
            .and_then(|n| n.checked_add(parts.varying.len()));
        if size.is_none_or(|n| n > limits.text) {
            return Err(Fault::limit("text"));
        }
        if parts.images.len() > limits.images {
            return Err(Fault::limit("images"));
        }
        for (i, image) in parts.images.iter().enumerate() {
            if image.bytes().len() > limits.image_bytes {
                return Err(Fault::limit(&format!("images[{i}]")));
            }
        }
        if parts.timeout > limits.timeout {
            return Err(Fault::limit("timeout"));
        }
        Ok(Self {
            generation: false,
            image_limit: limits.image_bytes,
            window: window(&parts.provider, &parts.model),
            parts,
        })
    }

    /// Mark a single-turn request for a compatible image transport. File
    /// identifiers are opaque, never downloaded. Inline images must fit both
    /// transport and record limits (hex storage needs two bytes per byte).
    pub fn generate_image(mut self) -> Result<Self, Fault> {
        if self.parts.provider != "codex" || self.parts.web || self.parts.schema.is_some() {
            return Err(Fault::invalid(
                "generation",
                "Codex without web or output schema",
            ));
        }
        self.generation = true;
        Ok(self)
    }

    pub fn generates_image(&self) -> bool {
        self.generation
    }
    pub fn image_limit(&self) -> usize {
        self.image_limit
    }

    pub fn parts(&self) -> &Parts {
        &self.parts
    }

    pub fn prompt(&self) -> String {
        let mut prompt = self.parts.constant.clone();
        prompt.push_str(&self.parts.varying);
        prompt
    }

    pub fn continues(&self, first: &Request) -> Result<(), Fault> {
        if self.generation || first.generation {
            return Err(Fault::invalid("generation", "a separate conversation"));
        }
        let a = self.parts();
        let b = first.parts();
        if !a.constant.is_empty() {
            return Err(Fault::new(
                Kind::Conversation,
                "constant",
                "The constant prompt belongs only to the first turn",
                "Clear the constant prompt",
            ));
        }
        for (place, same) in [
            ("provider", a.provider == b.provider),
            ("model", a.model == b.model),
            ("effort", a.effort == b.effort),
            ("fast", a.fast == b.fast),
            ("web", a.web == b.web),
            ("instructions", a.instructions == b.instructions),
            ("schema", a.schema == b.schema),
            ("images", a.images == b.images),
            ("timeout", a.timeout == b.timeout),
        ] {
            if !same {
                return Err(Fault::new(
                    Kind::Conversation,
                    place,
                    "The field differs from the first turn",
                    "Restore the first turn's setting or start a new conversation",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cached: Option<u64>,
    pub cache_write: Option<u64>,
    /// Subsets of cache_write, never extra input. Missing TTL is not zero.
    pub write_5m: Option<u64>,
    pub write_1h: Option<u64>,
    pub reasoning: Option<u64>,
}

impl std::ops::Add for Usage {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        fn sum(a: Option<u64>, b: Option<u64>) -> Option<u64> {
            a?.checked_add(b?)
        }

        Self {
            input: sum(self.input, rhs.input),
            output: sum(self.output, rhs.output),
            cached: sum(self.cached, rhs.cached),
            cache_write: sum(self.cache_write, rhs.cache_write),
            write_5m: sum(self.write_5m, rhs.write_5m),
            write_1h: sum(self.write_1h, rhs.write_1h),
            reasoning: sum(self.reasoning, rhs.reasoning),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub artifact: Option<Artifact>,
    pub text: String,
    pub models: Vec<String>,
    pub usage: Usage,
    pub fast: Option<bool>,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Missing,
    Auth,
    Limited,
    Safety,
    Unsupported,
    Timeout,
    Cancelled,
    Interrupted,
    Closed,
    Protocol,
    Refused,
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spent {
    No,
    Yes,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailureKind,
    pub place: String,
    pub reason: String,
    pub next: String,
    pub spent: Spent,
    pub usage: Option<Usage>,
}

impl Failure {
    pub fn may_repeat(&self) -> bool {
        self.spent == Spent::No
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Sent,
    Accepted,
    Alive,
    Piece(usize),
}

/// One client owns one conversation and checks each continuation against its first turn.
pub trait Client {
    fn window(&self, provider: &str, model: &str) -> usize {
        window(provider, model)
    }
    fn occupied(&self) -> usize {
        0
    }

    /// Observe cancellation and report sending, acceptance, liveness and cumulative character counts.
    /// After Sent, spending cannot be reported as No. Failure texts must be safe to display.
    #[allow(clippy::result_large_err)]
    fn ask(
        &mut self,
        request: &Request,
        cancel: &AtomicBool,
        note: &mut dyn FnMut(Event),
    ) -> Result<Answer, Failure>;
}

pub fn window(provider: &str, model: &str) -> usize {
    match provider {
        "codex" if model.starts_with("gpt-") => 272_000,
        "claude" if model.contains("haiku") => 100_000,
        "claude"
            if model.starts_with("claude-") || matches!(model, "opus" | "sonnet" | "fable") =>
        {
            300_000
        }
        _ => 100_000,
    }
}
pub fn budget(window: usize) -> usize {
    window.saturating_sub(window.div_ceil(5))
}
impl Request {
    // Two ASCII bytes per token, one for non-ASCII, including framing and schema.
    pub fn estimate(&self) -> usize {
        let p = self.parts();
        let count = |s: &str| {
            s.len()
                .saturating_add(s.bytes().filter(|b| !b.is_ascii()).count())
                .div_ceil(2)
        };
        256usize
            .saturating_add(count(&p.instructions))
            .saturating_add(count(&p.constant))
            .saturating_add(count(&p.varying))
            .saturating_add(p.schema.as_ref().map_or(0, |s| count(s.text())))
            .saturating_add(p.images.len().saturating_mul(4096))
    }
}
impl Usage {
    pub fn context_input(self, provider: &str) -> Option<u64> {
        let input = self.input?;
        Some(if provider == "claude" {
            input
                .saturating_add(self.cached.unwrap_or_default())
                .saturating_add(self.cache_write.unwrap_or_default())
        } else {
            input
        })
    }
}
