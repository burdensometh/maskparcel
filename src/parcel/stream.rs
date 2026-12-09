use crate::bits::{
    cap,
    preamble,
    write_frame,
    ArchiveVersion,
    Code,
    Fault,
    Frame,
    FrameKind,
    Limits,
    Result,
    PREAMBLE_SIZE,
};
use std::io::Write;

pub struct FrameSink<W> {
    output: Option<W>,
    offset: u64,
    sequence: u32,
    limits: Limits,
    sealed: bool,
}

impl<W: Write> FrameSink<W> {
    pub fn start(mut output: W, limits: Limits) -> Result<Self> {
        if PREAMBLE_SIZE > limits.archive_bytes {
            return Err(Fault::new(Code::Limit, 0, "archive limit is smaller than the preamble"));
        }
        output.write_all(&preamble(ArchiveVersion::V1)).map_err(|error| Fault::io(0, error))?;
        Ok(Self {
            output: Some(output),
            offset: PREAMBLE_SIZE,
            sequence: 0,
            limits,
            sealed: false,
        })
    }

    /// Continue a frame stream after an already written prefix. The prefix
    /// must end on a frame boundary, so the caller supplies its byte offset
    /// and the sequence number of its last frame. The preamble is not
    /// written again and a catalog frame can no longer be emitted.
    pub fn resume(
        output: W,
        offset: u64,
        sequence: u32,
        limits: Limits
    ) -> Result<Self> {
        if offset < PREAMBLE_SIZE {
            return Err(Fault::new(Code::Layout, offset, "resume offset precedes the preamble"));
        }
        if sequence == 0 {
            return Err(Fault::new(Code::Layout, offset, "resume sequence must be positive"));
        }
        cap(sequence as usize, limits.frame_count, offset, "frame count")?;
        if offset > limits.archive_bytes {
            return Err(Fault::new(Code::Limit, offset, "archive bytes exceed limit"));
        }
        Ok(Self {
            output: Some(output),
            offset,
            sequence,
            limits,
            sealed: false,
        })
    }

    pub fn extent(&self) -> u64 {
        self.offset
    }

    fn writer(&mut self) -> Result<&mut W> {
        match self.output.as_mut() {
            Some(output) => Ok(output),
            None => Err(Fault::new(Code::Layout, self.offset, "frame sink was already finished")),
        }
    }

    pub fn append(&mut self, kind: FrameKind, bytes: &[u8]) -> Result<Frame> {
        if self.sealed || (self.sequence == 0) != (kind == FrameKind::Catalog) {
            return Err(Fault::new(Code::Layout, self.offset, "invalid frame order"));
        }
        let next = self.sequence
            .checked_add(1)
            .ok_or_else(|| Fault::new(Code::Limit, self.offset, "frame sequence overflow"))?;
        cap(next as usize, self.limits.frame_count, self.offset, "frame count")?;
        let limits = self.limits.clone();
        let offset = self.offset;
        let frame = write_frame(self.writer()?, offset, kind, next, bytes, &limits)?;
        self.sealed = kind == FrameKind::Directory;
        self.sequence = frame.sequence;
        self.offset = frame.next();
        Ok(frame)
    }

    pub fn finish(mut self) -> Result<W> {
        if !self.sealed {
            return Err(Fault::new(Code::Index, self.offset, "archive has not been sealed"));
        }
        let offset = self.offset;
        let output = self.output
            .take()
            .ok_or_else(|| Fault::new(Code::Layout, offset, "frame sink was already finished"))?;
        let mut output = output;
        output.flush().map_err(|error| Fault::io(offset, error))?;
        Ok(output)
    }
}
