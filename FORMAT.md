# MPARCEL1 format

All numeric fields are little-endian. Offsets and lengths count bytes. CRC is the IEEE CRC-32 as in zlib, with both empty input and an empty payload yielding zero. CRCs help detect corrupt or incomplete local data.

## Preamble and frame envelope

The 12-byte preamble is ASCII `MPARCEL1`, u16 major version 1 and u16 zero.

| Frame offset | Type | Meaning |
| --- | --- | --- |
| 0 | [u8; 4] | ASCII `MPSF` |
| 4 | u8 | 1 catalog, 2 baseline, 3 batch, 4 directory |
| 5 | [u8; 3] | All zero |
| 8 | u32 | Payload length |
| 12 | u32 | Sequence, starts at 1 and increases by one |
| 16 | u32 | Payload CRC-32 |
| 20 | u32 | CRC-32 of bytes 0–19 |
| 24 | bytes | Payload |

A catalog comes first and the directory comes last. The scanner skips only through trusted frame lengths. A missing directory can be reconstructed from the prefix. Bad headers are terminal. An invalid payload checksum in a batch does not prevent independently verified groups from being read when the embedded table and the relevant group are valid. Whole-archive verification still reports the batch checksum mismatch.

## Catalog

Two u16 counts give sensors and groups. A sensor record has a u16 number, u8 name length, then ASCII name bytes. A group record has a u16 number, u16 width, then that many u16 sensor numbers in slot order. Each sensor belongs to exactly one group. Numbers and names are unique within their respective namespaces.

## Baseline

A baseline payload begins with u32 number, u16 group, u16 width, u32 ticks and u32 mask bytes. These 16 bytes are followed by the packed quality symbols. The baseline number is positive and archive-local. V1 references resolve to an earlier frame, with identical group, width and tick count. Duplicate numbers are ambiguous. Consumers verify the full baseline payload and geometry.

## Batch

The first 24 bytes are u32 batch number, i64 start, u32 step, u32 ticks, u16 number of group records and u16 zero. Bytes 24–27 contain the CRC over the first 24 bytes followed by the group table, without the CRC word. Immediately following is a fixed table with one 24-byte row per group, ascending by number.

| Row offset | Type | Meaning |
| --- | --- | --- |
| 0 | u16 | Group number |
| 2 | u8 | Codec |
| 3 | u8 | Zero |
| 4 | u32 | Baseline number, zero for independent codecs |
| 8 | u32 | Encoded mask byte length |
| 12 | u32 | Number of measured values |
| 16 | u32 | CRC-32 over encoded mask and all value bytes |
| 20 | u32 | Zero |

Group payloads are contiguous after the table in the same order. Each contains the encoded mask followed by precisely the declared number of i32 values, one for every present cell. The decoder derives each group's address from trusted lengths, separately checks its payload, reconstructs logical qualities and proves the value count against the mask. The expected number of cells is tick count times group width.

### Codecs

Quality ordinals are 0 present, 1 sensor missing, 2 dropped and 3 suppressed.

- 0, packed. Two bits per quality, least-significant bits first. The exact length is the number of cells rounded up to a multiple of four, divided by four. Spare high bits of the final byte are zero.
- 1, runs. Each run has a u8 ordinal followed by a minimal unsigned LEB128 u32 length. Lengths are positive, adjacent ordinals differ, and runs must cover the expected slots exactly.
- 2, delta runs. The runs encode the two-bit XOR between each logical quality and the corresponding reference quality. XOR changes the quality only. Values follow the decoded mask, including storage of measured zero.

## Directory

The directory body starts with u16 version, u16 zero and u32 entry count. Version 1 uses 36-byte rows; version 2 uses 48-byte rows that append u32 step, u32 sampled tick count and u32 zero to every row. Entry order follows physical frame order, with groups following their batch entry in group order. A new archive writes version 2.

- Type 1 names a baseline frame and its group. Time, grid and reference fields are zero.
- Type 2 names a batch frame. Group and reference are zero. Version 2 records the batch's start, step and tick count, and its exclusive end equals `start + step * ticks`.
- Type 3 names a group payload address and repeats the parent batch number, time and grid. It includes the group number and optional baseline number.

The version-2 grid is what makes a sparse batch legible without reading its body: a batch whose envelope overlaps a query window may still contain no sampled instant inside the window. The directory states the actual tick spacing so this is visible up front.

Opening an archive compares saved entries with verified physical coordinates and builds a range index from the observed batches. A version-1 directory still verifies against the bodies using the recorded envelope times; it simply does not state the grid, and `reindex` can restore it in the same version while `upgrade` moves it to version 2. When a version-2 directory is otherwise sound but a row's grid contradicts a batch body, the conflict is reported for that entry (batch, group and row position) and the body's grid stays authoritative for delivery. Query planning finds overlapping batch intervals, then uses the discrete grid to identify the sampled ticks in the requested window. Referenced and independent groups keep separate payload and result boundaries.
