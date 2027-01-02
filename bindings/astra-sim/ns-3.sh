#!/bin/sh
# SPDX-License-Identifier: MIT
#
# run one of ASTRA-sim's microbenchmarks on its own ns-3, to compare with run.sh.
#
#   bindings/astra-sim/ns-3.sh <collective> <ranks> <topology file>
#
# needs what build.sh needs and has fetched, and MPI. the first run builds ns-3. the settings
# are those of ASTRA-sim's example: no congestion control, and a window of one BDP.
set -eu

[ $# -eq 3 ] || { sed -n '6p' "$0" >&2; exit 2; }
root=$(cd "$(dirname "$0")/../.." && pwd)
tree=${ASTRA_SIM:-$root/target/astra-sim}
examples=$tree/examples
ns3=$tree/extern/network_backend/ns-3
program=$ns3/build/scratch/ns3.42-AstraSimNetwork
collective=$1 ranks=$2 topology=$(realpath "$3")

if [ ! -x "$program" ]; then
    git -C "$tree" submodule --quiet update --init --depth 1 extern/network_backend/ns-3
    # what its script `ns3` does, which Python 3.14 does not run. without -march=native, and without
    # fused multiply and add, so that every machine computes the same
    (cmake -S "$ns3" -B "$ns3/cmake-cache" -DCMAKE_BUILD_TYPE=release -DNS3_MPI=ON \
        -DNS3_ASSERT=OFF -DNS3_LOG=OFF -DNS3_WARNINGS_AS_ERRORS=OFF \
        -DCMAKE_CXX_FLAGS=-ffp-contract=off &&
        cmake --build "$ns3/cmake-cache" --target scratch_AstraSimNetwork -j "$(nproc)") \
        >"$ns3/build.log" 2>&1 || { echo "build failed: $ns3/build.log" >&2; exit 1; }
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
# no flows and no nodes to trace. it wants the files
echo 0 >flows
echo 0 >traced
tr -d '\r' <"$ns3/scratch/config/config_clos.txt" | sed -E "
    s|^TOPOLOGY_FILE .*|TOPOLOGY_FILE $topology|
    s|^FLOW_FILE .*|FLOW_FILE flows|
    s|^TRACE_FILE .*|TRACE_FILE traced|
    s|^(.*_FILE) \.\..*/|\1 |
    s|^ENABLE_TRACE .*|ENABLE_TRACE 0|" >config
"$program" \
    --workload-configuration="$examples/workload/microbenchmarks/$collective/${ranks}npus_1MB/$collective" \
    --system-configuration="$examples/system/native_collectives/Ring_4chunks.json" \
    --remote-memory-configuration="$examples/remote_memory/analytical/no_memory_expansion.json" \
    --logical-topology-configuration="$examples/network/ns3/sample_${ranks}nodes_1D.json" \
    --comm-group-configuration=empty --network-configuration=config >out
awk '/Wall time/ { print $NF }' out | sort -n | uniq -c
