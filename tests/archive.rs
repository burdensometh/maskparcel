use maskparcel::bits::{ checksum, Code, Limits };
use maskparcel::index::{ import, Archive, DirectoryState, QueryOptions, Row, Selection };
use maskparcel::mask::{ decode, Codec, Quality };
use maskparcel::parcel::Window;
use maskparcel::verify::{ audit, compare, reindex, slice_archive, unpack };
use std::io::Cursor;

const INPUT: &[u8] = include_bytes!("../samples/round.txt");

const PERIODIC: &[u8] = b"\
sensor 7 temp
sensor 3 pressure
sensor 19 rotation
group 4 7,3
group 9 19
base 50 4 1 PSPDPPSS 4 1
batch 17 100 5 6
data 4 ref:50 PDPPSSPSPDPP 10,11,12,13,14,15,16
data 9 rle POPOPO 99,98,97
end
batch 18 130 5 2
data 9 raw SP 88
data 4 ref:50 PDPP 10,11,12
end
";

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

#[test]
fn periodic_baseline_aligns_each_batch_to_its_first_sample() {
    let mut archive = open(import(Cursor::new(PERIODIC), Vec::new(), &Limits::default()).unwrap());
    assert_eq!(archive.directory_state(), &DirectoryState::Verified);
    let record = archive.registered()[0];
    // The common header tick field stays as declared in the text; the period
    // and phase travel in the extra periodic words.
    assert_eq!(record.identity.geometry.ticks, 1);
    let cycle = record.identity.cycle.expect("baseline carries a period and phase");
    assert_eq!((cycle.period, cycle.phase), (4, 1));

    let inspected = audit(&mut archive);
    assert!(inspected.is_healthy());
    assert_eq!(inspected.stats.healthy_groups, 4);
    assert_eq!(inspected.stats.blocked_groups, 0);

    // Batch 17 begins mid-period: its first tick uses stored row (0+1)%4 = 1
    // (PD), and the six ticks wrap the period without covering a whole one.
    let group17 = archive.decode(17, 4).unwrap();
    assert_eq!(group17.mask.text(), "PDPPSSPSPDPP");
    // Batch 18 starts independently at its own first sample with the same
    // phase, so the first two rows repeat PD PP rather than continuing 17.
    let group18 = archive.decode(18, 4).unwrap();
    assert_eq!(group18.mask.text(), "PDPP");
}

#[test]
fn periodic_baseline_survives_text_round_trip() {
    let first_bytes = import(Cursor::new(PERIODIC), Vec::new(), &Limits::default()).unwrap();
    let mut first = open(first_bytes.clone());
    let mut text = Vec::new();
    unpack(&mut first, &mut text, true).unwrap();
    let text = String::from_utf8(text).unwrap();
    assert!(text.contains("base 50 4 1 PSPDPPSS 4 1"), "period and phase must be emitted: {text}");
    let second_bytes = import(Cursor::new(text.as_bytes()), Vec::new(), &Limits::default()).unwrap();
    let mut second = open(second_bytes);
    let report = compare(&mut first, &mut second, 10, |_| Ok(())).unwrap();
    assert_eq!(report.observed_differences, 0);
}

#[test]
fn corrupt_periodic_baseline_blocks_its_groups_only() {
    let mut bytes = import(Cursor::new(PERIODIC), Vec::new(), &Limits::default()).unwrap();
    let baseline = open(bytes.clone()).registered()[0];
    // Flip a byte inside the packed mask, past the 24-byte periodic header.
    let target = (baseline.frame.body() as usize) + 24 + 1;
    bytes[target] ^= 0xff;
    let mut archive = open(bytes);

    let inspected = audit(&mut archive);
    assert_eq!(inspected.stats.healthy_groups, 2);
    assert_eq!(inspected.stats.blocked_groups, 2);
    assert_eq!(inspected.stats.rejected_groups, 0);

    // Independent group 9 stays readable across both batches.
    let (rows, report) = query(&mut archive, &opts(95, 145, &[19]));
    assert_eq!(rows.len(), 8);
    assert!(report.findings.is_empty());

    // Referencing groups are blocked while independent rows still emit.
    let (rows, report) = query(&mut archive, &opts(95, 145, &[]));
    assert_eq!(rows.len(), 8);
    assert_eq!(report.findings.len(), 2);
    for finding in &report.findings {
        match finding.location {
            maskparcel::index::Location::Group(batch, group, Some(50)) => {
                assert_eq!(group, 4);
                assert!(batch == 17 || batch == 18);
            }
            other => panic!("unexpected finding location {other:?}"),
        }
    }
}

#[test]
fn invalid_phase_and_geometry_mismatch_are_rejected() {
    let bad_phase = PERIODIC
        .iter()
        .copied()
        .chain(b"# ignored\n".iter().copied())
        .collect::<Vec<u8>>();
    let bad_phase = String::from_utf8(bad_phase).unwrap().replace("PSPDPPSS 4 1", "PSPDPPSS 4 4");
    let fault = import(Cursor::new(bad_phase), Vec::new(), &Limits::default()).unwrap_err();
    assert_eq!(fault.code, Code::Layout);
    assert!(fault.detail.contains("phase"));

    // A periodic baseline for group 4 cannot back a group 9 consumer.
    let bad_group = String::from_utf8(PERIODIC.to_vec())
        .unwrap()
        .replace("data 9 rle POPOPO 99,98,97", "data 9 ref:50 POPOPO 99,98,97");
    let fault = import(Cursor::new(bad_group), Vec::new(), &Limits::default()).unwrap_err();
    assert_eq!(fault.code, Code::Reference);
}

#[test]
fn fixed_length_baseline_remains_the_legacy_format() {
    // The original sample uses equal-length baselines; its frame payload must
    // keep the 16-byte header and therefore stay byte-for-byte reproducible.
    let bytes = encoded();
    let archive = open(bytes.clone());
    let record = archive.registered()[0];
    assert!(record.identity.cycle.is_none());
    assert_eq!(record.frame.bytes, 16 + (6usize).div_ceil(4));

    let mut text = Vec::new();
    unpack(&mut open(bytes.clone()), &mut text, true).unwrap();
    let text = String::from_utf8(text).unwrap();
    assert!(text.contains("base 50 4 3 PSDPOD\n"), "legacy base keeps four fields: {text}");
    assert_eq!(import(Cursor::new(text), Vec::new(), &Limits::default()).unwrap(), bytes);
}
