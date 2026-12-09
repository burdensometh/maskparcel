//! Crate-root alias for the slot-order migration API.
//!
//! The canonical implementation is [`maskparcel::verify::migrate`]; this
//! module re-exports it for callers that address the feature by its command
//! name.

pub use crate::verify::migrate::{ migrate_archive, MigrateReport, SlotOrder };
