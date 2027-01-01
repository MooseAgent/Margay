#!/bin/sh
# SPDX-License-Identifier: MIT
#
# the iteration of examples/mixnet_2025.rs in the simulator of MixNet's authors.
#
#   reproductions/mixnet-2025/htsim.sh <mixnet or fattree> <Gb/s> [layers] [expert] [attention]
#
# layers: 4. expert and attention: what they compute in the forward pass, 52 and 12 ms. prints the
# time of the iteration in ms. with MIXNET_CORRECTED=1 in the environment DCTCP reduces its window
# only for marks (mixnet.patch). first run fetches the simulator into target/mixnet-htsim and the
# library that reads its task graphs into target/flatbuffers, and builds it.
set -eu

commit=bedf6e02711e905c73fab4eac27beaee7877ae89
flatbuffers=595bf0007ab1929570c7671f091313c8fc20644e
[ $# -ge 2 ] && [ $# -le 5 ] || { sed -n '6p' "$0" >&2; exit 2; }
fabric=$1 gbps=$2 layers=${3:-4} expert=${4:-52} attention=${5:-12}
root=$(cd "$(dirname "$0")/../.." && pwd)
tree=${MIXNET_HTSIM:-$root/target/mixnet-htsim} library=${FLATBUFFERS:-$root/target/flatbuffers}
case $fabric in
    # a server has 8 NICs, and 6 of them are at the circuit switch
    mixnet) set -- -rtt 1000 -rdelay 25 -dp_degree 2 -tp_degree 8 -pp_degree 1 -ep_degree 8 ;;
    fattree) set -- -rttnet 1000 -rttrack 1000 ;;
    *) echo "no $fabric: mixnet or fattree" >&2; exit 2 ;;
esac

"$root/reproductions/fetch.sh" "$tree" https://github.com/mixnet-project/mixnet-htsim "$commit" \
    "$root/reproductions/mixnet-2025/mixnet.patch"
"$root/reproductions/fetch.sh" "$library" https://github.com/google/flatbuffers "$flatbuffers"
clos=$tree/src/clos
# their makefiles do not optimize
flags="-std=c++17 -O2 -I$clos -I$clos/datacenter -I$library/include"
{
    make -C "$clos" -j"$(nproc)" CFLAGS="$flags" lib &&
        make -C "$clos/datacenter" -j"$(nproc)" CFLAGS="$flags" "htsim_tcp_$fabric" &&
        c++ -std=c++20 -O1 -I"$clos" -I"$library/include" -o "$tree/graph" \
            "$root/reproductions/mixnet-2025/graph.cc"
} >"$tree/build.log" 2>&1 || { echo "the build failed: $tree/build.log" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
"$tree/graph" "$work/graph" "$layers" "$expert" "$attention"
# as the authors' scripts have them. a queue has room for 10,000 packets
"$clos/datacenter/htsim_tcp_$fabric" -simtime 3600.1 -flowfile "$work/graph" \
    -speed $((gbps * 1000)) -nodes 128 -ssthresh 10000 -q 10000 "$@" \
    -weightmatrix "$tree/test/num_global_tokens_per_expert.txt" -logdir "$work/log" \
    >"$work/out" 2>"$work/errors" || { tail -n 5 "$work/errors" >&2; exit 1; }
# it ends by itself once all operations have
grep -q 'finished one iter' "$work/errors" || { echo "the iteration did not end" >&2; exit 1; }
awk '$1 == "FinalFinish" { printf "%.3f\n", $2 / 1e9; exit }' "$work/log/fct_util_out.txt"
