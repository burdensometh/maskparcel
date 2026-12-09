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
| `base` | number group ticks parent mask | Chained baseline; the positive parent must be an earlier baseline with identical geometry |
| `batch` | number start step ticks | Positive u32, signed i64 start, positive u32 step and tick count |
| `data` | group encoding mask values | One group in the open batch |
| `end` | | Commit the current batch to the archive writer |

Declare the sensor catalog first. Group membership is exclusive, and a batch can omit any groups while including at least one. Use `auto`, `raw`, `rle` or `ref:NUMBER` for the encoding. `auto` selects between the two independent codecs by encoded size, using packed on a tie. An explicit reference must already exist and match the group, width and tick count. Time is an integer with caller-defined units. The exclusive batch end is `start + step * ticks` and must fit in i64.

A five-field `base` declares a chained baseline that references the previous generation of the same device. Its stored mask is the XOR delta against the parent's reconstructed mask, so a new generation only records the cells that changed. Parents may themselves be chained; the reader walks the lineage until it reaches a standalone baseline. Existing batches still reference the exact baseline number they declare, and a standalone four-field `base` is written and read exactly as before.

Masks are in tick order, with each tick using the declared sensor order. `P` is present, `S` is sensor missing, `D` is dropped and `O` is suppressed. Values are comma-separated signed i32s, one for each `P`. Use `-` if there are zero values. Zero is an ordinary measurement. Empty lines and lines beginning with `#` are accepted. Use `-` as the input path to stream text into `pack`.

## Read and inspect

- `query ARCHIVE FROM UNTIL` streams TSV rows for a half-open time window. It walks batches by start time and number, then groups by number, then ticks and slots. Overlapping batches keep separate rows with their respective batch numbers. With `--present`, it writes measured rows only. Diagnostics include the original buffer offset and go to stderr. The row ceiling counts emitted rows. A separate work ceiling counts full group geometry before decompression, including cells outside the current query window.
- `plan ARCHIVE FROM UNTIL` shows the selected spans, projected slots, reference numbers and interval search work without decoding group payloads. `coverage` reports per-sensor planned and decoded cells, each missing category, real measurement extrema and exact sums. It shares the range and row controls with `query`.
- `manifest ARCHIVE --entries` shows the catalog, batches and entry coordinates. `group ARCHIVE BATCH GROUP` decodes one group's mask and values and prints integrity and quality totals. `dependencies ARCHIVE --baseline ID` shows the consumers of a baseline and, for a chained baseline, its parent.
- `footprint ARCHIVE` accounts for byte usage by codec, group, metadata and value sections using the observed frame and table boundaries.
- `check ARCHIVE` verifies the frame stream, directory, each baseline including records without consumers, the full parent lineage of chained baselines, and the replayable groups. An unreadable baseline blocks only the chained baselines and sampled groups that depend on it; independent branches still verify. Invalid group data stays out of row output. An invalid frame header stops scanning because its length and the next boundary cannot be trusted.
- `unpack ARCHIVE OUTPUT` reconstructs normalized import text from a verified archive. `--flatten` writes independent groups and omits baseline records. `compare LEFT RIGHT` compares catalog and logical batches by number, reporting the first hundred differences by default.
- `slice ARCHIVE OUTPUT FROM UNTIL` creates a self-contained archive of the requested groups, sensors and sampled ticks with independent masks. It keeps batch and sensor numbers, updates each retained batch start, and checks its projected cell count before replacing the target.
- `reindex ARCHIVE OUTPUT` recreates a missing or invalid directory behind healthy data. It copies the preceding bytes exactly. A damaged group or an untrusted frame boundary prevents this operation.

Statuses are 0 for success, 2 for invalid data, incomplete reads with findings, or a failed operation, 3 when `query` has another row beyond its configured ceiling, and 64 for usage errors. A query can return healthy rows and status 2. A directory that disagrees with physical frames is reported by `check` and can be reconstructed in memory for queries. File outputs use a sibling staging file and replace the target after writing and syncing the finished file.

## Limits

Global flags go before the command name. For example, `maskparcel --frame-bytes 65536 --cells 8192 check round.mpa`. Run `maskparcel help` for all flags. CLI ceilings can be lowered. Defaults include 512 MiB per archive, 8 MiB per frame, 262,144 cells per group 1,000,000 emitted query rows, 64 Mi selected group or audited baseline cells of decode work, and a lineage trace scope of 64 baseline generations. Import bounds the active staged batch and the decoded baseline catalog. Scan bounds the number of batches, baselines, frames and directory entries. Group payloads are read only after their metadata and byte range have been checked. A baseline chain deeper than `--lineage-depth`, or one containing a cycle, is reported as a reference fault and blocks only its dependents.
