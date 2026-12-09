use maskparcel::bits::{ checksum, Code, Limits };
use maskparcel::index::{ import, Archive, DirectoryState, QueryOptions, Row, Selection };
use maskparcel::mask::{ decode, Codec, Quality };
use maskparcel::parcel::Window;
use maskparcel::verify::{ append, audit, compare, reindex, slice_archive, unpack };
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

const EXTENSION: &[u8] = b"base 60 4 2 OOOD
batch 19 1 3 2
data 4 auto SDSP 5
data 9 raw PP 9,10
end
batch 20 7 1 2
data 4 ref:60 DPOP 7,8
data 9 rle SP 11
end
";

fn appended(bytes: &[u8], text: &[u8]) -> Result<Vec<u8>, maskparcel::bits::Fault> {
    let limits = Limits::default();
    let mut source = open(bytes.to_vec());
    let mut output = Vec::new();
    append(&mut source, Cursor::new(text), &mut output, &limits).map(|_| output)
}

#[test]
fn append_preserves_prefix_bytes_and_frame_numbers() {
    let original = encoded();
    let mut source = open(original.clone());
    let mut output = Vec::new();
    let report = append(&mut source, Cursor::new(EXTENSION), &mut output, &Limits::default()).unwrap();
    let cut = original.len() - source.directory_frame().unwrap().bytes - 24;
    assert_eq!(report.retained_bytes as usize, cut);
    assert_eq!(output[..cut], original[..cut]);
    assert_eq!(report.appended_batches, 2);
    assert_eq!(report.appended_baselines, 1);

    let mut combined = open(output.clone());
    assert_eq!(combined.directory_state(), &DirectoryState::Verified);
    assert!(audit(&mut combined).is_healthy());
    assert_eq!(combined.batches().count(), 4);
    // The every-frame sequence keeps advancing from the retained prefix.
    let offsets: Vec<_> = combined
        .directory()
        .entries()
        .iter()
        .map(|entry| entry.location)
        .collect();
    let original_offsets: Vec<_> = open(original.clone())
        .directory()
        .entries()
        .iter()
        .map(|entry| entry.location)
        .collect();
    assert!(original_offsets.iter().all(|offset| offsets.contains(offset)));
}

#[test]
fn append_keeps_old_rows_and_exposes_new_batches() {
    let original = encoded();
    let extended = appended(&original, EXTENSION).unwrap();
    let mut old = open(original.clone());
    let mut new = open(extended);
    let (before, _) = query(&mut old, &opts(-5, -1, &[]));
    let (after, _) = query(&mut new, &opts(-5, -1, &[]));
    assert_eq!(after, before);

    let (rows, report) = query(&mut new, &opts(0, 9, &[]));
    assert!(report.is_complete());
    // Batch 19 spans ticks 1, 4 and batch 20 spans 7, 8. The window [0, 9)
    // also includes the tail of the older batches, hence the count.
    assert_eq!(rows.iter().filter(|row| row.batch == 19 || row.batch == 20).count(), 12);
    assert_eq!(
        rows.iter().filter(|row| row.batch == 20 && row.sensor == 3 && row.quality == Quality::Present)
            .map(|row| row.value)
            .collect::<Vec<_>>(),
        vec![Some(7), Some(8)]
    );
    // The new delta group resolves the baseline declared in the same input.
    assert!(rows.iter().any(|row| row.batch == 20 && row.group == 4 && row.sensor == 7 && row.quality == Quality::Dropped));
    assert!(audit(&mut new).is_healthy());
}

#[test]
fn append_reuses_baselines_from_an_earlier_run() {
    let original = encoded();
    let first = appended(&original, b"batch 30 10 1 1\ndata 4 auto PP 1,2\ndata 9 raw P 3\nend\n").unwrap();
    let second = appended(
        &first,
        b"batch 31 12 2 1\ndata 4 auto PP 1,2\ndata 9 raw P 5\nend\n"
    ).unwrap();
    let mut extended = open(second);
    assert!(audit(&mut extended).is_healthy());
    assert_eq!(extended.decode(31, 4).unwrap().values, vec![1, 2]);
}

#[test]
fn append_without_catalog_declarations_uses_the_archived_one() {
    let original = encoded();
    let extended = appended(&original, b"batch 19 1 1 1\ndata 4 raw PP 1,2\ndata 9 rle P 3\nend\n").unwrap();
    let mut archive = open(extended);
    assert_eq!(archive.catalog().sensors().len(), 3);
    assert_eq!(archive.decode(19, 4).unwrap().values, vec![1, 2]);
}

#[test]
fn append_failures_report_an_error_instead_of_a_partial_archive() {
    let cases: &[&[u8]] = &[
        b"batch 17 1 1 1\ndata 4 raw PP 1,2\nend\n",
        b"batch 19 1 1 1\ndata 4 ref:99 PP 1,2\nend\n",
        b"batch 19 1 1 1\ndata 4 raw PP 1,2\n",
        b"batch 19 1 1 2\ndata 4 ref:50 PPPP 1,2,3,4\nend\n",
        b"base 50 4 3 PSDPOD\nbatch 19 1 1 1\ndata 4 raw PP 1,2\nend\n",
        b"sensor 7 other\ngroup 4 7\nbatch 19 1 1 1\ndata 4 raw PP 1,2\nend\n",
        b"batch 19 1 1 1\ndata 4 raw PP 1,2\nend\nbatch 19 5 1 1\ndata 4 raw PP 3,4\nend\n",
        b"batch 19 5 1 1\ndata 4 ref:61 PP 3,4\nend\nbase 61 4 1 PPD\n",
    ];
    for text in cases {
        let limits = Limits::default();
        let mut source = open(encoded());
        let mut output = Vec::new();
        let error = append(&mut source, Cursor::new(*text), &mut output, &limits).unwrap_err();
        assert!(
            matches!(error.code, Code::Duplicate | Code::Reference | Code::Input),
            "unexpected error {error} for {:?}",
            text
        );
    }
}

#[test]
fn append_replacement_is_atomic_on_failure() {
    use maskparcel::verify::atomic_output;
    use std::fs;
    use std::path::PathBuf;

    let original = encoded();
    let mut root: PathBuf = std::env::temp_dir();
    let nonce = std::process::id() as u64 + std::time::SystemTime
        ::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos() as u64;
    root.push(format!("maskparcel-append-{nonce}"));
    fs::create_dir_all(&root).unwrap();
    let path = root.join("round.mpa");
    fs::write(&path, &original).unwrap();

    let result = atomic_output(&path, |writer| {
        let mut source = open(fs::read(&path).unwrap());
        // Valid new batch followed by a broken one: the staging writer must
        // be discarded before it ever replaces the target.
        let text = b"batch 19 1 1 1\ndata 4 raw PP 1,2\nend\nbatch 20 5 2 1\ndata 4 raw PP 3,4\n";
        append(&mut source, Cursor::new(text), writer, &Limits::default()).map(|_| ())
    });
    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(
        fs::read_dir(&root)
            .unwrap()
            .all(|entry| entry.unwrap().file_name().to_string_lossy().ends_with(".mpa"))
    );
    fs::remove_dir_all(&root).unwrap();
}
