mod build;
mod secret;

use std::time::Duration;
use zodchi_contract::{Image, Limits, Request, Schema, Usage};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Requirements,
    Profile,
    Map,
    Task,
}

#[derive(Clone, Copy)]
pub struct Budget {
    pub constant: usize,
    pub varying: usize,
    pub part: usize,
}

pub struct Call<'a> {
    pub provider: String,
    pub model: String,
    pub effort: Option<String>,
    pub fast: bool,
    pub web: bool,
    pub instructions: String,
    pub schema: Option<Schema>,
    pub images: Vec<Image>,
    pub timeout: Duration,
    pub limits: Limits,
    pub budget: Budget,
    pub input: usize,
    pub allow: &'a [Finding],
}

pub struct Piece<'a> {
    text: &'a str,
    cut: bool,
}

impl<'a> Piece<'a> {
    pub fn cut(text: &'a str) -> Self {
        Self { text, cut: true }
    }
}

impl<'a> From<&'a str> for Piece<'a> {
    fn from(text: &'a str) -> Self {
        Self { text, cut: false }
    }
}

struct Entry<'a> {
    title: &'a str,
    piece: Piece<'a>,
}

pub struct Draft<'a> {
    rules: Entry<'a>,
    fixed: [Option<Entry<'a>>; 4],
    varying: Vec<Entry<'a>>,
    duplicate: Option<Part>,
}

impl<'a> Draft<'a> {
    pub fn new(rules: &'a str) -> Self {
        Self {
            rules: Entry {
                title: "zodchi.rules.json",
                piece: rules.into(),
            },
            fixed: [None, None, None, None],
            varying: Vec::new(),
            duplicate: None,
        }
    }

    pub fn fixed(mut self, part: Part, title: &'a str, text: &'a str) -> Self {
        let [requirements, profile, map, task] = &mut self.fixed;
        let slot = match part {
            Part::Requirements => requirements,
            Part::Profile => profile,
            Part::Map => map,
            Part::Task => task,
        };
        if slot.is_some() {
            self.duplicate.get_or_insert(part);
        } else {
            *slot = Some(Entry {
                title,
                piece: text.into(),
            });
        }
        self
    }

    pub fn varying(mut self, title: &'a str, text: impl Into<Piece<'a>>) -> Self {
        self.varying.push(Entry {
            title,
            piece: text.into(),
        });
        self
    }
}

impl Draft<'_> {
    pub fn build(self, call: Call<'_>) -> Result<Built, Fault> {
        self.assemble(call, true)
    }

    pub fn build_next(self, call: Call<'_>) -> Result<Built, Fault> {
        self.assemble(call, false)
    }
}

pub struct Built {
    pub request: Request,
    pub sizes: Vec<Size>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Size {
    pub title: String,
    pub original: usize,
    pub sent: usize,
    pub framed: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Secret {
    Pem,
    OpenAi,
    Anthropic,
    GitHub,
    GitLab,
    Slack,
    Aws,
    Google,
    Telegram,
    Jwt,
    Credentials,
    Assignment,
}

pub struct Finding {
    proof: Box<secret::Proof>,
}

impl Finding {
    pub fn kind(&self) -> Secret {
        self.proof.kind
    }

    pub fn line(&self) -> usize {
        self.proof.line
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Kind {
    Duplicate(Part),
    Title,
    Input,
    Part,
    Constant,
    Varying,
    Secret(Secret),
    Contract(zodchi_contract::Kind),
}

pub struct Fault {
    pub kind: Kind,
    pub place: String,
    pub reason: String,
    pub next: String,
    pub sizes: Vec<Size>,
    pub finding: Option<Finding>,
}

impl Fault {
    fn new(kind: Kind, place: &str, reason: &str, next: &str) -> Self {
        Self {
            kind,
            place: place.into(),
            reason: reason.into(),
            next: next.into(),
            sizes: Vec::new(),
            finding: None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Cache {
    Hit(f64),
    Miss,
    Unknown,
}

pub fn cache(first: &Usage, next: &Usage, constant_bytes: usize) -> Cache {
    match (first.input, next.input, next.cached) {
        (Some(previous), Some(input), Some(read))
            if constant_bytes != 0 && previous != 0 && input != 0 && read <= input =>
        {
            if read == 0 {
                Cache::Miss
            } else {
                Cache::Hit(std::ops::Div::div(read as f64, input as f64))
            }
        }
        _ => Cache::Unknown,
    }
}

/// The first possible secret of a text, by the same rules that refuse a request.
pub fn secret(text: &str) -> Option<Secret> {
    let fault = secret::check(text, "", 0, false, &[]).err()?;
    fault.finding.map(|finding| finding.kind())
}
