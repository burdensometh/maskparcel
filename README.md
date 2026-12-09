# MaskParcel

MaskParcel archives sampled sensor batches as typed quality masks and compact measurements. Each sensor owns a fixed slot in one group. Every batch defines a discrete time grid. A packed or run-encoded group can be read by itself. A delta group additionally validates its numbered baseline before yielding any rows. The engine handles synthetic sensor data in seekable files.

## Build and smoke

```sh
cargo test --locked --offline
cargo build --release --locked --offline
sh scripts/smoke.sh target/release/maskparcel
```

Rust 1.85 or newer is supported by the manifest. The crate uses the standard library and has no network or daemon dependency. The reference runtime is Linux x86-64.

## Archive a set of batches

```sh
target/release/maskparcel pack samples/round.txt round.mpa
target/release/maskparcel check round.mpa
target/release/maskparcel query round.mpa -5 2 --sensors 7,19
target/release/maskparcel query round.mpa -5 2 --present --rows 20
```

| Text record | Fields | Meaning |
| --- | --- | --- |
| `sensor` | number name | Positive u16 and a unique ASCII identifier of up to 48 characters |
| `group` | number sensor,sensor | Positive u16 and ordered sensor membership |
| `base` | number group ticks mask | Positive u32 and a previously declared group |
| `batch` | number start step ticks | Positive u32, signed i64 start, positive u32 step and tick count |
| `data` | group encoding mask values | One group in the open batch |
| `end` | | Commit the current batch to the archive writer |

Declare the sensor catalog first. Group membership is exclusive, and a batch can omit any groups while including at least one. Use `auto`, `raw`, `rle` or `ref:NUMBER` for the encoding. `auto` selects between the two independent codecs by encoded size, using packed on a tie. An explicit reference must already exist and match the group, width and tick count. Time is an integer with caller-defined units. The exclusive batch end is `start + step * ticks` and must fit in i64.

Masks are in tick order, with each tick using the declared sensor order. `P` is present, `S` is sensor missing, `D` is dropped and `O` is suppressed. Values are comma-separated signed i32s, one for each `P`. Use `-` if there are zero values. Zero is an ordinary measurement. Empty lines and lines beginning with `#` are accepted. Use `-` as the input path to stream text into `pack`.

## Migrate a group to a new slot order

After rewiring, sensor numbers stay fixed while the slot order inside a group changes. Write the target order as a small spec (only the groups that moved need lines):

```sh
printf 'group 4 3,7\n' > slots.txt   # pressure 3 first, temperature 7 second
target/release/maskparcel migrate round.mpa round-reslotted.mpa --order-file slots.txt
target/release/maskparcel check round-reslotted.mpa
target/release/maskparcel compare round.mpa round-reslotted.mpa   # differences=0
```

Reopening the migrated archive and reading by sensor number (`query --sensors 3`, `coverage`, …) returns the same timestamped quality reasons and measurements as the old archive; rows now iterate in the declared new slot order. A delta group such as `data 4 ref:50 …` keeps its baseline number and still verifies: the baseline frame and the delta's XOR runs are permuted together. To confirm the logical identity, compare the old and migrated archives — the comparison matches cells by `(batch, tick, sensor)` rather than by slot position, so the swap itself is silent and any genuine measurement change is reported under the real sensor number. If the source contains a bad baseline (or any data that `check` would reject), migration aborts with status 2 and the destination path is not replaced.

## Read and inspect

- `query ARCHIVE FROM UNTIL` streams TSV rows for a half-open time window. It walks batches by start time and number, then groups by number, then ticks and slots. Overlapping batches keep separate rows with their respective batch numbers. With `--present`, it writes measured rows only. Diagnostics include the original buffer offset and go to stderr. The row ceiling counts emitted rows. A separate work ceiling counts full group geometry before decompression, including cells outside the current query window.
- `plan ARCHIVE FROM UNTIL` shows the selected spans, projected slots, reference numbers and interval search work without decoding group payloads. `coverage` reports per-sensor planned and decoded cells, each missing category, real measurement extrema and exact sums. It shares the range and row controls with `query`.
- `manifest ARCHIVE --entries` shows the catalog, batches and entry coordinates. `group ARCHIVE BATCH GROUP` decodes one group's mask and values and prints integrity and quality totals. `dependencies ARCHIVE --baseline ID` shows the consumers of a baseline.
- `footprint ARCHIVE` accounts for byte usage by codec, group, metadata and value sections using the observed frame and table boundaries.
- `check ARCHIVE` verifies the frame stream, directory, each baseline including records without consumers, and the replayable groups. Invalid group data stays out of row output. An invalid frame header stops scanning because its length and the next boundary cannot be trusted.
- `unpack ARCHIVE OUTPUT` reconstructs normalized import text from a verified archive. `--flatten` writes independent groups and omits baseline records. `compare LEFT RIGHT` compares catalog and logical batches by number, reporting the first hundred differences by default. Comparison aligns cells by sensor number and tick: a slot-order change after rewiring is not a difference, while a changed quality or measurement on a sensor is reported with that sensor's number.
- `migrate ARCHIVE OUTPUT --order-file SLOTS.txt` (also `--order 'group 4 3,7'`, and the positional spellings `migrate ARCHIVE SLOTS.txt OUTPUT` / `migrate ARCHIVE OUTPUT SLOTS.txt`; aliases `reorder` and `reslot`) rewrites an archive into the requested slot order. The order file uses the same `group NUMBER SENSOR,SENSOR` lines as the import catalog (comments and blank lines allowed; compact `N=S,S` lines and `;` separators are accepted). Each listed group must be an exact permutation of its existing sensors; groups not listed keep their order. Migration preserves every batch grid (sample timestamps), every quality reason (missing/dropped/suppressed), every measurement and all batch/baseline numbers. Baseline masks and delta XOR masks are permuted by the same sensor axis, so delta groups keep verifying against their numbered baseline (`check` and `dependencies` pass on the result). The source is fully verified before the output is sealed: a bad baseline or other unhealthy data rejects the migration with status 2, an invalid order spec is a usage error (status 64), and the sibling-staging/atomic-replace output contract means an existing output target stays usable and byte-unchanged on failure.

- `slice ARCHIVE OUTPUT FROM UNTIL` creates a self-contained archive of the requested groups, sensors and sampled ticks with independent masks. It keeps batch and sensor numbers, updates each retained batch start, and checks its projected cell count before replacing the target.
- `reindex ARCHIVE OUTPUT` recreates a missing or invalid directory behind healthy data. It copies the preceding bytes exactly. A damaged group or an untrusted frame boundary prevents this operation.

Statuses are 0 for success, 2 for invalid data, incomplete reads with findings, or a failed operation, 3 when `query` has another row beyond its configured ceiling, and 64 for usage errors. A query can return healthy rows and status 2. A directory that disagrees with physical frames is reported by `check` and can be reconstructed in memory for queries. File outputs use a sibling staging file and replace the target after writing and syncing the finished file.

## Limits

Global flags go before the command name. For example, `maskparcel --frame-bytes 65536 --cells 8192 check round.mpa`. Run `maskparcel help` for all flags. CLI ceilings can be lowered. Defaults include 512 MiB per archive, 8 MiB per frame, 262,144 cells per group 1,000,000 emitted query rows, and 64 Mi selected group or audited baseline cells of decode work. Import bounds the active staged batch and the decoded baseline catalog. Scan bounds the number of batches, baselines, frames and directory entries. Group payloads are read only after their metadata and byte range have been checked.
