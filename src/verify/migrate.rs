//! Slot-order migration.
//!
//! Equipment rewiring keeps sensor numbers and group membership but changes
//! the slot order inside a group.  This module rewrites an archive into a
//! caller supplied slot order while preserving, for every sensor sample:
//!
//! * the batch time grid (sample timestamps),
//! * the quality reason (`P`/`S`/`D`/`O` = present / sensor missing /
//!   dropped / suppressed),
//! * the measurement stored for every present cell,
//! * the numbered baseline relationship of delta groups.
//!
//! The migration decodes the source archive through the same verification
//! path used by `check`, permutes cell axes by sensor identity and re-encodes
//! a fresh archive with the standard writer.  Both the baseline masks and the
//! delta XOR masks are permuted with the same slot permutation, so a delta
//! group's XOR relationship to its numbered baseline keeps verifying in the
//! migrated file.
//!
//! A source archive that does not fully verify (including a bad baseline) is
//! rejected before any output is committed; callers writing through
//! [`crate::verify::atomic_output`] therefore leave a pre-existing target
//! untouched.

use super::audit;
use crate::baseline::{ Reference, Registered };
use crate::bits::{ cap, Code, Fault, Limits, Result };
use crate::index::{ Archive, ParcelWriter };
use crate::mask::{ Codec, Mask, Preference, Quality };
use crate::parcel::{ Catalog, CatalogBuilder, GroupInput, TextEvent };
use std::collections::{ BTreeMap, BTreeSet };
use std::io::{ Read, Seek, Write };

/// The requested target slot order: group number -> sensor numbers in the
/// order they should occupy in the migrated catalog and payloads.
///
/// Every listed group must already exist and its sensor list must be a
/// permutation of that group's current membership.  Groups absent from the
/// order keep their current slot order.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SlotOrder {
    groups: BTreeMap<u16, Vec<u16>>,
}

impl SlotOrder {
    /// An empty order; every group keeps its current layout.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of groups with an explicit target order.
    pub fn group_count(&self) -> usize {
        self.groups.len()
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Explicit `(group, ordered sensors)` entries, ascending by group number.
    pub fn groups(&self) -> impl Iterator<Item = (u16, &[u16])> {
        self.groups.iter().map(|(group, sensors)| (*group, sensors.as_slice()))
    }

    /// Build an order from an explicit map.  Sensor lists are validated only
    /// against each other (positive, unique, within sensor limits); catalog
    /// membership is checked by [`SlotOrder::target_catalog`].
    pub fn from_map(groups: BTreeMap<u16, Vec<u16>>, limits: &Limits) -> Result<Self> {
        let mut order = Self::new();
        for (group, sensors) in groups {
            order.set(group, sensors, limits)?;
        }
        Ok(order)
    }

    /// Replace the target order for one group.  The list must be non-empty and
    /// contain distinct positive sensor numbers.
    pub fn set(&mut self, group: u16, sensors: Vec<u16>, limits: &Limits) -> Result<()> {
        if group == 0 {
            return Err(Fault::new(Code::Input, 0, "slot order group number must be positive"));
        }
        if sensors.is_empty() {
            return Err(Fault::new(
                Code::Input,
                0,
                format!("slot order for group {group} needs at least one sensor"),
            ));
        }
        cap(sensors.len(), limits.sensors, 0, "slot order width")?;
        let mut unique = BTreeSet::new();
        for &sensor in &sensors {
            if sensor == 0 {
                return Err(Fault::new(
                    Code::Input,
                    0,
                    format!("slot order for group {group} contains sensor number zero"),
                ));
            }
            if !unique.insert(sensor) {
                return Err(Fault::new(
                    Code::Input,
                    0,
                    format!("slot order for group {group} repeats sensor {sensor}"),
                ));
            }
        }
        if self.groups.contains_key(&group) {
            return Err(Fault::new(
                Code::Input,
                0,
                format!("slot order declares group {group} more than once"),
            ));
        }
        self.groups.insert(group, sensors);
        Ok(())
    }

    /// Parse an order specification.
    ///
    /// Accepted text (comments start with `#`, blank lines are ignored):
    ///
    /// * `group 4 3,7` — the import grammar's group declaration (the keyword
    ///   is optional, and whitespace-separated comma lists are all accepted);
    /// * `4 3,7`, `4=3,7` or `4:3,7` — compact one-group statements;
    /// * several statements separated by newlines or `;`, e.g.
    ///   `4=3,7;9=19`.
    pub fn parse(text: &str, limits: &Limits) -> Result<Self> {
        let mut order = Self::new();
        for (line_index, raw_line) in text.lines().enumerate() {
            let line = line_index + 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            for statement in trimmed.split(';') {
                let statement = statement.trim();
                if statement.is_empty() {
                    continue;
                }
                order.parse_statement(statement, line, limits)?;
            }
        }
        Ok(order)
    }

    fn parse_statement(&mut self, statement: &str, line: usize, limits: &Limits) -> Result<()> {
        let mut tokens: Vec<&str> = statement.split_whitespace().collect();
        if tokens.is_empty() {
            return Ok(());
        }
        if tokens[0].eq_ignore_ascii_case("group") {
            tokens.remove(0);
        } else if matches!(tokens[0], "sensor" | "base" | "batch" | "data" | "end") {
            // An order file may carry ordinary import/catalog lines; only the
            // group declarations define the requested slot order.
            return Ok(());
        }
        if tokens.is_empty() {
            return Err(order_error(line, "missing group number"));
        }
        let head = tokens.remove(0);
        let (group_text, head_members) = match head.find(|c: char| c == ':' || c == '=') {
            Some(separator) => (&head[..separator], Some(&head[separator + 1..])),
            None if head.contains(',') => {
                // A single comma-joined statement such as `4,3,7`.
                let first = head.find(',').expect("comma present");
                (&head[..first], Some(&head[first + 1..]))
            }
            None => (head, None),
        };
        let group = parse_id(group_text, "group number", line)?;
        let mut sensors = Vec::new();
        if let Some(list) = head_members {
            add_member_list(&mut sensors, list, line, limits)?;
        }
        for token in tokens {
            if matches!(token, "->" | "=>" | "→") {
                continue;
            }
            add_member_list(&mut sensors, token, line, limits)?;
        }
        if sensors.is_empty() {
            return Err(order_error(
                line,
                format!("group {group} is missing its ordered sensor list"),
            ));
        }
        self.set(group, sensors, limits)
            .map_err(|fault| with_line(fault, line))?;
        Ok(())
    }

    /// Validate the order against a source catalog and return the catalog that
    /// should be written: identical sensors, names, group numbers and
    /// membership sets, with each group's sensor vector in the requested
    /// order (unchanged for groups not mentioned).
    pub fn target_catalog(&self, source: &Catalog, limits: &Limits) -> Result<Catalog> {
        for &group_id in self.groups.keys() {
            if source.group(group_id).is_none() {
                return Err(Fault::new(
                    Code::Input,
                    0,
                    format!("slot order names unknown group {group_id}"),
                ));
            }
        }
        let mut builder = CatalogBuilder::default();
        for sensor in source.sensors() {
            builder.sensor(sensor.id, &sensor.name, limits, 0)?;
        }
        for group in source.groups() {
            let target = match self.groups.get(&group.id) {
                Some(requested) => {
                    if requested.len() != group.sensors.len() {
                        return Err(Fault::new(
                            Code::Input,
                            0,
                            format!(
                                "slot order for group {} lists {} sensors but the archive group has {}",
                                group.id,
                                requested.len(),
                                group.sensors.len()
                            ),
                        ));
                    }
                    let current: BTreeSet<u16> = group.sensors.iter().copied().collect();
                    let mut seen = BTreeSet::new();
                    for &sensor in requested {
                        if !current.contains(&sensor) {
                            return Err(Fault::new(
                                Code::Input,
                                0,
                                format!(
                                    "slot order for group {} places sensor {sensor} outside that group",
                                    group.id
                                ),
                            ));
                        }
                        if !seen.insert(sensor) {
                            return Err(Fault::new(
                                Code::Input,
                                0,
                                format!(
                                    "slot order for group {} repeats sensor {sensor}",
                                    group.id
                                ),
                            ));
                        }
                    }
                    // Length plus membership and uniqueness makes this a
                    // permutation; assert the sets anyway for a clear error.
                    if seen != current {
                        return Err(Fault::new(
                            Code::Input,
                            0,
                            format!(
                                "slot order for group {} must permute exactly its existing sensors",
                                group.id
                            ),
                        ));
                    }
                    requested.clone()
                }
                None => group.sensors.clone(),
            };
            builder.group(group.id, target, limits, 0)?;
        }
        builder.finish(0)
    }

    /// Slot permutation for one group: `permutation[new_slot] = old_slot`.
    /// The returned vector has the group width.
    fn permutation(&self, group: u16, current: &[u16]) -> Vec<usize> {
        let target = self.groups.get(&group).map_or(current, Vec::as_slice);
        let old_position: BTreeMap<u16, usize> = current
            .iter()
            .enumerate()
            .map(|(slot, &sensor)| (sensor, slot))
            .collect();
        target
            .iter()
            .map(|&sensor| {
                *old_position
                    .get(&sensor)
                    .expect("target catalog validated the permutation")
            })
            .collect()
    }

    /// Number of groups whose declared order actually changes.
    pub fn changed_groups(&self, catalog: &Catalog) -> usize {
        catalog
            .groups()
            .filter(|group| {
                self.groups
                    .get(&group.id)
                    .is_some_and(|target| target != &group.sensors)
            })
            .count()
    }
}

/// Outcome of a successful migration.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MigrateReport {
    pub reordered_groups: usize,
    pub unchanged_groups: usize,
    pub baselines: usize,
    pub batches: usize,
    pub groups: usize,
    pub cells: usize,
    pub present_values: usize,
}

/// Rewrite `archive` into `output` with the requested [`SlotOrder`].
///
/// The source is fully audited first; any verification failure (in
/// particular a bad or unreadable baseline or a broken delta chain) aborts
/// with the underlying fault before the output writer is sealed.  The output
/// is a complete, self-consistent MaskParcel archive with preserved numbers,
/// grids, codecs and baseline references.
pub fn migrate_archive<R: Read + Seek, W: Write>(
    archive: &mut Archive<R>,
    output: W,
    order: &SlotOrder,
) -> Result<MigrateReport> {
    // Verification gate: mirror `check` so a bad baseline (or any other
    // unhealthy data) refuses the migration rather than copying corruption.
    let evidence = audit(archive);
    if !evidence.is_healthy() {
        if let Some(finding) = evidence.findings.first() {
            return Err(finding.fault.clone());
        }
        return Err(Fault::new(
            Code::Layout,
            0,
            "source archive failed verification",
        ));
    }

    let limits = archive.limits().clone();
    let target_catalog = order.target_catalog(archive.catalog(), &limits)?;
    let mut report = MigrateReport {
        reordered_groups: order.changed_groups(archive.catalog()),
        unchanged_groups: archive.catalog().groups().len() - order.changed_groups(archive.catalog()),
        ..MigrateReport::default()
    };

    let mut writer = ParcelWriter::start(output, &limits)?;
    writer.event(TextEvent::Catalog(target_catalog))?;

    // Baseline frames keep their numbers and geometry; only the packed cell
    // order is permuted.  Emitting every baseline before every batch also
    // keeps the "reference precedes consumer" frame rule regardless of the
    // source's physical frame interleaving.
    let baselines: Vec<Registered> = archive.registered().to_vec();
    for registered in baselines {
        let reference = registered.read(archive.input_mut(), &limits)?;
        let group = reference.identity.geometry.group;
        let width = usize::from(reference.identity.geometry.width);
        let current = archive
            .catalog()
            .group(group)
            .ok_or_else(|| Fault::new(Code::Layout, registered.frame.body(), "baseline group missing from catalog"))?
            .sensors
            .clone();
        let permutation = order.permutation(group, &current);
        if permutation.len() != width {
            return Err(Fault::new(
                Code::Layout,
                registered.frame.body(),
                "baseline width disagrees with its catalog group",
            ));
        }
        let mask = permute_mask(&reference.mask, width, &permutation);
        writer.event(TextEvent::Reference(Reference {
            identity: reference.identity,
            mask,
        }))?;
        report.baselines += 1;
    }

    // Batches keep numbers and time grids.  Each group is decoded against the
    // verified source (delta groups resolve their original baseline), then
    // its qualities and measurements are moved to the new slots.  Re-encoding
    // with the same codec preference preserves the delta relationship: the
    // writer's baseline mask is the permuted one, so the emitted XOR runs are
    // exactly the permutation of the original XOR cells.
    let batch_ids: Vec<u32> = archive.batches().map(|batch| batch.header.id).collect();
    for batch_id in batch_ids {
        let batch = archive
            .batch(batch_id)
            .cloned()
            .ok_or_else(|| Fault::new(Code::Layout, 0, format!("batch {batch_id} disappeared")))?;
        let header = batch.header;
        let mut groups = Vec::with_capacity(batch.groups.len());
        for span in &batch.groups {
            let decoded = archive.decode(batch_id, span.group)?;
            let current = archive
                .catalog()
                .group(span.group)
                .ok_or_else(|| {
                    Fault::new(
                        Code::Layout,
                        batch.frame.body(),
                        format!("batch {batch_id} group {} missing from catalog", span.group),
                    )
                })?
                .sensors
                .clone();
            let permutation = order.permutation(span.group, &current);
            let (mask, values) = reorder_group(&decoded, &permutation);
            report.cells += mask.len();
            report.present_values += values.len();
            report.groups += 1;
            let preference = match span.codec {
                Codec::Packed => Preference::Packed,
                Codec::Runs => Preference::Runs,
                Codec::DeltaRuns => Preference::Baseline(span.baseline.ok_or_else(|| {
                    Fault::new(
                        Code::Reference,
                        batch.frame.body() + (span.relative as u64),
                        "delta group table lacks its baseline number",
                    )
                })?),
            };
            groups.push(GroupInput {
                group: span.group,
                preference,
                mask,
                values,
            });
        }
        writer.event(TextEvent::Batch(header, groups))?;
        report.batches += 1;
    }

    writer.finish()?;
    Ok(report)
}

/// Permute a mask whose cells are laid out tick-major with `width` slots per
/// tick.  `permutation[new_slot] = old_slot`.
fn permute_mask(mask: &Mask, width: usize, permutation: &[usize]) -> Mask {
    debug_assert_eq!(mask.len() % width, 0);
    let ticks = mask.len() / width;
    let mut states = Vec::with_capacity(mask.len());
    for tick in 0..ticks {
        let row = tick * width;
        for &old_slot in permutation {
            states.push(mask.states()[row + old_slot]);
        }
    }
    Mask::new(states)
}

/// Move a decoded group's qualities and its present-cell measurements into
/// the target slot order.  Values are rebuilt in the new mask's present-cell
/// order, which is the order the encoder expects.
fn reorder_group(
    decoded: &crate::parcel::DecodedGroup,
    permutation: &[usize],
) -> (Mask, Vec<i32>) {
    let width = decoded.width;
    let cells = decoded.mask.len();
    let mut value_at = vec![None; cells];
    for (tick, slot, _quality, value) in decoded.samples(0) {
        if let Some(measurement) = value {
            value_at[tick * width + slot] = Some(measurement);
        }
    }
    let mask = permute_mask(&decoded.mask, width, permutation);
    let ticks = mask.len() / width;
    let mut values = Vec::with_capacity(decoded.values.len());
    for tick in 0..ticks {
        let row = tick * width;
        for new_slot in 0..width {
            if mask.states()[row + new_slot] == Quality::Present {
                let old_cell = row + permutation[new_slot];
                values.push(
                    value_at[old_cell]
                        .expect("every present cell carries exactly one measurement"),
                );
            }
        }
    }
    debug_assert_eq!(values.len(), decoded.values.len());
    (mask, values)
}

fn add_member_list(
    sensors: &mut Vec<u16>,
    list: &str,
    line: usize,
    limits: &Limits,
) -> Result<()> {
    for field in list.split(',') {
        let field = field.trim();
        if field.is_empty() {
            continue;
        }
        cap(sensors.len() + 1, limits.sensors, 0, "slot order entries")?;
        sensors.push(parse_id(field, "sensor number", line)?);
    }
    Ok(())
}

fn parse_id(raw: &str, what: &str, line: usize) -> Result<u16> {
    raw.parse::<u16>().map_err(|_| order_error(line, format!("invalid {what} {raw:?}")))
}

fn order_error(line: usize, detail: impl Into<String>) -> Fault {
    Fault::new(Code::Input, 0, format!("slot order line {line}: {}", detail.into()))
}

fn with_line(mut fault: Fault, line: usize) -> Fault {
    fault.detail = format!("slot order line {line}: {}", fault.detail);
    fault
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Limits {
        Limits::default()
    }

    #[test]
    fn parses_group_lines_and_compact_forms() {
        let order = SlotOrder::parse("group 4 3,7\n9 19\n", &limits()).unwrap();
        assert_eq!(order.groups().collect::<Vec<_>>(), vec![(4, &[3u16, 7][..]), (9, &[19])]);

        let compact = SlotOrder::parse("4=3,7;9:19", &limits()).unwrap();
        assert_eq!(compact.groups().collect::<Vec<_>>(), vec![(4, &[3u16, 7][..]), (9, &[19])]);

        let spaced = SlotOrder::parse("4 3 7\n", &limits()).unwrap();
        assert_eq!(spaced.groups().collect::<Vec<_>>(), vec![(4, &[3u16, 7][..])]);

        let commented = SlotOrder::parse("# group 4 1,2\n\n", &limits()).unwrap();
        assert!(commented.is_empty());

        let arrow = SlotOrder::parse("4 -> 3,7\n", &limits()).unwrap();
        assert_eq!(arrow.groups().collect::<Vec<_>>(), vec![(4, &[3u16, 7][..])]);
        let comma_head = SlotOrder::parse("4,3,7\n", &limits()).unwrap();
        assert_eq!(comma_head.groups().collect::<Vec<_>>(), vec![(4, &[3u16, 7][..])]);
        let catalog_like = SlotOrder::parse(
            "sensor 7 temp\nsensor 3 pressure\ngroup 4 3,7\nbatch 1 0 1 1\nend\n",
            &limits(),
        )
        .unwrap();
        assert_eq!(catalog_like.groups().collect::<Vec<_>>(), vec![(4, &[3u16, 7][..])]);
    }

    #[test]
    fn rejects_bad_and_duplicate_specs() {
        assert!(SlotOrder::parse("group 4 0,7\n", &limits()).is_err());
        assert!(SlotOrder::parse("group 4 3,3\n", &limits()).is_err());
        assert!(SlotOrder::parse("group 4 3,7\ngroup 4 7,3\n", &limits()).is_err());
        assert!(SlotOrder::parse("nope 3\n", &limits()).is_err());
        assert!(SlotOrder::parse("group 4\n", &limits()).is_err());
    }

    #[test]
    fn target_catalog_requires_exact_permutation() {
        let source = Catalog::read(
            &{
                let mut w = crate::bits::Writer::new();
                w.u16(3);
                w.u16(2);
                for (id, name) in [(7u16, "temp"), (3u16, "pressure"), (19u16, "rotation")] {
                    w.u16(id);
                    w.u8(name.len() as u8);
                    w.append(name.as_bytes());
                }
                for (id, members) in [(4u16, vec![7u16, 3]), (9u16, vec![19u16])] {
                    w.u16(id);
                    w.u16(members.len() as u16);
                    for sensor in members {
                        w.u16(sensor);
                    }
                }
                w.into_vec()
            },
            0,
            &limits(),
        )
        .unwrap();
        let order = SlotOrder::parse("group 4 3,7\n", &limits()).unwrap();
        let target = order.target_catalog(&source, &limits()).unwrap();
        assert_eq!(target.group(4).unwrap().sensors, vec![3, 7]);
        assert_eq!(target.group(9).unwrap().sensors, vec![19]);
        // Names and ids survive.
        assert_eq!(target.sensor(7).unwrap().name, "temp");
        assert_eq!(target.sensor(3).unwrap().name, "pressure");

        let foreign = SlotOrder::parse("group 4 3,19\n", &limits()).unwrap();
        assert!(foreign.target_catalog(&source, &limits()).is_err());
        let missing = SlotOrder::parse("group 4 3\n", &limits()).unwrap();
        assert!(missing.target_catalog(&source, &limits()).is_err());
        let unknown_group = SlotOrder::parse("group 8 1\n", &limits()).unwrap();
        assert!(unknown_group.target_catalog(&source, &limits()).is_err());
    }

    #[test]
    fn permutes_mask_and_values_by_sensor_identity() {
        // Old order [7, 3], three ticks; qualities and values mirror round.txt.
        let mask = Mask::new(vec![
            Quality::Present,
            Quality::Present,
            Quality::Dropped,
            Quality::Present,
            Quality::Suppressed,
            Quality::Present,
        ]);
        let permutation = vec![1usize, 0]; // new [3,7] <- old [1,0]
        let reordered = permute_mask(&mask, 2, &permutation);
        assert_eq!(
            reordered.states(),
            &[
                Quality::Present, // new t0 slot0 = sensor 3 (old cell1 P)
                Quality::Present, // new t0 slot1 = sensor 7 (old cell0 P)
                Quality::Present, // t1 slot0 = sensor3 (old cell3 P)
                Quality::Dropped, // t1 slot1 = sensor7 (old cell2 D)
                Quality::Present, // t2 slot0 = sensor3 (old cell5 P)
                Quality::Suppressed, // t2 slot1 = sensor7 (old cell4 O)
            ]
        );
        // Values old P-order: cell0=0 (sensor7), cell1=11 (sensor3),
        // cell3=22 (sensor3), cell5=33 (sensor3). New P-order is
        // (t0,s3)=11, (t0,s7)=0, (t1,s3)=22, (t2,s3)=33.
        let decoded = crate::parcel::DecodedGroup {
            id: 4,
            width: 2,
            mask,
            values: vec![0, 11, 22, 33],
        };
        let (new_mask, new_values) = reorder_group(&decoded, &permutation);
        assert_eq!(new_values, vec![11, 0, 22, 33]);
        assert_eq!(new_mask, reordered);
    }
}
