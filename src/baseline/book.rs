use super::{ read_identity, read_reference, Geometry, Identity, Reference };
use crate::bits::{ cap, Code, Fault, Frame, Limits, Result };
use std::collections::BTreeMap;
use std::io::{ Read, Seek };

#[derive(Clone, Copy, Debug)]
pub struct Registered {
    pub identity: Identity,
    pub frame: Frame,
}

#[derive(Clone, Debug)]
enum Entry {
    Frame(Registered),
    Duplicate(Fault),
}

#[derive(Default)]
pub struct BaselineBook {
    records: BTreeMap<u32, Entry>,
}

impl BaselineBook {
    pub fn add<R: Read + Seek>(
        &mut self,
        input: &mut R,
        frame: Frame,
        limits: &Limits
    ) -> Result<Registered> {
        let mut header = [0; 16];
        frame.read(input, 0, &mut header)?;
        let (identity, _) = read_identity(&header, frame.body())?;
        let item = Registered { identity, frame };
        if self.records.contains_key(&identity.id) {
            let error = Fault::new(
                Code::Duplicate,
                frame.body(),
                format!("baseline {} is declared more than once", identity.id)
            );
            self.records.insert(identity.id, Entry::Duplicate(error.clone()));
            return Err(error);
        }
        cap(self.records.len() + 1, limits.baselines, frame.body(), "baseline count")?;
        self.records.insert(identity.id, Entry::Frame(item));
        Ok(item)
    }

    pub fn locate(&self, id: u32, consumer: Frame) -> Result<Registered> {
        match self.records.get(&id) {
            Some(Entry::Frame(frame)) if frame.frame.sequence < consumer.sequence => Ok(*frame),
            Some(Entry::Frame(frame)) =>
                Err(
                    Fault::new(
                        Code::Reference,
                        frame.frame.body(),
                        format!("baseline {id} follows its consumer")
                    )
                ),
            Some(Entry::Duplicate(error)) => Err(error.clone()),
            None =>
                Err(
                    Fault::new(Code::Reference, consumer.body(), format!("baseline {id} is absent"))
                ),
        }
    }

    pub fn read<R: Read + Seek>(
        &self,
        input: &mut R,
        id: u32,
        expected: Geometry,
        consumer: Frame,
        limits: &Limits
    ) -> Result<Reference> {
        let item = self.locate(id, consumer)?;
        let reference = item.read(input, limits)?;
        if reference.identity.geometry != expected {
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
        Ok(reference)
    }

    pub fn unique_count(&self) -> usize {
        self.records.len()
    }
}

impl Registered {
    pub fn read<R: Read + Seek>(&self, input: &mut R, limits: &Limits) -> Result<Reference> {
        let body = self.frame.read_verified(input)?;
        let reference = read_reference(&body, self.frame.body(), limits)?;
        if reference.identity != self.identity {
            return Err(
                Fault::new(
                    Code::Reference,
                    self.frame.body(),
                    "baseline identity changed since scan"
                )
            );
        }
        Ok(reference)
    }
}
