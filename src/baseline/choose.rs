use super::{ Geometry, Reference };
use crate::bits::{ Code, Fault, Result };
use crate::mask::{ encode, Mask, Preference };
use std::collections::BTreeMap;

/// Outcome of evaluating every admissible encoding for one group.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Choice {
    /// Keep an independent codec; the payload carries no baseline number.
    Independent,
    /// Encode delta runs against this already declared baseline.
    Baseline(u32),
}

/// Independent mask size used when no reference can beat it.
///
/// Packed and run encoding are both evaluated, mirroring the historical
/// `auto` contract: runs win only when strictly shorter, packed breaks ties.
pub fn independent_size(mask: &Mask) -> Result<usize> {
    let encoded = encode(mask, Preference::Auto, None)?;
    Ok(encoded.bytes.len())
}

/// Pick the cheapest representation for a group marked `auto`.
///
/// Candidates are the two independent codecs plus every previously declared
/// baseline whose group, width and tick count match the group geometry. The
/// measured full encoded mask length decides, so a reference is only chosen
/// when it is strictly smaller than the best independent encoding. Baselines
/// are visited in ascending identifier order and the first strictly shortest
/// one is kept, which makes equal-size ties resolve to the smallest number and
/// keeps the decision reproducible regardless of map iteration internals.
pub fn choose(
    mask: &Mask,
    geometry: Geometry,
    references: &BTreeMap<u32, Reference>
) -> Result<Choice> {
    let mut best = independent_size(mask)?;
    let mut choice = Choice::Independent;
    for (&id, reference) in references {
        if reference.identity.geometry != geometry {
            continue;
        }
        if reference.mask.len() != mask.len() {
            return Err(
                Fault::new(
                    Code::Reference,
                    0,
                    format!(
                        "baseline {id} stores {} cells but group {}.{} needs {}",
                        reference.mask.len(),
                        geometry.group,
                        geometry.ticks,
                        mask.len()
                    )
                )
            );
        }
        let encoded = encode(mask, Preference::Baseline(id), Some(&reference.mask))?;
        if encoded.bytes.len() < best {
            best = encoded.bytes.len();
            choice = Choice::Baseline(id);
        }
    }
    Ok(choice)
}

/// Resolve every `auto` group in a batch to a concrete preference.
///
/// Explicit `raw`, `rle` and `ref:<id>` preferences are returned untouched so
/// the legacy manual flow keeps its exact semantics.
pub fn resolve_group(
    group: u16,
    ticks: u32,
    mask: &Mask,
    catalog_width: u16,
    preference: Preference,
    references: &BTreeMap<u32, Reference>
) -> Result<Preference> {
    match preference {
        Preference::Auto => {
            let geometry = Geometry {
                group,
                width: catalog_width,
                ticks,
            };
            match choose(mask, geometry, references)? {
                Choice::Independent => Ok(Preference::Auto),
                Choice::Baseline(id) => Ok(Preference::Baseline(id)),
            }
        }
        other => Ok(other),
    }
}
