#!/bin/sh
# SPDX-License-Identifier: MIT
#
# count what the traffic of a benchmark costs, the same on every run.
#
#   benches/count.sh PROGRAM 'SIZE SHORT' 'SIZE LONG'
#
# PROGRAM: what `cargo bench --features mimalloc --bench clos --no-run` names, or the same for ndp.
# SIZE: what it takes to run once, `LEAVES EACH FRAMES` or `BYTES`. prints instructions and
# simulated cache misses per packet-hop: the difference between two runs that differ only in the
# length of their traffic, so the setup cancels. needs valgrind. the caches are the same on every
# machine, 48 KiB at the first level and 2 MiB at the second, so misses can be compared between
# x86-64 and arm64. instructions can not.
# a run that fails, or prints no count or two of one, ends it with an error and no counts
set -eu

die() {
    echo "$0: $*" >&2
    exit 1
}

[ $# -eq 3 ] || { sed -n '4,6p' "$0" >&2; exit 2; }
command -v valgrind >/dev/null || die "valgrind is not installed"

# units of traffic, instructions, misses of the first cache, misses of the second
run() {
    program=$1
    shift
    output=$(valgrind --tool=cachegrind --cache-sim=yes --D1=49152,12,64 --LL=2097152,16,64 \
        --cachegrind-out-file=/dev/null "$program" "$@" 2>&1) ||
        die "'$program $*' under valgrind failed with status $?: $output"
    printf '%s\n' "$output" | awk '
        # a count is a whole number and comes once
        function keep(name, count) {
            gsub(",", "", count)
            if (name in counts || count !~ /^[0-9]+$/) bad = 1
            counts[name] = count
            kept++
        }
        / ns per / { keep("units", $1) }
        /I +refs:/ { keep("instructions", $4) }
        /D1 +misses:/ { keep("first", $4) }
        /LL misses:/ { keep("second", $4) }
        END {
            if (bad || kept != 4) exit 1
            print counts["units"], counts["instructions"], counts["first"], counts["second"]
        }' || die "'$program $*' under valgrind did not print each count once: $output"
}

# shellcheck disable=SC2086
short=$(run "$1" $2) || exit 1
# shellcheck disable=SC2086
long=$(run "$1" $3) || exit 1
echo "$short $long" | awk '{
    units = $5 - $1
    if (units <= 0 || $6 <= $2) exit 1
    printf "%.1f instructions, %.2f misses of 48 KiB, %.3f misses of 2 MiB\n",
        ($6 - $2) / units, ($7 - $3) / units, ($8 - $4) / units
}' || die "the long run has no more traffic than the short one: $short against $long"
