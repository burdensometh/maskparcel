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
"$bin" query "$work/round.mpa" -5 -4 --sensors 7,19 --current >"$work/current.tsv"
test "$(wc -l <"$work/current.tsv")" -eq "$(wc -l <"$work/rows.tsv")"
"$bin" slice "$work/round.mpa" "$work/current-slice.mpa" -5 0 --current
"$bin" query "$work/round.mpa" -5 0 --current >"$work/current-original.tsv"
"$bin" query "$work/current-slice.mpa" -5 0 --current >"$work/current-reopened.tsv"
cmp "$work/current-original.tsv" "$work/current-reopened.tsv"
"$bin" dependencies "$work/round.mpa" --baseline 50 | grep -q "$(printf 'uses\t50\t17\t4')"
"$bin" unpack "$work/round.mpa" "$work/flattened.txt" --flatten
"$bin" pack "$work/flattened.txt" "$work/flattened.mpa"
"$bin" compare "$work/round.mpa" "$work/flattened.mpa" | grep -q 'differences=0'
"$bin" slice "$work/round.mpa" "$work/window.mpa" -2 1 --sensors 3
"$bin" check "$work/window.mpa" | grep -q 'healthy=2'
printf 'sensor 1 t\ngroup 1 1\nbatch 1 0 1 1\n' >"$work/incomplete.txt"
cp "$work/round.mpa" "$work/target.mpa"
if "$bin" pack "$work/incomplete.txt" "$work/target.mpa"; then
    exit 1
fi
cmp "$work/round.mpa" "$work/target.mpa"
printf 'MaskParcel public smoke passed\n'
