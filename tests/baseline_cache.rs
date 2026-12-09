use maskparcel::bits::Limits;
use maskparcel::index::{ import, Archive, Location, QueryOptions, Selection };
use maskparcel::parcel::Window;
use std::io::{ Cursor, Read, Seek, SeekFrom };

/// One group of two sensors, one baseline with four ticks, and three batches
/// whose delta group all reference the same baseline 7. Masks share the
/// baseline's D/O positions so each present cell has one value.
const SHARED: &str = "\
sensor 1 a
sensor 2 b
group 5 1,2
base 7 5 4 PPSDPPOD
batch 10 0 1 4
data 5 ref:7 PPSDPPOD 1,2,5,6
end
batch 11 10 1 4
data 5 ref:7 SSSDPPOD -9,-8
end
batch 12 20 1 4
data 5 ref:7 PPSDPOOD 10,20,30
end
";

fn import_text(text: &str, limits: &Limits) -> Vec<u8> {
    import(Cursor::new(text), Vec::new(), limits).unwrap()
}

fn open(bytes: Vec<u8>, limits: Limits) -> Archive<Cursor<Vec<u8>>> {
    Archive::open(Cursor::new(bytes), limits).unwrap()
}

fn full_window() -> QueryOptions {
    QueryOptions {
        window: Window::new(0, 100).unwrap(),
        sensors: Selection::All,
        only_present: false,
        row_limit: 1_000_000,
    }
}

#[test]
fn shared_baseline_is_verified_once_and_reused_across_batches() {
    let bytes = import_text(SHARED, &Limits::default());
    let mut archive = open(bytes, Limits::default());
    assert_eq!(archive.verified_baselines(), 0);

    let report = archive.query(&full_window(), |_| Ok(())).unwrap();
    assert!(report.is_complete(), "{:?}", report.findings);

    // Three delta groups across three batches, but only one distinct baseline.
    assert_eq!(archive.verified_baselines(), 1);
    assert!(archive.baseline_is_cached(7));
    assert_eq!(report.baselines_verified, 1);
    // Baseline geometry is group width 2 times 4 ticks.
    assert_eq!(report.baseline_cells, 8);
    // Each of the three groups still pays for its own 8-cell decode.
    assert_eq!(report.work_cells, 8 + 3 * 8);
    assert_eq!(report.examined_groups, 3);
    assert_eq!(report.decoded_groups, 3);

    // A second query on the same opened archive reuses the verified baseline:
    // no additional baseline verification and no baseline budget charge.
    let again = archive.query(&full_window(), |_| Ok(())).unwrap();
    assert!(again.is_complete());
    assert_eq!(archive.verified_baselines(), 1);
    assert_eq!(again.baselines_verified, 0);
    assert_eq!(again.baseline_cells, 0);
    assert_eq!(again.work_cells, 3 * 8);
}

#[test]
fn baseline_cells_count_against_first_query_budget() {
    // Tight budget: baseline (8) + one group (8) = 16 cells, leaving no room
    // for the second group. The baseline charge must be included, otherwise the
    // budget would be miscalculated.
    let limits = Limits { work_cells: 16, ..Limits::default() };
    let bytes = import_text(SHARED, &limits);
    let mut archive = open(bytes, limits);
    let report = archive.query(&full_window(), |_| Ok(())).unwrap();

    assert_eq!(report.baselines_verified, 1);
    assert_eq!(report.baseline_cells, 8);
    assert_eq!(report.decoded_groups, 1);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].fault.code, maskparcel::bits::Code::Limit);

    // After the first query the baseline is cached, so a fresh query with the
    // same budget can now decode two groups before hitting the ceiling.
    let second = archive.query(&full_window(), |_| Ok(())).unwrap();
    assert_eq!(second.baselines_verified, 0);
    assert_eq!(second.baseline_cells, 0);
    assert_eq!(second.decoded_groups, 2);
    assert_eq!(second.findings.len(), 1);
}

#[test]
fn reopening_the_same_archive_starts_without_cached_baselines() {
    let bytes = import_text(SHARED, &Limits::default());

    let mut first = open(bytes.clone(), Limits::default());
    first.query(&full_window(), |_| Ok(())).unwrap();
    assert_eq!(first.verified_baselines(), 1);

    // A separately opened archive (same bytes on disk) must re-verify from
    // scratch: nothing leaks between opened archives.
    let mut second = open(bytes, Limits::default());
    assert_eq!(second.verified_baselines(), 0);
    let report = second.query(&full_window(), |_| Ok(())).unwrap();
    assert_eq!(report.baselines_verified, 1);
    assert_eq!(report.baseline_cells, 8);
    assert_eq!(second.verified_baselines(), 1);
}

#[test]
fn damaged_baseline_is_never_cached_and_keeps_failing() {
    let bytes = import_text(SHARED, &Limits::default());
    let healthy = open(bytes.clone(), Limits::default());
    let baseline_frame = healthy.registered()[0].frame;
    drop(healthy);

    let mut damaged_bytes = bytes;
    // Flip a quality-symbol byte inside the baseline payload (after the 16-byte
    // identity header), breaking its frame checksum.
    damaged_bytes[(baseline_frame.body() as usize) + 16] ^= 0x01;
    let mut archive = open(damaged_bytes, Limits::default());

    // Every consumer fails because the baseline cannot be verified.
    let report = archive.query(&full_window(), |_| Ok(())).unwrap();
    assert_eq!(report.decoded_groups, 0);
    assert_eq!(report.findings.len(), 3);
    for finding in &report.findings {
        match finding.location {
            Location::Group(_, _, Some(7)) => {}
            other => panic!("unexpected finding location {other:?}"),
        }
    }
    // The failed verification must not be cached: a later attempt re-reads the
    // frame and fails again rather than serving a stale healthy result.
    assert!(!archive.baseline_is_cached(7));
    assert_eq!(archive.verified_baselines(), 0);
    let retry = archive.query(&full_window(), |_| Ok(())).unwrap();
    assert_eq!(retry.findings.len(), 3);
    assert!(!archive.baseline_is_cached(7));
}

#[test]
fn one_bad_group_payload_does_not_poison_the_shared_baseline() {
    let bytes = import_text(SHARED, &Limits::default());
    let healthy = open(bytes.clone(), Limits::default());
    let batch = healthy.batch(11).unwrap();
    let span = batch.group(5).unwrap();
    let target = (batch.frame.body() as usize) + span.relative;
    drop(healthy);

    let mut damaged_bytes = bytes;
    damaged_bytes[target] ^= 0x01;
    let mut archive = open(damaged_bytes, Limits::default());

    let report = archive.query(&full_window(), |_| Ok(())).unwrap();
    // The baseline itself verifies once and is cached.
    assert_eq!(archive.verified_baselines(), 1);
    assert!(archive.baseline_is_cached(7));
    // Two healthy groups still decode; only the corrupted batch 11 group fails.
    assert_eq!(report.decoded_groups, 2);
    assert_eq!(report.findings.len(), 1);
    assert_eq!(report.findings[0].location, Location::Group(11, 5, Some(7)));
    assert_eq!(report.findings[0].fault.code, maskparcel::bits::Code::Checksum);

    // The healthy batches remain readable through the reused baseline.
    let mut rows = 0;
    let second = archive
        .query(&full_window(), |_| {
            rows += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(second.baselines_verified, 0);
    assert_eq!(second.decoded_groups, 2);
    assert_eq!(second.findings.len(), 1);
    assert!(rows > 0);
}

/// Wraps the archive bytes and counts how many bytes are read from the
/// underlying storage inside the baseline frame's byte range, proving baseline
/// reads do not grow with the number of referencing batches.
struct CountingCursor {
    inner: Cursor<Vec<u8>>,
    baseline_span: std::ops::Range<u64>,
    baseline_bytes: u64,
}

impl Read for CountingCursor {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let position = self.inner.stream_position()?;
        let count = self.inner.read(buf)?;
        let end = position + count as u64;
        let overlap = end.min(self.baseline_span.end).saturating_sub(
            position.max(self.baseline_span.start)
        );
        self.baseline_bytes += overlap;
        Ok(count)
    }
}

impl Seek for CountingCursor {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[test]
fn baseline_frame_bytes_are_read_from_disk_only_once() {
    let bytes = import_text(SHARED, &Limits::default());
    let baseline_span = {
        let probe = open(bytes.clone(), Limits::default());
        let frame = probe.registered()[0].frame;
        frame.offset..frame.next()
    };

    let reader = CountingCursor {
        inner: Cursor::new(bytes),
        baseline_span: baseline_span.clone(),
        baseline_bytes: 0,
    };
    let frame_length = baseline_span.end - baseline_span.start;
    let mut archive = Archive::open(reader, Limits::default()).unwrap();

    archive.query(&full_window(), |_| Ok(())).unwrap();
    let first_pass = archive.input_ref().baseline_bytes;
    assert!(
        first_pass >= frame_length,
        "first query must read the whole baseline frame, saw {first_pass} of {frame_length}"
    );

    // Rerun the same query on the same opened archive, then a third time.
    archive.query(&full_window(), |_| Ok(())).unwrap();
    let second_pass = archive.input_ref().baseline_bytes;
    archive.query(&full_window(), |_| Ok(())).unwrap();
    let third_pass = archive.input_ref().baseline_bytes;

    // After the first verification every later consumer reuses the cached mask
    // and touches none of the baseline frame's bytes. Baseline read volume is
    // therefore independent of the number of referencing batches or queries.
    assert_eq!(second_pass, first_pass);
    assert_eq!(third_pass, first_pass);
}
