#!/bin/sh
# SPDX-License-Identifier: MIT
#
# checks count.sh with programs made for it: a good run gives its numbers, and a run that fails,
# prints nothing or prints too much gives an error and no numbers. checks too that the network by
# hand in floor.rs completes its flows when margay does, and that the workflow `speeds` runs every
# case of times.py.
#
#   benches/test.sh
set -eu

here=$(cd "$(dirname "$0")" && pwd)
made=$(mktemp -d)
trap 'rm -rf "$made"' EXIT

# a benchmark: prints its last argument as units, and a time. MODE says how it goes wrong
cat >"$made/program" <<'END'
#!/bin/sh
for units in "$@"; do :; done
case ${MODE:-good} in
silent) exit 0 ;;
twice) echo "$units packet-hops, 5 events, 12.0 ns per packet-hop" ;;
same) units=10 ;;
esac
echo "$units packet-hops, 5 events, 12.0 ns per packet-hop"
[ "${MODE:-good}" != failing ]
END
# valgrind: runs the program and prints counts a hundred, ten and one times its units
cat >"$made/valgrind" <<'END'
#!/bin/sh
while [ "${1#--}" != "$1" ]; do shift; done
status=0
output=$("$@") || status=$?
echo "$output"
units=${output%% *}
[ "${MODE:-good}" = uncounted ] && exit "$status"
echo "==1== I   refs:      ${units}00"
echo "==1== D1  misses:    ${units}0  ( 1 rd + 1 wr)"
echo "==1== LLd misses:    7  ( 1 rd + 1 wr)"
# of two runs only the one of 20 goes wrong here: with both, the counts would not add up
case ${MODE:-good}$units in
blank20) echo "==1== LL misses:" ;;
word20) echo "==1== LL misses:     none  ( 1 rd + 1 wr)" ;;
*) echo "==1== LL misses:     ${units}  ( 1 rd + 1 wr)" ;;
esac
exit "$status"
END
chmod +x "$made/program" "$made/valgrind"

failed=0
# expect WHAT STATUS OUTPUT COMMAND...: status 0 or not, and what it prints
expect() {
    what=$1 status=$2 output=$3
    shift 3
    got=0
    printed=$("$@" 2>/dev/null) || got=1
    [ "$got" = "$status" ] && [ "$printed" = "$output" ] && return
    echo "FAILED: $what: status $got, printed '$printed'" >&2
    failed=1
}

count="$here/count.sh"
counts="100.0 instructions, 10.00 misses of 48 KiB, 1.000 misses of 2 MiB"
PATH="$made:$PATH"
expect "count, good runs" 0 "$counts" "$count" "$made/program" '10' '20'
MODE=failing expect "count, a run that fails" 1 "" "$count" "$made/program" '10' '20'
MODE=silent expect "count, a run that prints nothing" 1 "" "$count" "$made/program" '10' '20'
MODE=twice expect "count, a run that prints two times" 1 "" "$count" "$made/program" '10' '20'
MODE=uncounted expect "count, valgrind without counts" 1 "" "$count" "$made/program" '10' '20'
MODE=blank expect "count, one count without its number" 1 "" "$count" "$made/program" '10' '20'
MODE=word expect "count, one count that is no number" 1 "" "$count" "$made/program" '10' '20'
MODE=same expect "count, runs of one length" 1 "" "$count" "$made/program" '10' '20'
expect "count, a shorter long run" 1 "" "$count" "$made/program" '20' '10'

floor() { (cd "$here/.." && cargo test --quiet --locked --features mimalloc --bench floor -- 4 4 50); }
floor >/dev/null || { echo "FAILED: floor" >&2; failed=1; }

for case in $("$here/../reproductions/times.py" list); do
    grep -q "times.py.* $case\( \|\$\)" "$here/../.github/workflows/speeds.yml" && continue
    echo "FAILED: no machine of the workflow speeds runs $case" >&2
    failed=1
done

[ "$failed" = 0 ] && echo "benches/test.sh: all hold"
exit "$failed"
