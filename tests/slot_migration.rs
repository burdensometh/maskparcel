use maskparcel::bits::Limits;
use maskparcel::index::{ import, Archive, QueryOptions, Row, Selection };
use maskparcel::mask::{ Codec, Quality };
use maskparcel::parcel::Window;
use maskparcel::verify::{ audit, compare, migrate_archive, SlotOrder };
use std::io::Cursor;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{ AtomicU64, Ordering };

const INPUT: &[u8] = include_bytes!("../samples/round.txt");

static UNIQUE: AtomicU64 = AtomicU64::new(0);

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

fn all_rows(archive: &mut Archive<Cursor<Vec<u8>>>, options: &QueryOptions) -> Vec<Row> {
    let mut rows = Vec::new();
    let report = archive
        .query(options, |row| {
            rows.push(row);
            Ok(())
        })
        .unwrap();
    assert!(report.is_complete(), "query findings: {:?}", report.findings);
    rows
}

/// Rows identified by sensor number, independent of the slot iteration order.
fn by_sensor(rows: &[Row]) -> Vec<(i64, u32, u16, Quality, Option<i32>)> {
    let mut sorted: Vec<_> = rows
        .iter()
        .map(|row| (row.time, row.batch, row.sensor, row.quality, row.value))
        .collect();
    sorted.sort_by_key(|(time, batch, sensor, _, _)| (*time, *batch, *sensor));
    sorted
}

fn temp_dir(label: &str) -> PathBuf {
    let nonce = UNIQUE.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir()
        .join(format!("maskparcel-slot-migration-{pid}-{label}-{nonce}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_maskparcel"))
}

fn run_ok(command: &mut Command) -> String {
    let output = command.output().expect("binary runs");
    assert!(
        output.status.success(),
        "command failed: {:?}\nstdout: {}\nstderr: {}",
        command,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn run_status(command: &mut Command) -> (i32, String, String) {
    let output = command.output().expect("binary runs");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn migration_permutes_slots_and_preserves_every_sample_by_sensor() {
    let source_bytes = encoded();
    let mut source = open(source_bytes.clone());
    let before = by_sensor(&all_rows(&mut source, &opts(-5, 2, &[3, 7])));

    let order = SlotOrder::parse("group 4 3,7\n", &Limits::default()).unwrap();
    let mut output = Cursor::new(Vec::new());
    let report = migrate_archive(&mut source, &mut output, &order).unwrap();
    assert_eq!(report.reordered_groups, 1);
    assert_eq!(report.unchanged_groups, 1);
    assert_eq!(report.baselines, 1);
    assert_eq!(report.batches, 2);
    assert_eq!(report.groups, 4);
    assert_eq!(report.cells, 15);
    assert_eq!(report.present_values, 7);

    let migrated_bytes = output.into_inner();
    let mut migrated = open(migrated_bytes.clone());
    assert_eq!(
        migrated.directory_state(),
        &maskparcel::index::DirectoryState::Verified
    );
    let audit_report = audit(&mut migrated);
    assert!(audit_report.is_healthy(), "{:?}", audit_report.findings);
    assert_eq!(audit_report.stats.healthy_groups, 4);
    assert_eq!(audit_report.stats.values, 7);

    // Catalog now declares the requested slot order; sensor identity survives.
    assert_eq!(migrated.catalog().group(4).unwrap().sensors, vec![3, 7]);
    assert_eq!(migrated.catalog().group(9).unwrap().sensors, vec![19]);
    assert_eq!(migrated.catalog().sensor(7).unwrap().name, "temp");
    assert_eq!(migrated.catalog().sensor(3).unwrap().name, "pressure");

    // Codec and numbered baseline relationships are preserved.
    assert_eq!(
        migrated.batch(17).unwrap().group(4).unwrap().codec,
        Codec::DeltaRuns
    );
    assert_eq!(
        migrated.batch(17).unwrap().group(4).unwrap().baseline,
        Some(50)
    );
    assert_eq!(
        migrated.batch(17).unwrap().group(9).unwrap().codec,
        Codec::Packed
    );
    assert_eq!(
        migrated.batch(18).unwrap().group(4).unwrap().codec,
        Codec::Packed
    );
    assert_eq!(
        migrated.batch(18).unwrap().group(9).unwrap().codec,
        Codec::Runs
    );

    // The baseline mask itself is permuted with the same slot axis:
    // old PSDPOD over [7,3] -> new SPPDDO over [3,7].
    let baseline = migrated.registered()[0];
    let reference = baseline
        .read(migrated.input_mut(), &Limits::default())
        .unwrap();
    assert_eq!(reference.identity.id, 50);
    assert_eq!(reference.mask.text(), "SPPDDO");

    // The delta group reconstructs the permuted logical qualities and the
    // original measurements, and its XOR chain verifies against baseline 50.
    let delta = migrated.decode(17, 4).unwrap();
    assert_eq!(delta.mask.text(), "PPPDPO");
    assert_eq!(delta.values, vec![11, 0, 22, 33]);

    // Reading by sensor number yields exactly the same samples as the source.
    let after = by_sensor(&all_rows(&mut migrated, &opts(-5, 2, &[3, 7])));
    assert_eq!(before, after);

    // Whole-archive comparison is sensor-number based: the slot swap alone
    // produces zero differences and the full cell count is compared.
    let reconciliation =
        compare(&mut source, &mut migrated, 100, |_| Ok(())).unwrap();
    assert_eq!(reconciliation.compared_batches, 2);
    assert_eq!(reconciliation.compared_groups, 4);
    assert_eq!(reconciliation.compared_cells, 15);
    assert_eq!(reconciliation.observed_differences, 0);
}

#[test]
fn compare_reports_real_sensor_change_but_not_slot_swap() {
    let pack = |text: &str| -> Archive<Cursor<Vec<u8>>> {
        let bytes = import(Cursor::new(text.as_bytes()), Vec::new(), &Limits::default()).unwrap();
        open(bytes)
    };
    let old_order = "\
sensor 7 temp
sensor 3 pressure
group 4 7,3
batch 1 0 1 1
data 4 raw PP 10,20
end
";
    // Same sensors, swapped slots, identical per-sensor measurements.
    let pure_swap = "\
sensor 7 temp
sensor 3 pressure
group 4 3,7
batch 1 0 1 1
data 4 raw PP 20,10
end
";
    // Swapped slots AND a real measurement change for sensor 3 (20 -> 21).
    let real_change = "\
sensor 7 temp
sensor 3 pressure
group 4 3,7
batch 1 0 1 1
data 4 raw PP 21,10
end
";
    let mut left = pack(old_order);
    let mut swapped = pack(pure_swap);
    let mut changed = pack(real_change);

    let mut swap_diffs = Vec::new();
    let result = compare(&mut left, &mut swapped, 10, |difference| {
        swap_diffs.push(difference);
        Ok(())
    })
    .unwrap();
    assert_eq!(result.compared_cells, 2);
    assert_eq!(result.observed_differences, 0);
    assert!(swap_diffs.is_empty());

    let mut real_diffs = Vec::new();
    let result = compare(&mut left, &mut changed, 10, |difference| {
        real_diffs.push(difference);
        Ok(())
    })
    .unwrap();
    assert_eq!(result.observed_differences, 1);
    assert_eq!(real_diffs.len(), 1);
    let difference = &real_diffs[0];
    assert_eq!(difference.kind.label(), "cell");
    assert_eq!(difference.batch, Some(1));
    assert_eq!(difference.group, Some(4));
    assert_eq!(difference.tick, Some(0));
    assert_eq!(difference.sensor, Some(3), "change must be attributed by sensor number");
    assert_eq!(difference.left, "present:20");
    assert_eq!(difference.right, "present:21");
}

#[test]
fn migrate_cli_end_to_end_and_refuses_bad_baseline_with_target_intact() {
    let dir = temp_dir("cli");
    let old_path = dir.join("old.mpa");
    let order_path = dir.join("slots.txt");
    let new_path = dir.join("reordered.mpa");
    std::fs::write(&old_path, encoded()).unwrap();
    std::fs::write(&order_path, "group 4 3,7\n").unwrap();

    // Canonical flag form.
    let stdout = run_ok(
        binary()
            .args(["migrate", old_path.to_str().unwrap(), new_path.to_str().unwrap()])
            .args(["--order-file", order_path.to_str().unwrap()]),
    );
    assert!(stdout.contains("migrate\t"), "stdout was {stdout:?}");
    assert!(stdout.contains("reordered-groups=1"), "stdout was {stdout:?}");

    let check = run_ok(binary().args(["check", new_path.to_str().unwrap()]));
    assert!(check.contains("check\tok"), "check: {check}");
    assert!(check.contains("healthy=4"), "check: {check}");
    assert!(check.contains("issues=0"), "check: {check}");

    let compare_out = run_ok(
        binary().args(["compare", old_path.to_str().unwrap(), new_path.to_str().unwrap()]),
    );
    assert!(compare_out.contains("differences=0"), "compare: {compare_out}");

    // Reading a single sensor by number is byte-identical before/after.
    for sensor in ["3", "7", "19"] {
        let before = run_ok(
            binary()
                .args(["query", old_path.to_str().unwrap(), "-5", "2", "--sensors", sensor]),
        );
        let after = run_ok(
            binary()
                .args(["query", new_path.to_str().unwrap(), "-5", "2", "--sensors", sensor]),
        );
        assert_eq!(before, after, "sensor {sensor} query changed across migration");
    }

    // Positional ORDER OUTPUT syntax and the reorder alias.
    let positional = dir.join("positional.mpa");
    run_ok(
        binary().args([
            "migrate",
            old_path.to_str().unwrap(),
            order_path.to_str().unwrap(),
            positional.to_str().unwrap(),
        ]),
    );
    let positional_compare = run_ok(
        binary().args(["compare", old_path.to_str().unwrap(), positional.to_str().unwrap()]),
    );
    assert!(positional_compare.contains("differences=0"));

    let aliased = dir.join("aliased.mpa");
    run_ok(
        binary().args([
            "reorder",
            old_path.to_str().unwrap(),
            aliased.to_str().unwrap(),
            order_path.to_str().unwrap(),
        ]),
    );
    let aliased_compare = run_ok(
        binary().args(["compare", old_path.to_str().unwrap(), aliased.to_str().unwrap()]),
    );
    assert!(aliased_compare.contains("differences=0"));

    // Bad baseline: corrupt a packed baseline mask byte exactly like the
    // damaged-baseline unit scenario.
    let mut bad_bytes = encoded();
    let baseline_frame = open(encoded()).registered()[0].frame;
    bad_bytes[(baseline_frame.body() as usize) + 16] ^= 0x01;
    let bad_path = dir.join("bad-baseline.mpa");
    std::fs::write(&bad_path, &bad_bytes).unwrap();

    // The pre-existing target is a usable archive that must survive refusal.
    let target_path = dir.join("existing-target.mpa");
    std::fs::write(&target_path, encoded()).unwrap();
    let target_before = std::fs::read(&target_path).unwrap();

    let (code, _stdout, stderr) = run_status(
        binary().args([
            "migrate",
            bad_path.to_str().unwrap(),
            target_path.to_str().unwrap(),
            "--order-file",
            order_path.to_str().unwrap(),
        ]),
    );
    assert_eq!(code, 2, "bad baseline migration must fail with status 2; stderr: {stderr}");
    let target_after = std::fs::read(&target_path).unwrap();
    assert_eq!(target_after, target_before, "old target must remain usable/unchanged");

    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .filter(|name| name.starts_with(".existing-target.mpa."))
        .collect();
    assert!(leftovers.is_empty(), "staging files leaked: {leftovers:?}");

    // Invalid order specification is a usage error (64) and also preserves
    // the target.
    let bad_order_path = dir.join("bad-slots.txt");
    std::fs::write(&bad_order_path, "group 4 3,19\n").unwrap();
    let (code, _stdout, stderr) = run_status(
        binary().args([
            "migrate",
            old_path.to_str().unwrap(),
            target_path.to_str().unwrap(),
            "--order-file",
            bad_order_path.to_str().unwrap(),
        ]),
    );
    assert_eq!(code, 64, "bad order must be a usage error; stderr: {stderr}");
    assert_eq!(std::fs::read(&target_path).unwrap(), target_before);

    // The migrated archive's delta dependency is still recorded.
    let deps = run_ok(
        binary().args(["dependencies", new_path.to_str().unwrap(), "--baseline", "50"]),
    );
    assert!(deps.contains("uses\t50\t17\t4"), "deps: {deps}");
}
