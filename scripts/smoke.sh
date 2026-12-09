#!/bin/sh
set -eu
bin=${1:-target/release/maskparcel}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT HUP INT TERM

"$bin" pack samples/round.txt "$work/round.mpa"
"$bin" check "$work/round.mpa" >"$work/check.tsv"
grep -q 'healthy=4' "$work/check.tsv"
"$bin" footprint "$work/round.mpa" | grep -q 'unexplained=0'
"$bin" plan "$work/round.mpa" -4 -3 --sensors 7 | grep -q 'cells=0'
"$bin" query "$work/round.mpa" -5 -4 --sensors 7,19 --present >"$work/rows.tsv"
test "$(wc -l <"$work/rows.tsv")" -eq 3
"$bin" dependencies "$work/round.mpa" --baseline 50 | grep -q "$(printf 'uses\t50\t17\t4')"
"$bin" unpack "$work/round.mpa" "$work/flattened.txt" --flatten
"$bin" pack "$work/flattened.txt" "$work/flattened.mpa"
"$bin" compare "$work/round.mpa" "$work/flattened.mpa" | grep -q 'differences=0'
"$bin" slice "$work/round.mpa" "$work/window.mpa" -2 1 --sensors 3
"$bin" check "$work/window.mpa" | grep -q 'healthy=2'
# Rewire group 4: sensor 3 (pressure) moves to slot 0, sensor 7 (temp) to slot 1.
printf 'group 4 3,7\n' > "$work/slots.txt"
"$bin" migrate "$work/round.mpa" "$work/reordered.mpa" --order-file "$work/slots.txt" \
    | grep -q 'reordered-groups=1'
"$bin" check "$work/reordered.mpa" | grep -q 'healthy=4'
"$bin" compare "$work/round.mpa" "$work/reordered.mpa" | grep -q 'differences=0'
"$bin" dependencies "$work/reordered.mpa" --baseline 50 | grep -q "$(printf 'uses\t50\t17\t4')"
"$bin" query "$work/reordered.mpa" -5 2 --sensors 3 --present > "$work/sensor3.tsv"
test "$(wc -l <"$work/sensor3.tsv")" -eq 5
# The same order in the positional ORDER OUTPUT spelling and the reorder alias.
"$bin" migrate "$work/round.mpa" "$work/slots.txt" "$work/reordered2.mpa"
"$bin" compare "$work/round.mpa" "$work/reordered2.mpa" | grep -q 'differences=0'
"$bin" reorder "$work/round.mpa" "$work/reordered3.mpa" "$work/slots.txt"
"$bin" compare "$work/round.mpa" "$work/reordered3.mpa" | grep -q 'differences=0'
printf 'sensor 1 t\ngroup 1 1\nbatch 1 0 1 1\n' >"$work/incomplete.txt"
cp "$work/round.mpa" "$work/target.mpa"
if "$bin" pack "$work/incomplete.txt" "$work/target.mpa"; then
    exit 1
fi
cmp "$work/round.mpa" "$work/target.mpa"
printf 'MaskParcel public smoke passed\n'
