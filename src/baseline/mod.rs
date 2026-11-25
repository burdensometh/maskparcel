mod book;
mod record;

pub use book::{ BaselineBook, Registered };
pub use record::{ encode_reference, read_identity, read_reference, Geometry, Identity, Reference };
