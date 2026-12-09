use super::{ Archive, Finding, Projection, QueryOptions };
use crate::bits::{ Code, Fault, Result };
use crate::mask::{ Quality, Tally };
use std::collections::BTreeMap;
use std::io::{ Read, Seek };

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SensorCoverage {
    pub sensor: u16,
    pub planned_cells: u64,
    pub decoded_cells: usize,
    pub quality: Tally,
    pub earliest: Option<i64>,
    pub latest: Option<i64>,
    pub minimum: Option<i32>,
    pub maximum: Option<i32>,
    pub sum: i128,
}

impl SensorCoverage {
    fn new(sensor: u16) -> Self {
        Self {
            sensor,
            planned_cells: 0,
            decoded_cells: 0,
            quality: Tally::default(),
            earliest: None,
            latest: None,
            minimum: None,
            maximum: None,
            sum: 0,
        }
    }

    fn add(&mut self, time: i64, quality: Quality, value: Option<i32>) {
        self.decoded_cells += 1;
        self.quality.add(quality);
        self.earliest = Some(self.earliest.map_or(time, |previous| previous.min(time)));
        self.latest = Some(self.latest.map_or(time, |previous| previous.max(time)));
        if let Some(value) = value {
            self.minimum = Some(self.minimum.map_or(value, |previous| previous.min(value)));
            self.maximum = Some(self.maximum.map_or(value, |previous| previous.max(value)));
            self.sum += i128::from(value);
        }
    }

    pub fn unresolved(&self) -> u64 {
        self.planned_cells.saturating_sub(self.decoded_cells as u64)
    }
}

#[derive(Clone, Debug)]
pub struct Coverage {
    pub sensors: Vec<SensorCoverage>,
    pub findings: Vec<Finding>,
    pub complete: bool,
}

impl<R: Read + Seek> Archive<R> {
    pub fn coverage(&mut self, mut options: QueryOptions) -> Result<Coverage> {
        options.only_present = false;
        let projection = Projection::new(&options.sensors, self.catalog())?;
        let mut by_sensor = BTreeMap::new();
        for id in projection.groups() {
            let group = self
                .catalog()
                .group(id)
                .ok_or_else(||
                    Fault::new(Code::Layout, 0, "projection contains an unknown group")
                )?;
            for (slot, &sensor) in group.sensors.iter().enumerate() {
                if projection.contains(id, slot) {
                    by_sensor.insert(sensor, SensorCoverage::new(sensor));
                }
            }
        }
        if options.current {
            // Only authoritative samples are planned; hull bytes that a newer
            // batch shadows are not part of this view.
            for cell in self.current_plan(&options)?.cells {
                let group = self.catalog().group(cell.group).expect("winning group exists");
                for &sensor in &group.sensors {
                    if let Some(summary) = by_sensor.get_mut(&sensor) {
                        summary.planned_cells = summary.planned_cells.saturating_add(1);
                    }
                }
            }
        } else {
            for entry in self.plan(&options)?.groups {
                let group = self.catalog().group(entry.group).expect("group exists");
                for &sensor in &group.sensors {
                    if let Some(summary) = by_sensor.get_mut(&sensor) {
                        summary.planned_cells = summary.planned_cells.saturating_add(
                            entry.ticks.len() as u64
                        );
                    }
                }
            }
        }
        let report = self.query(&options, |row| {
            by_sensor
                .get_mut(&row.sensor)
                .expect("row sensor is projected")
                .add(row.time, row.quality, row.value);
            Ok(())
        })?;
        let complete = report.is_complete();
        Ok(Coverage {
            sensors: by_sensor.into_values().collect(),
            findings: report.findings,
            complete,
        })
    }
}
