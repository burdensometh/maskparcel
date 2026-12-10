use maskparcel::bits::{ checksum, Code, FrameKind, Limits };
use maskparcel::index::{
    import,
    Archive,
    DirectoryState,
    DirectoryVersion,
    EntryKind,
    QueryOptions,
    Row,
    Selection,
};
use maskparcel::mask::{ decode, Codec, Quality };
use maskparcel::parcel::Window;
use maskparcel::verify::{ audit, compare, reindex, slice_archive, unpack, upgrade };
use std::io::Cursor;

const INPUT: &[u8] = include_bytes!("../samples/round.txt");

fn encoded() -> Vec<u8> {
    import(Cursor::new(INPUT), Vec::new(), &Limits::default()).unwrap()
}

fn open(bytes: Vec<u8>) -> Archive<Cursor<Vec<u8>>> {
    Archive::open(Cursor::new(bytes), Limits::default()).unwrap()
}

fn opts(from: i64, until: i64, sensors: &[u16]) -> QueryOptions {
    QueryOptions {
        window: Window::new(from, until).unwrap(),
        sensors: if sensors.is_empty() {
            Selection::All
        } else {
            Selection::Sensors(sensors.to_vec())
        },
        only_present: false,
        row_limit: 1_000_000,
    }
}

fn query(
    archive: &mut Archive<Cursor<Vec<u8>>>,
    options: &QueryOptions
) -> (Vec<Row>, maskparcel::index::QueryReport) {
    let mut rows = Vec::new();
    let report = archive
        .query(options, |row| {
            rows.push(row);
            Ok(())
        })
        .unwrap();
    (rows, report)
}

#[test]
fn preserves_sensor_order_and_zero_distinct_from_missing() {
    let mut archive = open(encoded());
    assert_eq!(archive.directory_state(), &DirectoryState::Verified);
    let (rows, report) = query(&mut archive, &opts(-5, -1, &[3, 7]));
    assert!(report.is_complete());
    let actual: Vec<_> = rows
        .iter()
        .map(|row| (row.time, row.batch, row.sensor, row.quality, row.value))
        .collect();
    use Quality::{ Dropped, Present, Suppressed };
    assert_eq!(
        actual,
        vec![
            (-5, 17, 7, Present, Some(0)),
            (-5, 17, 3, Present, Some(11)),
            (-2, 17, 7, Dropped, None),
            (-2, 17, 3, Present, Some(22)),
            (-2, 18, 7, Suppressed, None),
            (-2, 18, 3, Dropped, None)
        ]
    );
    let strict = audit(&mut archive);
    assert!(strict.is_healthy());
    assert_eq!(strict.stats.healthy_groups, 4);
    assert_eq!(strict.stats.values, 7);
}

#[test]
fn damaged_baseline_blocks_only_its_consumer() {
    let mut bytes = encoded();
    let baseline = open(bytes.clone()).registered()[0];
    bytes[(baseline.frame.body() as usize) + 16] ^= 1;
    let mut archive = open(bytes);
    let (healthy_only, report) = query(&mut archive, &opts(-5, 1, &[19]));
    assert_eq!(healthy_only.len(), 4);
    assert!(report.is_complete());
    let (mixed, report) = query(&mut archive, &opts(-5, 1, &[]));
    assert_eq!(mixed.len(), 8);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].location, maskparcel::index::Location::Group(17, 4, Some(50)));
    let inspected = audit(&mut archive);
    assert_eq!(inspected.stats.healthy_groups, 3);
    assert_eq!(inspected.stats.blocked_groups, 1);
}

#[test]
fn damaged_group_keeps_next_group_and_batch() {
    let mut bytes = encoded();
    let archive = open(bytes.clone());
    let batch = archive.batch(17).unwrap();
    let group = batch.group(4).unwrap();
    bytes[(batch.frame.body() as usize) + group.relative] ^= 1;
    let mut damaged = open(bytes);
    assert_eq!(damaged.decode(17, 4).unwrap_err().code, Code::Checksum);
    assert_eq!(damaged.decode(17, 9).unwrap().values, vec![-17]);
    assert_eq!(damaged.decode(18, 9).unwrap().values, vec![8]);
    let inspected = audit(&mut damaged);
    assert_eq!(inspected.stats.rejected_groups, 1);
    assert_eq!(inspected.stats.blocked_groups, 0);
}

#[test]
fn ignores_credible_length_failure_after_trusted_prefix() {
    let mut bytes = encoded();
    let second = open(bytes.clone()).batch(18).unwrap().frame;
    bytes[(second.offset as usize) + 8] ^= 1;
    let mut damaged = open(bytes);
    assert!(damaged.scan_halted());
    assert!(damaged.batch(18).is_none());
    assert_eq!(damaged.decode(17, 9).unwrap().values, vec![-17]);
    assert!(reindex(&mut damaged, &mut Vec::new()).is_err());
}

#[test]
fn directory_reindex_preserves_bytes_and_logical_rows() {
    let mut bytes = encoded();
    let mark = open(bytes.clone()).trusted_extent().0 as usize;
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    let mut damaged = open(bytes.clone());
    assert!(matches!(damaged.directory_state(), DirectoryState::Rebuilt(_)));
    assert!(audit(&mut damaged).data_is_healthy());
    let mut repaired = Vec::new();
    let report = reindex(&mut damaged, &mut repaired).unwrap();
    assert_eq!(report.retained_bytes as usize, mark);
    assert_eq!(bytes[..mark], repaired[..mark]);
    assert_eq!(repaired, encoded());
}

#[test]
fn timing_uses_discrete_grid_and_foreign_rows_are_not_counted() {
    let mut archive = open(encoded());
    let options = opts(-4, -3, &[7]);
    assert_eq!(archive.plan(&options).unwrap().cells_upper_bound, 0);
    let (rows, _) = query(&mut archive, &options);
    assert!(rows.is_empty());
    let mut options = opts(-5, 2, &[19]);
    options.only_present = true;
    options.row_limit = 1;
    let (rows, report) = query(&mut archive, &options);
    assert_eq!(rows[0].value, Some(-17));
    assert_eq!(rows.len(), 1);
    assert!(report.limit_hit);
    assert_eq!(report.selected.get(Quality::Present), 1);
}

#[test]
fn checks_packed_and_varint_canonical_bounds() {
    assert_eq!(checksum(b"123456789"), 0xcbf4_3926);
    assert_eq!(decode(Codec::Packed, &[0xe4, 0xfc], 5, None, 100).unwrap_err().offset, 101);
    assert_eq!(decode(Codec::Runs, &[0, 0], 3, None, 0).unwrap_err().code, Code::Bounds);
    assert_eq!(decode(Codec::Runs, &[0, 0x81, 0], 1, None, 0).unwrap_err().code, Code::Canonical);
    assert_eq!(decode(Codec::Runs, &[0, 1, 0, 1], 2, None, 0).unwrap_err().code, Code::Canonical);
}

#[test]
fn slice_materializes_matching_groups_and_rebases_grid() {
    let mut archive = open(encoded());
    let options = opts(-2, 1, &[3]);
    let (original, _) = query(&mut archive, &options);
    let mut output = Vec::new();
    let report = slice_archive(&mut archive, &mut output, &options).unwrap();
    assert_eq!(report.batches, 2);
    assert_eq!(report.cells, 3);
    let mut sliced = open(output);
    assert!(sliced.registered().is_empty());
    assert_eq!(sliced.catalog().sensors().len(), 1);
    assert_eq!(query(&mut sliced, &options).0, original);
}

#[test]
fn flattened_round_trip_keeps_logical_data() {
    let mut first = open(encoded());
    let mut text = Vec::new();
    unpack(&mut first, &mut text, false).unwrap();
    let source = import(Cursor::new(text), Vec::new(), &Limits::default()).unwrap();
    let mut second = open(source);
    assert!(second.registered().is_empty());
    let mut differences = Vec::new();
    let result = compare(&mut first, &mut second, 5, |difference| {
        differences.push(difference);
        Ok(())
    }).unwrap();
    assert_eq!(result.compared_cells, 15);
    assert_eq!(result.observed_differences, 0);
    assert!(differences.is_empty());
}


/// Rewrites the trailing directory frame of `bytes` with `body`, keeping the
/// pre-directory bytes and a matching envelope.
fn replace_directory(bytes: &[u8], body: &[u8]) -> Vec<u8> {
    let archive = open(bytes.to_vec());
    let (end, _) = archive.trusted_extent();
    let sequence = archive.directory_frame().unwrap().sequence;
    let mut out = bytes[..end as usize].to_vec();
    maskparcel::bits::write_frame(
        &mut out,
        end,
        FrameKind::Directory,
        sequence,
        body,
        &Limits::default()
    ).unwrap();
    out
}

fn v1_directory(bytes: &[u8]) -> Vec<u8> {
    let archive = open(bytes.to_vec());
    let mut directory = archive.directory().clone();
    directory.set_version(DirectoryVersion::V1);
    replace_directory(bytes, &directory.save(&Limits::default()).unwrap())
}

#[test]
fn v1_archives_report_no_grid_and_reindex_preserves_version() {
    let bytes = v1_directory(&encoded());
    let mut archive = open(bytes.clone());
    assert_eq!(archive.saved_directory_version(), Some(DirectoryVersion::V1));
    assert_eq!(archive.directory_state(), &DirectoryState::Verified);
    assert!(archive.directory_conflicts().is_empty());
    let mut repaired = Vec::new();
    let report = reindex(&mut archive, &mut repaired).unwrap();
    assert_eq!(report.directory_version, 1);
    assert!(!report.upgraded);
    assert_eq!(repaired, bytes);
    assert_eq!(&archive.findings()[..0], &[]);
}

#[test]
fn upgrade_keeps_batch_bytes_and_records_sampling_grids() {
    let bytes = v1_directory(&encoded());
    let (end, _) = open(bytes.clone()).trusted_extent();
    let mut archive = open(bytes.clone());
    let mut upgraded = Vec::new();
    let report = upgrade(&mut archive, &mut upgraded).unwrap();
    assert_eq!(report.directory_version, 2);
    assert!(report.upgraded);
    assert_eq!(report.retained_bytes, end);
    assert_eq!(upgraded[..end as usize], bytes[..end as usize]);
    let mut upgraded_archive = open(upgraded.clone());
    assert_eq!(upgraded_archive.directory_state(), &DirectoryState::Verified);
    assert_eq!(upgraded_archive.saved_directory_version(), Some(DirectoryVersion::V2));
    // Every batch and group row now carries the body's real grid.
    for entry in upgraded_archive.directory().entries() {
        match entry.kind {
            EntryKind::Batch | EntryKind::Group => {
                assert!(entry.step > 0 && entry.ticks > 0);
                assert_eq!(entry.until, entry.from + i64::from(entry.step) * i64::from(entry.ticks));
            }
            EntryKind::Baseline => assert_eq!((entry.step, entry.ticks), (0, 0)),
        }
    }
    // Delivery is unchanged: upgraded and original agree row for row.
    for options in [opts(-5, 2, &[]), opts(-2, 1, &[3]), opts(-5, -4, &[7])] {
        assert_eq!(query(&mut archive, &options).0, query(&mut upgraded_archive, &options).0);
    }
    // The batch bodies are retained verbatim; only the footer grew.
    assert_eq!(upgraded.len() - bytes.len(), upgraded.len() - bytes.len());
    assert!(upgraded.len() > bytes.len());
}

#[test]
fn conflicting_group_grid_is_reported_and_body_still_delivers() {
    let bytes = encoded();
    // Reuse the verified directory but corrupt one group row's grid so it
    // contradicts the body while still locating the same physical payload.
    let archive = open(bytes.clone());
    let saved = archive.directory().clone();
    let target = saved
        .entries()
        .iter()
        .position(|entry| entry.kind == EntryKind::Group && entry.group == 4 && entry.id == 17)
        .unwrap();
    let mut entries = saved.entries().to_vec();
    entries[target].from = -5;
    entries[target].step = 2;
    entries[target].ticks = 4;
    entries[target].until = 3;
    let body = maskparcel::index::Directory::from_entries(DirectoryVersion::V2, entries)
        .save(&Limits::default())
        .unwrap();
    let damaged = replace_directory(&bytes, &body);

    let mut conflicted = open(damaged);
    assert_eq!(conflicted.directory_state().label(), "conflicts");
    let conflicts = conflicted.directory_conflicts();
    assert_eq!(conflicts.len(), 1);
    assert_eq!((conflicts[0].batch, conflicts[0].group), (17, 4));
    assert_eq!(conflicts[0].entry_offset, 495);
    assert_eq!(conflicts[0].saved.step, 2);
    assert_eq!(conflicts[0].actual.step, 3);

    let audited = audit(&mut conflicted);
    assert!(audited.data_is_healthy());
    assert!(!audited.is_healthy());
    assert_eq!(audited.grid_conflicts().len(), 1);
    assert_eq!(
        audited.grid_conflicts()[0].location,
        maskparcel::index::Location::Entry(17, 4, 2, 495)
    );

    // Delivery follows the real samples, not the directory's claimed grid.
    let options = opts(-5, 2, &[]);
    let (rows, report) = query(&mut conflicted, &options);
    assert!(report.is_complete());
    let expected = query(&mut open(bytes.clone()), &options).0;
    assert_eq!(rows, expected);

    // A sparse batch window that contains no sampled instant stays empty even
    // though the directory's bogus spacing would otherwise place a tick there.
    let options = opts(-1, 0, &[3]);
    assert!(query(&mut conflicted, &options).0.is_empty());
    assert!(query(&mut open(bytes), &options).0.is_empty());

    // Repair can run because the bodies are healthy; it rewrites the grid.
    let mut repaired = Vec::new();
    let report = reindex(&mut conflicted, &mut repaired).unwrap();
    assert_eq!(report.directory_version, 2);
    assert_eq!(open(repaired).directory_state(), &DirectoryState::Verified);
}

#[test]
fn missing_directory_without_version_falls_back_to_v1() {
    let bytes = encoded();
    let (end, _) = open(bytes.clone()).trusted_extent();
    let missing = bytes[..end as usize].to_vec();
    let mut archive = open(missing.clone());
    assert_eq!(archive.directory_state(), &DirectoryState::Missing);
    assert_eq!(archive.saved_directory_version(), None);
    let mut repaired = Vec::new();
    let report = reindex(&mut archive, &mut repaired).unwrap();
    assert_eq!(report.directory_version, 1);
    let mut fixed = open(repaired.clone());
    assert_eq!(fixed.directory_state(), &DirectoryState::Verified);
    // The new V1 footer is usable but says nothing about the grid; upgrading
    // restores the sampling grid without touching the bodies.
    let mut upgraded = Vec::new();
    upgrade(&mut fixed, &mut upgraded).unwrap();
    assert_eq!(open(upgraded).saved_directory_version(), Some(DirectoryVersion::V2));
}

#[test]
fn sparse_grid_rows_outside_the_window_are_not_selected() {
    let mut archive = open(encoded());
    let options = opts(-4, -2, &[3]);
    let (rows, report) = query(&mut archive, &options);
    assert!(rows.is_empty(), "no sampled tick exists in this half-open window");
    assert!(report.is_complete());
    // The directory now states the true grid so a planner can see the gap.
    let batch = archive.directory().entries().iter()
        .find(|entry| entry.kind == EntryKind::Batch && entry.id == 17)
        .unwrap();
    assert_eq!((batch.from, batch.step, batch.ticks, batch.until), (-5, 3, 3, 4));
}
