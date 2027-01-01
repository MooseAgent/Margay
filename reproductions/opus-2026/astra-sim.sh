#!/bin/sh
# SPDX-License-Identifier: MIT
#
# the training iteration of Figure 12 of Opus in the simulator of its authors: ASTRA-sim, with
# circuits that change.
#
#   reproductions/opus-2026/astra-sim.sh <delay> [provision]
#
# delay: until a new circuit has light, in seconds. prints the time of the iteration in ns. with
# OPUS_WAKES=1 in the environment a GPU hears at once that its group is ready (opus.patch). first
# run fetches Opus into target/opus (600 MB), builds the simulator and generates the workload.
# needs cmake, protobuf 3.21, and as PYTHON a python3 with numpy, sympy, graphviz, pandas, tqdm,
# pyyaml and protobuf 5.28.2.
set -eu

commit=9f9e9874c501579686ef0022eb773a773517f242
case ${2:-provision} in provision) ;; *) set -- ;; esac
[ $# -ge 1 ] && [ $# -le 2 ] || { sed -n '7p' "$0" >&2; exit 2; }
delay=$1 provision=${2:-}
root=$(cd "$(dirname "$0")/../.." && pwd)
tree=${OPUS:-$root/target/opus} python=${PYTHON:-python3}

"$root/reproductions/fetch.sh" "$tree" https://github.com/opusfabric/Opus "$commit" \
    "$root/reproductions/opus-2026/opus.patch"
backend=$tree/simulation/reconfig_backend out=$tree/out
mkdir -p "$out"
{
    cmake -S "$backend/build/astra_analytical" -B "$backend/build/astra_analytical/build" \
        -DCMAKE_BUILD_TYPE=Release -DBUILDTARGET=all -DCMAKE_CXX_FLAGS='-include cstdint'
    cmake --build "$backend/build/astra_analytical/build" --parallel "$(nproc)" \
        --target AstraSim_Analytical_Reconfigurable
} >"$out/make.log" 2>&1 || { echo "the build failed: $out/make.log" >&2; exit 1; }

# 4 replicas, 4 pipeline stages and 8 GPUs in a server. links of 50 GiB/s between servers
if [ ! -e "$out/schedules.txt" ]; then
    {
        (cd "$tree/simulation/symbolic_tensor_graph" && "$python" main.py --output_dir "$out" \
            --output_name workload.%d.et --dp 4 --pp 4 --tp 8 --ep 1 --micro_batch -1 --batch 256 \
            --weight_sharded 0 --seq 4096 --num_stacks 96 --mixed_precision 1) &&
            (cd "$out" && "$python" "$backend/examples/helpers/topo_gen_pp_split.py" \
                4 8 4 50 450 50 true fg-pp)
    } >"$out/generate.log" 2>&1 || {
        rm -f "$out/schedules.txt"
        echo "no workload: $out/generate.log" >&2
        exit 1
    }
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
# the simulator writes into it
mkdir log
cat >network.yml <<END
topology: [ FullyConnected ]
npus_count: [ 128 ]
bandwidth: [ 25 ]
latency: [ 936.25 ]
reconfig_time: [ $("$python" -c 'import sys; print(float(sys.argv[1]) * 1e9)' "$delay") ]
END
run() {
    "$backend/build/astra_analytical/build/bin/AstraSim_Analytical_Reconfigurable" \
        --workload-configuration="$out/workload" \
        --system-configuration="$backend/examples/stg-template/system.json" \
        --remote-memory-configuration="$backend/examples/stg-template/remote_memory.json" \
        --network-configuration=network.yml --comm-group-configuration="$out/workload.json" \
        --circuit-schedules="$out/schedules.txt" "$@" >output 2>errors ||
        { tail -5 errors >&2; exit 1; }
}
ulimit -n 1024
run
if [ -n "$provision" ]; then
    # which operations begin a phase, from the run without it
    "$python" "$backend/examples/helpers/trace_parser.py" output >parser
    run --provision-config=rank_comm_groups.yaml
fi
# all of them
[ "$(grep -c 'sys\[[0-9]*\] finished' output)" = 128 ] ||
    { echo "a GPU did not come to its end" >&2; exit 1; }
grep -o 'finished, [0-9]* cycles' output | sort -t' ' -k2,2n | tail -1 | cut -d' ' -f2
