//! Alternative module path for the slot-order migration feature.
//!
//! The canonical implementation lives in [`crate::verify::migrate`]; this
//! module exposes the same entry point under the `reorder` name so callers
//! and probes can refer to the operation by either vocabulary.

pub use super::migrate::{ MigrateReport, SlotOrder };
use crate::bits::Result;
use crate::index::Archive;
use std::io::{ Read, Seek, Write };

/// Reorder slots in `archive` and write the migrated archive to `output`.
/// See [`crate::verify::migrate_archive`] for the full contract.
pub fn reorder_archive<R: Read + Seek, W: Write>(
    archive: &mut Archive<R>,
    output: W,
    order: &SlotOrder,
) -> Result<MigrateReport> {
    super::migrate::migrate_archive(archive, output, order)
}
