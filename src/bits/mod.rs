mod cursor;
mod frame;
mod integrity;

pub use cursor::{BitReader, BitWriter, Reader, Writer};
pub use frame::{
    preamble, read_span, read_start, write_frame, ArchiveVersion, Frame, FrameIter, FrameKind,
    FRAME_HEADER, PREAMBLE_SIZE,
};
pub use integrity::{checksum, Checksum};

use std::error::Error;
use std::fmt;
use std::io;

pub type Result<T> = std::result::Result<T, Fault>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Code {
    Io,
    Input,
    Signature,
    Version,
    Truncated,
    Header,
    Checksum,
    Bounds,
    Canonical,
    Layout,
    Limit,
    Duplicate,
    Reference,
    Index,
}

impl Code {
    pub fn token(self) -> &'static str {
        match self {
            Self::Io => "io",
            Self::Input => "input",
            Self::Signature => "signature",
            Self::Version => "version",
            Self::Truncated => "truncated",
            Self::Header => "header",
            Self::Checksum => "checksum",
            Self::Bounds => "bounds",
            Self::Canonical => "canonical",
            Self::Layout => "layout",
            Self::Limit => "limit",
            Self::Duplicate => "duplicate",
            Self::Reference => "reference",
            Self::Index => "index",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fault {
    pub code: Code,
    pub offset: u64,
    pub detail: String,
}

impl Fault {
    pub fn new(code: Code, offset: u64, detail: impl Into<String>) -> Self {
        Self {
            code,
            offset,
            detail: detail.into(),
        }
    }

    pub fn io(offset: u64, error: io::Error) -> Self {
        Self::new(
            if error.kind() == io::ErrorKind::UnexpectedEof {
                Code::Truncated
            } else {
                Code::Io
            },
            offset,
            error.to_string(),
        )
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at byte {}: {}",
            self.code.token(),
            self.offset,
            self.detail
        )
    }
}

impl Error for Fault {}

#[derive(Clone, Debug)]
pub struct Limits {
    pub archive_bytes: u64,
    pub frame_bytes: usize,
    pub frame_count: usize,
    pub sensors: usize,
    pub groups: usize,
    pub cells: usize,
    pub ticks: usize,
    pub baselines: usize,
    pub batches: usize,
    pub directory_entries: usize,
    pub rows: usize,
    pub work_cells: u64,
    pub lineage_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            archive_bytes: 512 * 1024 * 1024,
            frame_bytes: 8 * 1024 * 1024,
            frame_count: 32_768,
            sensors: 2_048,
            groups: 512,
            cells: 262_144,
            ticks: 65_536,
            baselines: 8_192,
            batches: 24_576,
            directory_entries: 131_072,
            rows: 1_000_000,
            work_cells: 64 * 1024 * 1024,
            lineage_depth: 64,
        }
    }
}

pub fn cap(count: usize, maximum: usize, offset: u64, name: &str) -> Result<()> {
    if count > maximum {
        return Err(Fault::new(
            Code::Limit,
            offset,
            format!("{name}: {count} exceeds {maximum}"),
        ));
    }
    Ok(())
}

pub fn u32_of(count: usize, offset: u64, name: &str) -> Result<u32> {
    u32::try_from(count).map_err(|_| Fault::new(Code::Limit, offset, format!("{name} exceeds u32")))
}

pub fn u16_of(count: usize, offset: u64, name: &str) -> Result<u16> {
    u16::try_from(count).map_err(|_| Fault::new(Code::Limit, offset, format!("{name} exceeds u16")))
}
