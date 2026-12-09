use maskparcel::bits::Limits;
use maskparcel::index::{ import, Archive };
use maskparcel::parcel::Window;
use maskparcel::verify::audit;
use std::io::Cursor;

fn pack(text: &str) -> Vec<u8> {
    import(Cursor::new(text.as_bytes()), Vec::new(), &Limits::default()).unwrap()
}

fn open(bytes: Vec<u8>) -> Archive<Cursor<Vec<u8>>> {
    Archive::open(Cursor::new(bytes), Limits::default()).unwrap()
}

fn codec_of(archive: &Archive<Cursor<Vec<u8>>>, batch: u32, group: u16) -> (String, Option<u32>) {
    let span = archive.batch(batch).unwrap().group(group).unwrap();
    (span.codec.label().to_owned(), span.baseline)
}

// Two width-4 groups give 16-cell masks, whose packed floor is 4 bytes, so a
// single-run delta (3 bytes) can strictly beat every independent encoding.
const CATALOG: &str =
    "sensor 1 a\nsensor 2 b\nsensor 3 c\nsensor 4 d\nsensor 5 e\ngroup 7 1,2,3,4\ngroup 8 5\n";

#[test]
fn auto_picks_a_matching_baseline_only_when_it_is_strictly_smaller() {
    let text = format!(
        "{CATALOG}\
         base 20 7 4 SSSSOOOOSSSSOOOO\n\
         batch 1 0 1 4\n\
         data 7 auto SSSSOOOOSSSSOOOO -\n\
         end\n"
    );
    let mut archive = open(pack(&text));
    assert!(audit(&mut archive).is_healthy());
    // Exact copy of the baseline: zero XOR is one 3-byte run, packed is 4.
    assert_eq!(codec_of(&archive, 1, 7), ("delta-runs".to_owned(), Some(20)));
}

#[test]
fn auto_keeps_independent_codec_when_no_reference_saves_bytes() {
    let text = format!(
        "{CATALOG}\
         base 20 7 4 SSSSOOOOSSSSOOOO\n\
         batch 1 0 1 4\n\
         data 7 auto SOSOSOSOSOSOSOSO -\n\
         end\n"
    );
    let archive = open(pack(&text));
    // The XOR against the baseline is as long as an independent encoding, so
    // packed/runs win the tie and no baseline number is attached.
    let (codec, baseline) = codec_of(&archive, 1, 7);
    assert!(baseline.is_none());
    assert!(codec == "packed" || codec == "runs");
}

#[test]
fn auto_resolves_equal_saving_references_to_the_smallest_id_reproducibly() {
    let text = format!(
        "{CATALOG}\
         base 20 7 4 SSSSOOOOSSSSOOOO\n\
         base 30 7 4 OOOOSSSSOOOOSSSS\n\
         batch 1 0 1 4\n\
         data 7 auto SSSSOOOOSSSSOOOO -\n\
         end\n"
    );
    // XOR vs 20 is all zero (one run); XOR vs 30 is a uniform nonzero value
    // (also one run). Both deltas are 3 bytes, both beat packed (4). The
    // smallest baseline number must win, and repeated packs must be identical.
    let first = pack(&text);
    let second = pack(&text);
    assert_eq!(first, second);
    let archive = open(first);
    assert_eq!(codec_of(&archive, 1, 7), ("delta-runs".to_owned(), Some(20)));
}

#[test]
fn auto_ignores_baselines_with_different_group_width_or_ticks() {
    let text = format!(
        "{CATALOG}\
         base 20 7 4 SSSSOOOOSSSSOOOO\n\
         base 21 7 2 SSSSOOOO\n\
         base 22 8 4 SSSS\n\
         batch 1 0 1 4\n\
         data 7 auto SSSSOOOOSSSSOOOO -\n\
         data 8 auto SSSS -\n\
         end\n"
    );
    let archive = open(pack(&text));
    // Only base 20 has group 7, width 4 and four ticks.
    assert_eq!(codec_of(&archive, 1, 7), ("delta-runs".to_owned(), Some(20)));
    // Group 8's packed mask is one byte; its baseline cannot save anything.
    let (codec, baseline) = codec_of(&archive, 1, 8);
    assert!(baseline.is_none());
    assert!(codec == "packed" || codec == "runs");
}

#[test]
fn explicit_reference_is_honored_and_not_reconsidered_by_auto() {
    let text = format!(
        "{CATALOG}\
         base 20 7 4 SSSSOOOOSSSSOOOO\n\
         base 30 7 4 OOOOSSSSOOOOSSSS\n\
         batch 1 0 1 4\n\
         data 7 ref:30 SSSSOOOOSSSSOOOO -\n\
         end\n"
    );
    let mut archive = open(pack(&text));
    assert!(audit(&mut archive).is_healthy());
    // Auto would choose 20; the explicit ref:30 must survive verbatim.
    assert_eq!(codec_of(&archive, 1, 7), ("delta-runs".to_owned(), Some(30)));
}

#[test]
fn explicit_reference_still_rejects_unknown_or_mismatched_baselines() {
    let missing = format!(
        "{CATALOG}\
         batch 1 0 1 1\n\
         data 8 ref:99 O -\n\
         end\n"
    );
    assert!(import(Cursor::new(missing.as_bytes()), Vec::new(), &Limits::default()).is_err());

    let mismatched = format!(
        "{CATALOG}\
         base 20 7 4 SSSSOOOOSSSSOOOO\n\
         batch 1 0 1 2\n\
         data 7 ref:20 SOSOSOSO -\n\
         end\n"
    );
    assert!(
        import(Cursor::new(mismatched.as_bytes()), Vec::new(), &Limits::default()).is_err()
    );
}

#[test]
fn written_batch_reads_back_with_its_original_grid_and_values() {
    let text = format!(
        "{CATALOG}\
         base 20 7 4 SSSSOOOOSSSSOOOO\n\
         batch 17 -5 3 4\n\
         data 7 auto PPSSOOOOSSSSOOOO 11,22\n\
         end\n"
    );
    let mut archive = open(pack(&text));
    assert!(audit(&mut archive).is_healthy());
    let batch = archive.batch(17).unwrap();
    // The time grid survives the write/readback contract exactly.
    assert_eq!(batch.header.grid.start(), -5);
    assert_eq!(batch.header.grid.step(), 3);
    assert_eq!(batch.header.grid.ticks(), 4);
    assert_eq!(batch.header.grid.end(), 7);
    let decoded = archive.decode(17, 7).unwrap();
    assert_eq!(decoded.mask.text(), "PPSSOOOOSSSSOOOO");
    assert_eq!(decoded.values, vec![11, 22]);
    // And the rows materialize on the original discrete tick times.
    let options = maskparcel::index::QueryOptions {
        window: Window::new(-100, 100).unwrap(),
        sensors: maskparcel::index::Selection::All,
        only_present: true,
        row_limit: 1_000_000,
    };
    let mut rows = Vec::new();
    let report = archive
        .query(&options, |row| {
            rows.push((row.time, row.value));
            Ok(())
        })
        .unwrap();
    assert!(report.is_complete());
    assert_eq!(rows, vec![(-5, Some(11)), (-5, Some(22))]);
}

#[test]
fn auto_selection_inside_a_larger_batch_leaves_other_groups_correct() {
    let text = format!(
        "{CATALOG}\
         base 20 7 4 SSSSOOOOSSSSOOOO\n\
         batch 1 0 1 4\n\
         data 7 auto SSSSOOOOSSSSOOOO -\n\
         data 8 raw SSSS -\n\
         end\n"
    );
    let mut archive = open(pack(&text));
    assert!(audit(&mut archive).is_healthy());
    assert_eq!(codec_of(&archive, 1, 7), ("delta-runs".to_owned(), Some(20)));
    assert_eq!(codec_of(&archive, 1, 8), ("packed".to_owned(), None));
}
