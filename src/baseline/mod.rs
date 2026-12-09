mod book;
mod choose;
mod record;

pub use book::{ BaselineBook, Registered };
pub use choose::{ choose, independent_size, resolve_group, Choice };
pub use record::{ encode_reference, read_identity, read_reference, Geometry, Identity, Reference };
