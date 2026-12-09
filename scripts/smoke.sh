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
printf 'sensor 1 t\ngroup 1 1\nbatch 1 0 1 1\n' >"$work/incomplete.txt"
cp "$work/round.mpa" "$work/target.mpa"
if "$bin" pack "$work/incomplete.txt" "$work/target.mpa"; then
    exit 1
fi
cmp "$work/round.mpa" "$work/target.mpa"
printf 'base 60 4 2 OOOD\nbatch 19 1 3 2\ndata 4 auto SDSP 5\ndata 9 raw PP 9,10\nend\n' >"$work/more.txt"
cp "$work/round.mpa" "$work/appended.mpa"
"$bin" append "$work/appended.mpa" "$work/more.txt" >"$work/append.tsv"
grep -q 'retained-bytes=367' "$work/append.tsv"
grep -q 'batches=1' "$work/append.tsv"
head -c 367 "$work/appended.mpa" >"$work/appended-prefix.bin"
head -c 367 "$work/round.mpa" >"$work/round-prefix.bin"
cmp "$work/appended-prefix.bin" "$work/round-prefix.bin"
"$bin" check "$work/appended.mpa" | grep -q 'healthy=6'
"$bin" query "$work/round.mpa" -5 -1 >"$work/old.tsv"
"$bin" query "$work/appended.mpa" -5 -1 >"$work/new.tsv"
cmp "$work/old.tsv" "$work/new.tsv"
"$bin" dependencies "$work/appended.mpa" --baseline 60 | grep -q "$(printf 'reference\t60\t367')"
"$bin" query "$work/appended.mpa" 1 2 --rows 10 | grep -q "$(printf '19\t9\t19\tpresent\t9')"
cp "$work/appended.mpa" "$work/append-target.mpa"
if "$bin" append "$work/append-target.mpa" "$work/incomplete.txt"; then
    exit 1
fi
cmp "$work/appended.mpa" "$work/append-target.mpa"
printf 'MaskParcel public smoke passed\n'
