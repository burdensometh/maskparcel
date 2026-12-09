use super::{ BaselineBook, Geometry, Reference };
use crate::bits::{ Code, Fault, Limits, Result };
use std::collections::BTreeMap;
use std::io::{ Read, Seek };

/// Archive-local store of baselines that have already been fully verified.
///
/// Only successful verifications are cached: a read that fails for any reason
/// leaves no entry, so a damaged baseline is re-read on every later attempt and
/// can never be hidden behind a previously healthy result. The cache is owned by
/// a single opened [`Archive`](crate::index::Archive); opening the same archive
/// again builds a fresh cache and re-verifies every baseline from disk.
#[derive(Default)]
pub struct BaselineCache {
    verified: BTreeMap<u32, Reference>,
    loads: usize,
}

impl BaselineCache {
    /// Returns the verified reference, reading and verifying the frame on the
    /// first use of a baseline within this archive and reusing the stored mask
    /// afterwards. Geometry is checked against every consumer, including ones
    /// served from the cache.
    pub fn reference<R: Read + Seek>(
        &mut self,
        input: &mut R,
        book: &BaselineBook,
        id: u32,
        expected: Geometry,
        consumer: crate::bits::Frame,
        limits: &Limits
    ) -> Result<Reference> {
        if let Some(reference) = self.verified.get(&id) {
            if reference.identity.geometry != expected {
                let item = book.locate(id, consumer)?;
                return Err(
                    Fault::new(
                        Code::Reference,
                        item.frame.body() + 4,
                        format!(
                            "baseline {id} has group {}, width {}, ticks {}; expected {}, {}, {}",
                            reference.identity.geometry.group,
                            reference.identity.geometry.width,
                            reference.identity.geometry.ticks,
                            expected.group,
                            expected.width,
                            expected.ticks
                        )
                    )
                );
            }
            return Ok(reference.clone());
        }
        let reference = book.read(input, id, expected, consumer, limits)?;
        self.loads += 1;
        self.verified.insert(id, reference.clone());
        Ok(reference)
    }

    /// Number of distinct baselines read and verified from disk through this
    /// cache. Reuses do not grow the count.
    pub fn verified_loads(&self) -> usize {
        self.loads
    }

    pub fn is_cached(&self, id: u32) -> bool {
        self.verified.contains_key(&id)
    }
}
