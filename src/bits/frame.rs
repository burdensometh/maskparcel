use super::{cap, checksum, Checksum, Code, Fault, Limits, Reader, Result, Writer};
use std::io::{Read, Seek, SeekFrom, Write};

const MAGIC: &[u8; 8] = b"MPARCEL1";
const TAG: &[u8; 4] = b"MPSF";
pub const PREAMBLE_SIZE: u64 = 12;
pub const FRAME_HEADER: u64 = 24;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArchiveVersion {
    V1,
}

pub fn preamble(version: ArchiveVersion) -> Vec<u8> {
    let mut out = Writer::new();
    out.append(MAGIC);
    match version {
        ArchiveVersion::V1 => out.u16(1),
    }
    out.u16(0);
    out.into_vec()
}

pub fn read_start<R: Read + Seek>(input: &mut R, limits: &Limits) -> Result<u64> {
    let length = input
        .seek(SeekFrom::End(0))
        .map_err(|error| Fault::io(0, error))?;
    if length > limits.archive_bytes {
        return Err(Fault::new(Code::Limit, 0, "archive bytes exceed limit"));
    }
    let mut bytes = [0; PREAMBLE_SIZE as usize];
    read_span(input, 0, &mut bytes)?;
    let mut start = Reader::new(&bytes, 0);
    if &start.fixed::<8>()? != MAGIC {
        return Err(Fault::new(Code::Signature, 0, "unrecognized archive magic"));
    }
    if start.u16()? != 1 {
        return Err(Fault::new(Code::Version, 8, "unsupported archive version"));
    }
    start.zeroes(2)?;
    Ok(length)
}

pub fn read_span<R: Read + Seek>(input: &mut R, position: u64, output: &mut [u8]) -> Result<()> {
    input
        .seek(SeekFrom::Start(position))
        .map_err(|error| Fault::io(position, error))?;
    let mut consumed = 0;
    while consumed < output.len() {
        match input.read(&mut output[consumed..]) {
            Ok(0) => {
                return Err(Fault::new(
                    Code::Truncated,
                    position + (consumed as u64),
                    "unexpected end of archive",
                ));
            }
            Ok(count) => {
                consumed += count;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                return Err(Fault::io(position + (consumed as u64), error));
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum FrameKind {
    Catalog = 1,
    Baseline = 2,
    Batch = 3,
    Directory = 4,
    ChainedBaseline = 5,
}

impl FrameKind {
    fn from_byte(byte: u8, offset: u64) -> Result<Self> {
        match byte {
            1 => Ok(Self::Catalog),
            2 => Ok(Self::Baseline),
            3 => Ok(Self::Batch),
            4 => Ok(Self::Directory),
            5 => Ok(Self::ChainedBaseline),
            _ => Err(Fault::new(Code::Header, offset, "unknown frame type")),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Frame {
    pub offset: u64,
    pub kind: FrameKind,
    pub sequence: u32,
    pub bytes: usize,
    pub digest: u32,
}

impl Frame {
    pub fn body(self) -> u64 {
        self.offset + FRAME_HEADER
    }

    pub fn next(self) -> u64 {
        self.body() + (self.bytes as u64)
    }

    pub fn range(self, relative: usize, length: usize) -> Result<u64> {
        if relative > self.bytes || length > self.bytes - relative {
            return Err(Fault::new(
                Code::Bounds,
                self.body(),
                "requested span crosses frame body",
            ));
        }
        Ok(self.body() + (relative as u64))
    }

    pub fn read<R: Read + Seek>(
        self,
        input: &mut R,
        relative: usize,
        target: &mut [u8],
    ) -> Result<()> {
        read_span(input, self.range(relative, target.len())?, target)
    }

    pub fn read_verified<R: Read + Seek>(self, input: &mut R) -> Result<Vec<u8>> {
        let mut data = vec![0; self.bytes];
        self.read(input, 0, &mut data)?;
        self.compare_digest(checksum(&data))?;
        Ok(data)
    }

    pub fn verify<R: Read + Seek>(self, input: &mut R) -> Result<()> {
        let mut buffer = [0; 16 * 1024];
        let mut digest = Checksum::default();
        let mut completed = 0;
        while completed < self.bytes {
            let count = buffer.len().min(self.bytes - completed);
            let segment = &mut buffer[..count];
            self.read(input, completed, segment)?;
            digest.update(segment);
            completed += count;
        }
        self.compare_digest(digest.finish())
    }

    fn compare_digest(self, observed: u32) -> Result<()> {
        if self.digest != observed {
            return Err(Fault::new(
                Code::Checksum,
                self.body(),
                "frame body checksum mismatch",
            ));
        }
        Ok(())
    }
}

pub struct FrameIter {
    position: u64,
    end: u64,
    previous: u32,
    frame_count: usize,
}

impl FrameIter {
    pub fn new(end: u64) -> Self {
        Self {
            position: PREAMBLE_SIZE,
            end,
            previous: 0,
            frame_count: 0,
        }
    }

    pub fn next<R: Read + Seek>(
        &mut self,
        input: &mut R,
        limits: &Limits,
    ) -> Result<Option<Frame>> {
        if self.position == self.end {
            return Ok(None);
        }
        cap(
            self.frame_count + 1,
            limits.frame_count,
            self.position,
            "frame count",
        )?;
        let frame = read_header(input, self.position, self.end, limits)?;
        if Some(frame.sequence) != self.previous.checked_add(1) {
            return Err(Fault::new(
                Code::Header,
                frame.offset + 12,
                "frame sequence must begin at one and advance by one",
            ));
        }
        self.frame_count += 1;
        self.previous = frame.sequence;
        self.position = frame.next();
        Ok(Some(frame))
    }
}

fn read_header<R: Read + Seek>(
    input: &mut R,
    offset: u64,
    end: u64,
    limits: &Limits,
) -> Result<Frame> {
    let mut fixed = [0; FRAME_HEADER as usize];
    read_span(input, offset, &mut fixed)?;
    let mut reader = Reader::new(&fixed, offset);
    if &reader.fixed::<4>()? != TAG {
        return Err(Fault::new(
            Code::Signature,
            offset,
            "frame signature mismatch",
        ));
    }
    let kind_tag = reader.u8()?;
    reader.zeroes(3)?;
    let bytes = reader.u32()? as usize;
    let sequence = reader.u32()?;
    let digest = reader.u32()?;
    if reader.u32()? != checksum(&fixed[..20]) {
        return Err(Fault::new(
            Code::Checksum,
            offset,
            "frame header checksum mismatch",
        ));
    }
    let kind = FrameKind::from_byte(kind_tag, offset + 4)?;
    cap(bytes, limits.frame_bytes, offset + 8, "frame bytes")?;
    let frame = Frame {
        offset,
        kind,
        sequence,
        bytes,
        digest,
    };
    if frame.next() > end {
        return Err(Fault::new(
            Code::Truncated,
            end,
            "frame extends past end of archive",
        ));
    }
    Ok(frame)
}

pub fn write_frame<W: Write>(
    output: &mut W,
    offset: u64,
    kind: FrameKind,
    seq: u32,
    body: &[u8],
    limits: &Limits,
) -> Result<Frame> {
    cap(body.len(), limits.frame_bytes, offset, "frame bytes")?;
    let length = super::u32_of(body.len(), offset, "frame length")?;
    let digest = checksum(body);
    let frame = Frame {
        offset,
        kind,
        sequence: seq,
        bytes: body.len(),
        digest,
    };
    if frame.next() > limits.archive_bytes {
        return Err(Fault::new(
            Code::Limit,
            offset,
            "archive bytes exceed limit",
        ));
    }
    let mut header = Writer::new();
    header.append(TAG);
    header.u8(kind as u8);
    header.append(&[0; 3]);
    header.u32(length);
    header.u32(seq);
    header.u32(digest);
    header.u32(checksum(header.as_slice()));
    output
        .write_all(header.as_slice())
        .map_err(|error| Fault::io(offset, error))?;
    output
        .write_all(body)
        .map_err(|error| Fault::io(frame.body(), error))?;
    Ok(frame)
}
