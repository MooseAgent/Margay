#!/bin/bash
# SPDX-License-Identifier: MIT
#
# cases.sh <small|large> SCHEME: all runs of one scheme, 4 at a time, into cases/
set -euo pipefail
cd "$(dirname "$0")/.."
size=$1; export SCHEME=$2
mkdir -p cases
run=reproductions/conga-2014/ns-3.sh
# builds it
$run "$SCHEME" 0.1 --FlowLaunchEndTime=0.001 --EndTime=0.01 >/dev/null
one() {
    local name=$1 load=$2 start=$SECONDS; shift 2
    reproductions/conga-2014/ns-3.sh "$SCHEME" "$load" "$@" >"cases/$SCHEME.$name.$load" || echo "$SCHEME.$name.$load failed"
    echo "$SCHEME.$name.$load: $(grep -c FLOW "cases/$SCHEME.$name.$load") flows in $((SECONDS - start)) s"
}
export -f one
fabric="--serverCount=16 --spineCount=8 --leafCount=8 --FlowLaunchEndTime=0.1 --EndTime=1.5"
for load in 0.7 0.5 0.4 0.3; do
    case $size.$load in
    small.0.4 | small.0.7)
        echo "symmetric $load"
        echo "asymmetric $load --asymCapacity2=true"
        ;;
    large.0.3 | large.0.5 | large.0.7)
        echo "healthy $load $fabric"
        echo "drops $load $fabric --enableRandomDrop=true --randomDropRate=0.02"
        echo "hole $load $fabric --blackHoleMode=1 --blackHoleSrcAddr=10.1.1.0 --blackHoleSrcMask=255.255.255.0"
        ;;
    esac
done | xargs -P 4 -L 1 bash -c 'one "$@"' one
