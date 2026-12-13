use crate::Commit;

pub(super) const BAD: &str = "journal: corrupt";
pub(super) const IO: &str = "journal: storage error";

pub fn checksum(bytes: &[u8]) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for b in bytes {
        h = (h ^ u64::from(*b)).wrapping_mul(1099511628211);
    }
    h
}

pub(super) struct Log<'a> {
    pub(super) left: &'a [u8],
    pub(super) pos: usize,
    pub(super) prev: u64,
    pub(super) run: u64,
    pub(super) commit: Commit<'a>,
}

fn exact(rest: &mut &[u8], s: &str) -> Result<bool, String> {
    let want = s.as_bytes();
    if rest.len() < want.len() && want.starts_with(rest) {
        return Ok(false);
    }
    *rest = rest.strip_prefix(want).ok_or(BAD)?;
    Ok(true)
}

impl<'a> Log<'a> {
    fn head(&self, step: char) -> String {
        format!("Z1 {} {step} {} ", self.run, self.prev)
    }

    pub fn add(&mut self, step: char, payload: &str) -> Result<(), String> {
        let len = payload.len();
        let h = format!("{}{len}:", self.head(step));
        let body = format!("{h}{}:{payload}", checksum(h.as_bytes()));
        let sum = checksum(body.as_bytes());
        let frame = format!("{body}:{sum}:{len}\n");
        (self.commit)(self.pos, frame.as_bytes()).map_err(|_| IO.to_owned())?;
        self.pos += frame.len();
        self.prev = sum;
        Ok(())
    }

    pub fn pop(&mut self, step: char) -> Result<Option<&'a str>, String> {
        let mut rest = self.left;
        let head = self.head(step);
        if !exact(&mut rest, &head)? || rest.is_empty() {
            return Ok(None);
        }
        let n = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let digits = rest.get(..n).ok_or(BAD)?;
        let digits = std::str::from_utf8(digits).map_err(|_| BAD.to_owned())?;
        let len: usize = digits.parse().map_err(|_| BAD.to_owned())?;
        if len == 0 || digits != len.to_string() {
            return Err(BAD.to_owned());
        }
        let h = format!("{head}{len}:");
        if !exact(&mut rest, &format!("{len}:{}:", checksum(h.as_bytes())))? {
            return Ok(None);
        }
        let Some((data, mut rest)) = rest.split_at_checked(len) else {
            return Ok(None);
        };
        let payload = std::str::from_utf8(data).map_err(|_| BAD.to_owned())?;
        let end = self.left.len() - rest.len();
        let sum = checksum(self.left.get(..end).ok_or(BAD)?);
        if !exact(&mut rest, &format!(":{sum}:{len}\n"))? {
            return Ok(None);
        }
        let end = self.left.len() - rest.len();
        self.prev = sum;
        self.pos += end;
        self.left = rest;
        Ok(Some(payload))
    }
}
