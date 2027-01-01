#!/bin/bash
# SPDX-License-Identifier: MIT
#
# cases.sh <small|large> SCHEME LOADS DRAWS [OPTION ..]: the runs of one scheme, 4 at a time, into
# cases/. the options go to ns-3 as well
set -euo pipefail
cd "$(dirname "$0")/.."
size=$1; export SCHEME=$2
loads=$3 draws=$4
shift 4
export EXTRA="$*"
mkdir -p cases
run=reproductions/conga-2014/ns-3.sh
# builds it
$run "$SCHEME" 0.1 --FlowLaunchEndTime=0.001 --EndTime=0.01 >/dev/null
one() {
    local name=$1 load=$2 draw=$3 start=$SECONDS; shift 3
    local out="$SCHEME.$name.$load.$draw"
    # shellcheck disable=SC2086
    reproductions/conga-2014/ns-3.sh "$SCHEME" "$load" "$@" --draws="$draw" $EXTRA >"cases/$out" || echo "$out failed"
    echo "$out: $(grep -c FLOW "cases/$out") flows in $((SECONDS - start)) s"
}
export -f one
fabric="--serverCount=16 --spineCount=8 --leafCount=8 --FlowLaunchEndTime=0.1 --EndTime=1.5"
for draw in $(seq 0 $((draws - 1))); do
    for load in $loads; do
        case $size in
        small)
            echo "symmetric $load $draw"
            echo "asymmetric $load $draw --asymCapacity2=true"
            ;;
        large)
            echo "healthy $load $draw $fabric"
            echo "drops $load $draw $fabric --enableRandomDrop=true --randomDropRate=0.02"
            echo "hole $load $draw $fabric --blackHoleMode=1 --blackHoleSrcAddr=10.1.1.0 --blackHoleSrcMask=255.255.255.0"
            ;;
        esac
    done
done | xargs -P 4 -L 1 bash -c 'one "$@"' one
