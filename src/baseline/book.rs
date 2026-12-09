use super::{
    read_chain, read_chain_identity, read_identity, read_reference, Geometry, Identity, Reference,
};
use crate::bits::{cap, Code, Fault, Frame, Limits, Result};
use std::collections::BTreeMap;
use std::io::{Read, Seek};

#[derive(Clone, Copy, Debug)]
pub struct Registered {
    pub identity: Identity,
    pub frame: Frame,
}

#[derive(Clone, Debug)]
enum Entry {
    /// A standalone V1 baseline with a fully packed mask.
    Frame(Registered),
    /// A chained baseline whose mask is the XOR delta against its parent.
    Chain(Registered),
    Duplicate(Fault),
}

impl Entry {
    fn registered(&self) -> Option<&Registered> {
        match self {
            Entry::Frame(item) | Entry::Chain(item) => Some(item),
            Entry::Duplicate(_) => None,
        }
    }
}

#[derive(Clone, Default)]
pub struct BaselineBook {
    records: BTreeMap<u32, Entry>,
}

impl BaselineBook {
    /// Registers a standalone V1 baseline frame (frame kind 2).
    pub fn add<R: Read + Seek>(
        &mut self,
        input: &mut R,
        frame: Frame,
        limits: &Limits,
    ) -> Result<Registered> {
        let mut header = [0; 16];
        frame.read(input, 0, &mut header)?;
        let (identity, _) = read_identity(&header, frame.body())?;
        let item = Registered { identity, frame };
        self.register(Entry::Frame(item), frame, limits)
    }

    /// Registers a chained baseline frame (frame kind 5). Only the header is
    /// inspected here; the parent link is validated when the lineage is
    /// walked, where missing, forward and cyclic references are reported.
    pub fn add_chain<R: Read + Seek>(
        &mut self,
        input: &mut R,
        frame: Frame,
        limits: &Limits,
    ) -> Result<Registered> {
        let mut header = [0; 20];
        frame.read(input, 0, &mut header)?;
        let (identity, _) = read_chain_identity(&header, frame.body())?;
        let item = Registered { identity, frame };
        self.register(Entry::Chain(item), frame, limits)
    }

    fn register(&mut self, entry: Entry, frame: Frame, limits: &Limits) -> Result<Registered> {
        let item = *entry
            .registered()
            .expect("a new registration carries a record");
        let id = item.identity.id;
        if self.records.contains_key(&id) {
            let error = Fault::new(
                Code::Duplicate,
                frame.body(),
                format!("baseline {id} is declared more than once"),
            );
            self.records.insert(id, Entry::Duplicate(error.clone()));
            return Err(error);
        }
        cap(
            self.records.len() + 1,
            limits.baselines,
            frame.body(),
            "baseline count",
        )?;
        self.records.insert(id, entry);
        Ok(item)
    }

    fn registered_item(&self, id: u32, consumer: Frame) -> Result<Registered> {
        match self.records.get(&id) {
            Some(Entry::Frame(item)) | Some(Entry::Chain(item)) => {
                if item.frame.sequence < consumer.sequence {
                    Ok(*item)
                } else {
                    Err(Fault::new(
                        Code::Reference,
                        item.frame.body(),
                        format!("baseline {id} follows its consumer"),
                    ))
                }
            }
            Some(Entry::Duplicate(error)) => Err(error.clone()),
            None => Err(Fault::new(
                Code::Reference,
                consumer.body(),
                format!("baseline {id} is absent"),
            )),
        }
    }

    pub fn locate(&self, id: u32, consumer: Frame) -> Result<Registered> {
        self.registered_item(id, consumer)
    }

    /// Resolves the logical, fully reconstructed mask of the named baseline,
    /// following parent links as needed. `depth` bounds the lineage walk so a
    /// user-set trace scope cannot be exceeded; a cycle is reported rather
    /// than followed.
    fn resolve<R: Read + Seek>(
        &self,
        input: &mut R,
        id: u32,
        expected: Geometry,
        consumer: Option<Frame>,
        limits: &Limits,
        depth: usize,
        trail: &mut Vec<u32>,
    ) -> Result<Reference> {
        let item = match consumer {
            Some(frame) => self.locate(id, frame)?,
            None => match self.records.get(&id) {
                Some(entry) => *entry.registered().ok_or_else(|| {
                    Fault::new(Code::Reference, 0, format!("baseline {id} is absent"))
                })?,
                None => {
                    return Err(Fault::new(
                        Code::Reference,
                        0,
                        format!("baseline {id} is absent"),
                    ))
                }
            },
        };
        if trail.contains(&id) {
            trail.push(id);
            return Err(Fault::new(
                Code::Reference,
                item.frame.body(),
                format!(
                    "baseline lineage contains a cycle: {}",
                    describe_trail(trail)
                ),
            ));
        }
        if trail.len() >= depth {
            return Err(Fault::new(
                Code::Reference,
                item.frame.body(),
                format!("baseline {id} exceeds the configured lineage depth of {depth}"),
            ));
        }
        trail.push(id);
        let reference = match self.records.get(&id).expect("entry validated above") {
            Entry::Frame(_) => item.read(input, limits)?,
            Entry::Chain(_) => {
                let parent = self.resolve(
                    input,
                    item.identity.parent,
                    item.identity.geometry,
                    None,
                    limits,
                    depth,
                    trail,
                )?;
                let body = item.frame.read_verified(input)?;
                read_chain(&body, item.frame.body(), &parent.mask, limits)?
            }
            Entry::Duplicate(error) => return Err(error.clone()),
        };
        trail.pop();
        if reference.identity.geometry != expected {
            return Err(Fault::new(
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
                ),
            ));
        }
        Ok(reference)
    }

    pub fn read<R: Read + Seek>(
        &self,
        input: &mut R,
        id: u32,
        expected: Geometry,
        consumer: Frame,
        limits: &Limits,
    ) -> Result<Reference> {
        let depth = limits.lineage_depth;
        self.resolve(
            input,
            id,
            expected,
            Some(consumer),
            limits,
            depth,
            &mut Vec::new(),
        )
    }

    /// Reads a baseline for a whole-archive audit, using its own recorded
    /// geometry as the expectation. Parent ordering is trusted from the scan;
    /// the frame sequence rule applies to consuming groups instead.
    pub fn audit_read<R: Read + Seek>(
        &self,
        input: &mut R,
        id: u32,
        limits: &Limits,
    ) -> Result<Reference> {
        let item = match self.records.get(&id) {
            Some(entry) => *entry.registered().expect("caller skips duplicate entries"),
            None => {
                return Err(Fault::new(
                    Code::Reference,
                    0,
                    format!("baseline {id} is absent"),
                ))
            }
        };
        let depth = limits.lineage_depth;
        self.resolve(
            input,
            id,
            item.identity.geometry,
            None,
            limits,
            depth,
            &mut Vec::new(),
        )
    }

    pub fn unique_count(&self) -> usize {
        self.records.len()
    }

    /// Returns the parent baseline number for a chained baseline, or zero for
    /// a standalone baseline or an unknown id.
    pub fn parent_of(&self, id: u32) -> u32 {
        self.records
            .get(&id)
            .and_then(Entry::registered)
            .map_or(0, |item| item.identity.parent)
    }
}

fn describe_trail(trail: &[u32]) -> String {
    trail
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(" -> ")
}

impl Registered {
    pub fn read<R: Read + Seek>(&self, input: &mut R, limits: &Limits) -> Result<Reference> {
        let body = self.frame.read_verified(input)?;
        let reference = read_reference(&body, self.frame.body(), limits)?;
        if reference.identity != self.identity {
            return Err(Fault::new(
                Code::Reference,
                self.frame.body(),
                "baseline identity changed since scan",
            ));
        }
        Ok(reference)
    }
}
