use maskparcel::bits::{ checksum, Code, Limits };
use maskparcel::index::{ import, Archive, DirectoryState, QueryOptions, Row, Selection };
use maskparcel::mask::{ decode, Codec, Quality };
use maskparcel::parcel::Window;
use maskparcel::verify::{ audit, compare, reindex, slice_archive, unpack };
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
