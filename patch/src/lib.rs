#![forbid(unsafe_code)]
#![deny(warnings)]

mod draft;
mod error;
mod patch;
mod path;
mod text;

pub use draft::{Draft, Edit, Repair};
pub use error::{Error, Kind, Result};
pub use patch::{Base, Change, Digest, Mode, Origin, Patch};
pub use path::{closed, RelPath, Scope};

pub const MAX_FILE: usize = 4 * 1024 * 1024;
