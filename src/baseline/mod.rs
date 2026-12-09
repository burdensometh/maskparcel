mod book;
mod cache;
mod record;

pub use book::{ BaselineBook, Registered };
pub use cache::BaselineCache;
pub use record::{ encode_reference, read_identity, read_reference, Geometry, Identity, Reference };
