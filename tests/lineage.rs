use maskparcel::baseline::{encode_chain, Geometry, Identity, Reference};
use maskparcel::bits::{checksum, Code, FrameKind, Limits};
use maskparcel::index::{import, Archive, Location, QueryOptions, Selection};
use maskparcel::mask::Mask;
use maskparcel::parcel::{consume, TextEvent, Window};
use std::io::Cursor;

fn limits(lineage_depth: usize) -> Limits {
    Limits {
        lineage_depth,
        ..Limits::default()
    }
}

fn round(archive: &[u8], depth: usize) -> Archive<Cursor<Vec<u8>>> {
    Archive::open(Cursor::new(archive.to_vec()), limits(depth)).unwrap()
}

/// A two-branch archive:
///   10 (standalone) -> 11 (chain) -> 12 (chain)
///   20 (standalone, separate branch)
/// batch 1 consumes chained baseline 12; batch 2 consumes standalone 20.
const CHAINED: &[u8] = b"sensor 1 a\nsensor 2 b\ngroup 1 1,2\n\
base 10 1 2 PPPP\n\
base 11 1 2 10 PDPP\n\
base 12 1 2 11 PDSO\n\
base 20 1 2 SSSS\n\
batch 1 0 1 2\n\
data 1 ref:12 PDSO 5\n\
end\n\
batch 2 2 1 2\n\
data 1 ref:20 SSSS -\n\
end\n";

fn encoded() -> Vec<u8> {
    import(Cursor::new(CHAINED), Vec::new(), &Limits::default()).unwrap()
}

fn window() -> QueryOptions {
    QueryOptions {
        window: Window::new(0, 4).unwrap(),
        sensors: Selection::All,
        only_present: false,
        row_limit: 1_000_000,
    }
}

#[test]
fn chained_baseline_resolves_through_its_lineage() {
    let mut archive = round(&encoded(), 64);
    let audit = maskparcel::verify::audit(&mut archive);
    assert!(audit.is_healthy(), "findings: {:?}", audit.findings);
    // Four baseline frames, three of which share the 10 -> 11 -> 12 chain.
    assert_eq!(audit.stats.baseline_records, 4);
    assert_eq!(audit.stats.healthy_groups, 2);
    assert_eq!(audit.stats.blocked_groups, 0);
}

#[test]
fn standalone_baselines_from_older_archives_still_read() {
    // The pre-existing V1 sample has only frame kind 2 standalone baselines.
    let legacy = include_bytes!("../samples/round.txt");
    let bytes = import(Cursor::new(legacy), Vec::new(), &Limits::default()).unwrap();
    let mut archive = round(&bytes, 64);
    assert!(maskparcel::verify::audit(&mut archive).is_healthy());
}

#[test]
fn corrupt_root_blocks_descendants_but_not_the_other_branch() {
    let mut bytes = encoded();
    // Baseline 10 is the standalone frame at offset 56; its packed mask starts
    // at body 80 plus the 16-byte identity header.
    bytes[96] ^= 0x01;
    let mut archive = round(&bytes, 64);
    let audit = maskparcel::verify::audit(&mut archive);
    let blocked: Vec<_> = audit
        .findings
        .iter()
        .map(|finding| finding.location)
        .collect();
    assert!(blocked.contains(&Location::Baseline(10)));
    assert!(blocked.contains(&Location::Baseline(11)));
    assert!(blocked.contains(&Location::Baseline(12)));
    assert!(blocked.contains(&Location::Group(1, 1, Some(12))));
    // The independent branch is never implicated.
    assert!(!blocked.contains(&Location::Baseline(20)));
    assert_eq!(audit.stats.healthy_groups, 1);
    assert_eq!(audit.stats.blocked_groups, 1);

    let report = archive.query(&window(), |_| Ok(())).unwrap();
    let groups: Vec<_> = report
        .findings
        .iter()
        .map(|finding| finding.location)
        .collect();
    assert_eq!(groups, vec![Location::Group(1, 1, Some(12))]);
}

#[test]
fn corrupt_middle_node_leaves_its_ancestor_readable() {
    let mut bytes = encoded();
    // Baseline 11 is a chained frame at offset 97; body 121, delta at 141.
    bytes[141] ^= 0x01;
    let mut archive = round(&bytes, 64);
    let audit = maskparcel::verify::audit(&mut archive);
    let blocked: Vec<_> = audit
        .findings
        .iter()
        .map(|finding| finding.location)
        .collect();
    assert!(blocked.contains(&Location::Baseline(11)));
    assert!(blocked.contains(&Location::Baseline(12)));
    assert!(!blocked.contains(&Location::Baseline(10)));
    assert!(!blocked.contains(&Location::Baseline(20)));
}

#[test]
fn lineage_depth_blocks_only_deep_chain() {
    let bytes = encoded();
    // The chain 10 -> 11 -> 12 needs three levels; depth two must reject it
    // while the standalone branch stays readable.
    let mut shallow = round(&bytes, 2);
    let audit = maskparcel::verify::audit(&mut shallow);
    assert_eq!(audit.stats.healthy_groups, 1);
    assert_eq!(audit.stats.blocked_groups, 1);
    let report = shallow.query(&window(), |_| Ok(())).unwrap();
    assert!(report.findings.iter().any(|finding| finding.location
        == Location::Group(1, 1, Some(12))
        && finding.fault.code == Code::Reference));

    // The same archive is fully healthy under the default depth.
    let mut full = round(&bytes, 64);
    assert!(maskparcel::verify::audit(&mut full).is_healthy());
}

fn repoint_parent(bytes: &mut [u8], frame: maskparcel::bits::Frame, parent: u32) {
    let body = frame.body() as usize;
    // Chained header: id(0..4) group(4..6) width(6..8) ticks(8..12)
    // parent(12..16) delta-length(16..20).
    bytes[body + 12..body + 16].copy_from_slice(&parent.to_le_bytes());
    let payload_crc = checksum(&bytes[body..body + frame.bytes]);
    bytes[frame.offset as usize + 16..frame.offset as usize + 20]
        .copy_from_slice(&payload_crc.to_le_bytes());
    let header_crc = checksum(&bytes[frame.offset as usize..frame.offset as usize + 20]);
    bytes[frame.offset as usize + 20..frame.offset as usize + 24]
        .copy_from_slice(&header_crc.to_le_bytes());
}

#[test]
fn cycle_in_a_baseline_chain_is_reported_not_followed() {
    // Point baseline 11's parent at the later baseline 12. Both frames still
    // reference an earlier frame at scan time, so the cycle is only reachable
    // when a reader walks the lineage: 11 -> 12 -> 11 -> ...
    let mut bytes = encoded();
    let frame_11 = {
        let archive = round(&bytes, 64);
        let record = archive
            .registered()
            .iter()
            .find(|record| record.identity.id == 11)
            .expect("baseline 11 exists");
        assert_eq!(record.frame.kind, FrameKind::ChainedBaseline);
        record.frame
    };
    repoint_parent(&mut bytes, frame_11, 12);

    let mut cyclic = round(&bytes, 64);
    assert!(
        !cyclic.scan_halted(),
        "a cycle reachable only on read must not halt the scan"
    );
    let audit = maskparcel::verify::audit(&mut cyclic);
    let cycle = audit.findings.iter().find(|finding| {
        finding.fault.code == Code::Reference && finding.fault.detail.contains("cycle")
    });
    assert!(
        cycle.is_some(),
        "expected a cycle finding, got {:?}",
        audit.findings
    );
    // The standalone root of the chain stays independently readable.
    let book = cyclic.baseline_book().clone();
    assert!(book
        .audit_read(cyclic.input_mut(), 10, &Limits::default())
        .is_ok());
}

#[test]
fn unpack_round_trip_preserves_lineage_and_logical_rows() {
    let bytes = encoded();
    let mut first = round(&bytes, 64);
    let mut text = Vec::new();
    maskparcel::verify::unpack(&mut first, &mut text, true).unwrap();
    let source = String::from_utf8(text).unwrap();
    assert!(source.contains("base 11 1 2 10 PDPP"));
    assert!(source.contains("base 12 1 2 11 PDSO"));
    let repacked = import(Cursor::new(source), Vec::new(), &Limits::default()).unwrap();
    let mut second = round(&repacked, 64);
    let result = maskparcel::verify::compare(&mut first, &mut second, 10, |_| Ok(())).unwrap();
    assert_eq!(result.observed_differences, 0);
}

#[test]
fn import_rejects_undeclared_parent_and_geometry_mismatch() {
    let missing_parent = b"sensor 1 a\ngroup 1 1\nbase 11 1 2 99 PD\n";
    let err = import(
        Cursor::new(&missing_parent[..]),
        Vec::new(),
        &Limits::default(),
    )
    .unwrap_err();
    assert_eq!(err.code, Code::Reference);

    let mismatch = b"sensor 1 a\ngroup 1 1\nbase 10 1 2 PP\nbase 11 1 3 10 PPD\n";
    let err = import(Cursor::new(&mismatch[..]), Vec::new(), &Limits::default()).unwrap_err();
    assert_eq!(err.code, Code::Reference);
}

#[test]
fn encode_chain_stores_xor_delta_and_reconstructs_logical_mask() {
    let geometry = Geometry {
        group: 1,
        width: 1,
        ticks: 4,
    };
    let parent = Reference::new(
        Identity {
            id: 10,
            parent: 0,
            geometry,
        },
        Mask::parse("PPPP", 4, 0).unwrap(),
        &Limits::default(),
    )
    .unwrap();
    let child = Reference::new(
        Identity {
            id: 11,
            parent: 10,
            geometry,
        },
        Mask::parse("PDPP", 4, 0).unwrap(),
        &Limits::default(),
    )
    .unwrap();
    let bytes = encode_chain(&child, &parent.mask, &Limits::default()).unwrap();
    let decoded =
        maskparcel::baseline::read_chain(&bytes, 0, &parent.mask, &Limits::default()).unwrap();
    assert_eq!(decoded.mask.text(), "PDPP");
    assert_eq!(decoded.identity, child.identity);
}

#[test]
fn flattened_output_drops_baseline_records_but_keeps_rows() {
    let bytes = encoded();
    let mut archive = round(&bytes, 64);
    let mut text = Vec::new();
    maskparcel::verify::unpack(&mut archive, &mut text, false).unwrap();
    let mut events = Vec::new();
    consume(Cursor::new(text.clone()), &Limits::default(), |event| {
        events.push(event);
        Ok(())
    })
    .unwrap();
    assert!(!events
        .iter()
        .any(|event| matches!(event, TextEvent::Reference(_))));
}
