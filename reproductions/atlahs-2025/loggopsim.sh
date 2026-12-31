#!/bin/sh
# SPDX-License-Identifier: MIT
#
# replay schedules in LogGOPSim, as ATLAHS has it, and in margay, and compare when each rank ends.
#
#   reproductions/atlahs-2025/loggopsim.sh [random schedules]
#
# first run fetches ATLAHS into target/atlahs. ATLAHS names another place. re2c and gengetopt are
# not needed: ATLAHS has what they make of the parsers.
set -eu

commit=fb51a99f908e550318056ebb3e084f3d2fff55bd
[ $# -le 1 ] || { sed -n '6p' "$0" >&2; exit 2; }
root=$(cd "$(dirname "$0")/../.." && pwd)
tree=${ATLAHS:-$root/target/atlahs}

"$root/reproductions/fetch.sh" "$tree" https://github.com/spcl/atlahs "$commit"
bin=$root/target/loggopsim
mkdir -p "$bin"
sim=$tree/sim/LogGOPSim
made=$tree/sim/htsim-backend/sim/lgs
schedgen=$tree/goal_gen/hpc/Schedgen
{
    gcc -O2 -w -c "$made/cmdline.c" -o "$bin/cmdline.o" &&
        gcc -O2 -w -c "$made/cmdline_txt2bin.c" -o "$bin/cmdline_txt2bin.o" &&
        gcc -O2 -w -c "$schedgen/cmdline.c" -o "$bin/cmdline_schedgen.o" &&
        g++ -O2 -w -iquote "$made" "$made/txt2bin.cpp" "$bin/cmdline_txt2bin.o" -o "$bin/txt2bin" &&
        # its own headers before those of the backend, which are older
        g++ -O2 -w -iquote "$sim" -iquote "$made" "$sim/LogGOPSim.cpp" "$bin/cmdline.o" -o "$bin/LogGOPSim" &&
        g++ -O2 -w "$schedgen/schedgen.cpp" "$schedgen/process_trace.cpp" "$schedgen/buffer_element.cpp" \
            "$bin/cmdline_schedgen.o" -o "$bin/schedgen"
} >"$bin/build.log" 2>&1 || { echo "build failed: $bin/build.log" >&2; exit 1; }

cd "$root"
cargo build -q --release --locked --features mimalloc --example atlahs_2025
PATH=$bin:$(cd "${CARGO_TARGET_DIR:-target}/release/examples" && pwd):$PATH
export PATH
exec python3 -I "$root/reproductions/atlahs-2025/schedules.py" "${1:-1000}"
