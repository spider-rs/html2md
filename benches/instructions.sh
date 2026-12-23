#!/bin/sh
# Instructions per conversion, the previous release against this build.
#
# Runs against_release under callgrind with one conversion and with three,
# for each build, entry point and input. Half the difference is one
# conversion, without the start of the process and the making of the input.
# The count does not move with the load of the machine.
#
# Needs valgrind. Run from the repository root: sh benches/instructions.sh
set -eu

bin=$(cargo bench --bench against_release --no-run 2>&1 |
    sed -n 's/.*(\(.*against_release-[0-9a-f]*\)).*/\1/p' | tail -1)
case "$bin" in /*) ;; *) bin="$PWD/$bin" ;; esac
cd benches

instructions() {
    valgrind --tool=callgrind --callgrind-out-file=/dev/null \
        "$bin" --count "$1" "$2" "$3" "$4" 2>&1 |
        sed -n 's/.*Collected : \([0-9]*\).*/\1/p'
}

printf '%-18s %-14s %14s %14s %8s\n' input entry release this 'change %'
for input in ${INPUTS:-small-page no-tables heading-dense spider-cloud real-world-1 real-world-ja \
    many-small-tables huge-table layout-tables large-page-3mb wiki-cat wiki-languages wiki-nytimes}; do
    for entry in ${ENTRIES:-plain streaming-8k streaming-251}; do
        r1=$(instructions release "$entry" "$input" 1)
        r3=$(instructions release "$entry" "$input" 3)
        t1=$(instructions this "$entry" "$input" 1)
        t3=$(instructions this "$entry" "$input" 3)
        awk -v i="$input" -v e="$entry" -v r1="$r1" -v r3="$r3" -v t1="$t1" -v t3="$t3" 'BEGIN {
            r = (r3 - r1) / 2; t = (t3 - t1) / 2
            printf "%-18s %-14s %14d %14d %+8.2f\n", i, e, r, t, (r ? (t / r - 1) * 100 : 0)
        }'
    done
done
