use crate::bits::{ cap, u16_of, Code, Fault, Limits, Reader, Result, Writer };
use std::collections::{ btree_map::Entry, BTreeMap, BTreeSet };

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Sensor {
    pub id: u16,
    pub name: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Group {
    pub id: u16,
    pub sensors: Vec<u16>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Catalog {
    sensors: BTreeMap<u16, Sensor>,
    groups: BTreeMap<u16, Group>,
    assignments: BTreeMap<u16, (u16, usize)>,
}

#[derive(Clone, Default)]
pub struct CatalogBuilder {
    sensors: BTreeMap<u16, Sensor>,
    names: BTreeSet<String>,
    groups: BTreeMap<u16, Group>,
    assignments: BTreeMap<u16, (u16, usize)>,
}

impl CatalogBuilder {
    pub fn is_empty(&self) -> bool {
        self.sensors.is_empty() && self.groups.is_empty()
    }

    pub fn sensor(&mut self, id: u16, name: &str, limits: &Limits, offset: u64) -> Result<()> {
        if id == 0 || !valid_name(name) {
            return Err(
                Fault::new(
                    Code::Layout,
                    offset,
                    "sensor needs a positive number and a 1–48 character ASCII identifier"
                )
            );
        }
        cap(self.sensors.len() + 1, limits.sensors, offset, "sensors")?;
        let Entry::Vacant(location) = self.sensors.entry(id) else {
            return Err(Fault::new(Code::Duplicate, offset, format!("repeated sensor {id}")));
        };
        if !self.names.insert(name.to_owned()) {
            return Err(Fault::new(Code::Duplicate, offset, format!("repeated sensor name {name}")));
        }
        location.insert(Sensor { id, name: name.to_owned() });
        Ok(())
    }

    pub fn group(
        &mut self,
        id: u16,
        sensors: Vec<u16>,
        limits: &Limits,
        offset: u64
    ) -> Result<()> {
        if id == 0 || sensors.is_empty() {
            return Err(
                Fault::new(
                    Code::Layout,
                    offset,
                    "group requires a positive number and at least one sensor"
                )
            );
        }
        cap(self.groups.len() + 1, limits.groups, offset, "groups")?;
        cap(sensors.len(), limits.sensors, offset, "group width")?;
        if self.groups.contains_key(&id) {
            return Err(Fault::new(Code::Duplicate, offset, format!("repeated group {id}")));
        }
        let mut unique = BTreeSet::new();
        for &sensor in &sensors {
            if !self.sensors.contains_key(&sensor) {
                return Err(
                    Fault::new(
                        Code::Layout,
                        offset,
                        format!("group {id} uses undeclared sensor {sensor}")
                    )
                );
            }
            if self.assignments.contains_key(&sensor) || !unique.insert(sensor) {
                return Err(
                    Fault::new(
                        Code::Duplicate,
                        offset,
                        format!("sensor {sensor} belongs to multiple group slots")
                    )
                );
            }
        }
        for (position, &sensor) in sensors.iter().enumerate() {
            self.assignments.insert(sensor, (id, position));
        }
        self.groups.insert(id, Group { id, sensors });
        Ok(())
    }

    pub fn finish(self, offset: u64) -> Result<Catalog> {
        if self.sensors.is_empty() || self.assignments.len() != self.sensors.len() {
            return Err(
                Fault::new(
                    Code::Layout,
                    offset,
                    "all sensors must be assigned to exactly one group"
                )
            );
        }
        Ok(Catalog {
            sensors: self.sensors,
            groups: self.groups,
            assignments: self.assignments,
        })
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() &&
        name.len() <= 48 &&
        name
            .bytes()
            .all(|byte| { byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.') })
}

impl Catalog {
    pub fn sensors(&self) -> impl ExactSizeIterator<Item = &Sensor> {
        self.sensors.values()
    }

    pub fn groups(&self) -> impl ExactSizeIterator<Item = &Group> {
        self.groups.values()
    }

    pub fn lookup(&self, sensor: u16) -> Option<(u16, usize)> {
        self.assignments.get(&sensor).copied()
    }

    pub fn sensor(&self, id: u16) -> Option<&Sensor> {
        self.sensors.get(&id)
    }

    pub fn group(&self, id: u16) -> Option<&Group> {
        self.groups.get(&id)
    }

    pub fn group_width(&self, id: u16, offset: u64) -> Result<u16> {
        let group = self
            .group(id)
            .ok_or_else(|| Fault::new(Code::Layout, offset, format!("unknown group {id}")))?;
        u16_of(group.sensors.len(), offset, "group width")
    }

    pub fn read(data: &[u8], origin: u64, limits: &Limits) -> Result<Self> {
        let mut reader = Reader::new(data, origin);
        let sensors = usize::from(reader.u16()?);
        let groups = usize::from(reader.u16()?);
        cap(sensors, limits.sensors, origin, "sensor count")?;
        cap(groups, limits.groups, origin + 2, "group count")?;
        let mut build = CatalogBuilder::default();
        for _ in 0..sensors {
            let offset = reader.offset();
            let id = reader.u16()?;
            let name_bytes = usize::from(reader.u8()?);
            let name = std::str
                ::from_utf8(reader.take(name_bytes)?)
                .map_err(|_| Fault::new(Code::Layout, offset + 3, "sensor name is not UTF-8"))?;
            build.sensor(id, name, limits, offset)?;
        }
        for _ in 0..groups {
            let offset = reader.offset();
            let id = reader.u16()?;
            let width = usize::from(reader.u16()?);
            cap(width, limits.sensors, offset + 2, "group width")?;
            let mut members = Vec::with_capacity(width);
            for _ in 0..width {
                members.push(reader.u16()?);
            }
            build.group(id, members, limits, offset)?;
        }
        reader.finish()?;
        build.finish(origin)
    }

    pub fn write(&self) -> Result<Vec<u8>> {
        let mut output = Writer::new();
        output.u16(u16_of(self.sensors.len(), 0, "sensor count")?);
        output.u16(u16_of(self.groups.len(), 0, "group count")?);
        for sensor in self.sensors.values() {
            output.u16(sensor.id);
            output.u8(sensor.name.len() as u8);
            output.append(sensor.name.as_bytes());
        }
        for group in self.groups.values() {
            output.u16(group.id);
            output.u16(u16_of(group.sensors.len(), 0, "group width")?);
            for &sensor in &group.sensors {
                output.u16(sensor);
            }
        }
        Ok(output.into_vec())
    }
}
