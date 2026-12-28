use crate::{secret, Budget, Built, Call, Draft, Entry, Fault, Kind, Size};
use std::borrow::Cow;
use zodchi_contract::{Parts, Request};

const FRAME: usize = 29;
const MARKER: usize = 29;

impl<'a> Draft<'a> {
    fn constant(&self, first: bool) -> impl Iterator<Item = &Entry<'a>> + Clone {
        first
            .then_some(&self.rules)
            .into_iter()
            .chain(self.fixed.iter().flatten().filter(move |_| first))
    }

    fn entries(&self, first: bool) -> impl Iterator<Item = &Entry<'a>> + Clone {
        self.constant(first).chain(&self.varying)
    }

    pub(super) fn assemble(self, call: Call<'_>, first: bool) -> Result<Built, Fault> {
        if let Some(part) = self.duplicate {
            return Err(Fault::new(
                Kind::Duplicate(part),
                "fixed",
                "A fixed part was supplied more than once.",
                "Supply each fixed part only once.",
            ));
        }

        let remaining = call.input.checked_sub(call.instructions.len());
        let fits = remaining.and_then(|left| {
            self.entries(first).try_fold(left, |space, entry| {
                space
                    .checked_sub(entry.title.len())?
                    .checked_sub(entry.piece.text.len())
            })
        });
        if fits.is_none() || call.allow.len() > call.input {
            return Err(Fault::new(
                Kind::Input,
                "input",
                "The source bytes or permission count exceed the input limit.",
                "Reduce the source text or the permission list.",
            ));
        }

        if self
            .entries(first)
            .any(|entry| entry.title.is_empty() || entry.title.contains(['\r', '\n']))
        {
            return Err(Fault::new(
                Kind::Title,
                "title",
                "A title is empty or contains a line break.",
                "Use a nonempty single-line title.",
            ));
        }

        for (position, entry) in self.entries(first).enumerate() {
            secret::check(entry.title, "title", position, true, call.allow)?;
        }
        for (position, entry) in self.entries(first).enumerate() {
            secret::check(entry.piece.text, entry.title, position, false, call.allow)?;
        }
        secret::check(
            &call.instructions,
            "instructions",
            usize::MAX,
            false,
            call.allow,
        )?;

        let output = self.frame(first, call.budget).map_err(|mut fault| {
            fault.sizes = self
                .entries(first)
                .map(|entry| entry.size(entry.piece.text.len()))
                .collect();
            fault
        })?;

        let parts = Parts {
            provider: call.provider,
            model: call.model,
            effort: call.effort,
            fast: call.fast,
            web: call.web,
            instructions: call.instructions,
            constant: output.constant,
            varying: output.varying,
            schema: call.schema,
            images: call.images,
            timeout: call.timeout,
        };
        let request = Request::new(parts, call.limits).map_err(|fault| Fault {
            kind: Kind::Contract(fault.kind),
            place: fault.place,
            reason: fault.reason,
            next: fault.next,
            sizes: Vec::new(),
            finding: None,
        })?;
        Ok(Built {
            request,
            sizes: output.sizes,
        })
    }

    fn frame(&self, first: bool, budget: Budget) -> Result<Output, Fault> {
        if let Some(entry) = self
            .entries(first)
            .find(|entry| !entry.piece.cut && entry.piece.text.len() > budget.part)
        {
            return Err(Fault::new(
                Kind::Part,
                entry.title,
                "An uncuttable body exceeds the part limit.",
                "Reduce the body before building the request.",
            ));
        }

        self.constant(first)
            .try_fold(budget.constant, |left, entry| entry.reserve(left))
            .ok_or_else(|| {
                Fault::new(
                    Kind::Constant,
                    "constant",
                    "The constant frames exceed the constant limit.",
                    "Reduce the fixed source material.",
                )
            })?;

        // Later mandatory bodies must not compete with earlier optional bytes.
        let mut remaining = self
            .varying
            .iter()
            .try_fold(budget.varying, |left, entry| entry.reserve(left))
            .ok_or_else(varying_fault)?;

        let mut output = Output::default();
        for entry in self.constant(first) {
            output
                .sizes
                .push(entry.append(&mut output.constant, entry.piece.text));
        }
        for entry in &self.varying {
            let body = if entry.piece.cut {
                let body = shorten(entry.piece.text, remaining.min(budget.part))
                    .ok_or_else(varying_fault)?;
                remaining = remaining.saturating_sub(body.len());
                body
            } else {
                Cow::Borrowed(entry.piece.text)
            };
            output.sizes.push(entry.append(&mut output.varying, &body));
        }
        Ok(output)
    }
}

#[derive(Default)]
struct Output {
    constant: String,
    varying: String,
    sizes: Vec<Size>,
}

impl Entry<'_> {
    fn reserve(&self, left: usize) -> Option<usize> {
        let space = left.checked_sub(FRAME)?.checked_sub(self.title.len())?;
        if self.piece.cut {
            Some(space)
        } else {
            space.checked_sub(self.piece.text.len())
        }
    }

    fn size(&self, sent: usize) -> Size {
        Size {
            title: self.title.into(),
            original: self.piece.text.len(),
            sent,
            framed: FRAME.saturating_add(self.title.len()).saturating_add(sent),
        }
    }

    fn append(&self, target: &mut String, body: &str) -> Size {
        target.push_str(&format!("@{:020} ", body.len()));
        target.push_str(self.title);
        target.push('\n');
        target.push_str(body);
        target.push_str("\n@end\n");
        self.size(body.len())
    }
}

fn varying_fault() -> Fault {
    Fault::new(
        Kind::Varying,
        "varying",
        "The varying frames or required cut edges do not fit.",
        "Reduce the varying material or remove unnecessary pieces.",
    )
}

fn shorten(text: &str, limit: usize) -> Option<Cow<'_, str>> {
    if text.len() <= limit {
        return Some(Cow::Borrowed(text));
    }
    let available = limit.checked_sub(MARKER)?;
    let left = available.checked_div(2)?;
    let right = available.checked_sub(left)?;
    let start = text.floor_char_boundary(left);
    let end = text.ceil_char_boundary(text.len().checked_sub(right)?);
    let head = text.get(..start)?;
    let tail = text.get(end..)?;
    if head.is_empty() || tail.is_empty() {
        return None;
    }
    let skipped = end.checked_sub(start)?;
    Some(Cow::Owned(format!("{head}\n[skip {skipped:020}]\n{tail}")))
}
