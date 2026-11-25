mod codec;
mod state;

pub use codec::{ decode, encode, pack, unpack, Codec, Encoded, Preference };
pub use state::{ Mask, Quality, Tally };
