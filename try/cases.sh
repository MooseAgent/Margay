#!/bin/bash
# SPDX-License-Identifier: MIT
#
# cases.sh <small|large|full> SCHEME LOADS CONDITIONS DRAWS [OPTION ..]: the runs of one scheme in
# ns3-load-balance into cases/. Hermes (TLB) has the options of the authors' script
# bootstrap-tlb-simulation4.sh. full is the length of the runs there, 2 s of flows and the end after
# 7 s, and has the RTO and the pauses between flowlets of the paper
set -euo pipefail
cd "$(dirname "$0")/.."
export size=$1 SCHEME=$2
loads=$3 conditions=$4 draws=$5
shift 5
export EXTRA="$*"
[ "$SCHEME" != TLB ] || EXTRA="--TLBRunMode=12 --TLBSmooth=true --TLBProbingEnable=true --TLBMinRTT=63 --TLBT1=66 --TLBRerouting=true --TLBProbingInterval=500 --TLBBetterPathRTT=100 --TLBHighRTT=180 --TLBS=640000 --quantifyRTTBase=10 $EXTRA"
mkdir -p cases
run=reproductions/conga-2014/ns-3.sh
[ "$size" != full ] || EXTRA="$EXTRA --rto=10 --congaFlowletTimeout=150 --letFlowFlowletTimeout=150"
# builds it
$run "$SCHEME" 0.1 --FlowLaunchEndTime=0.001 --EndTime=0.01 >/dev/null
one() {
    local load=$1 condition=$2 draw=$3 start=$SECONDS words=()
    local out="$SCHEME.$condition.$load.$draw"
    case $size in
    small) ;;
    large) words=(--serverCount=16 --spineCount=8 --leafCount=8 --FlowLaunchEndTime=0.1 --EndTime=1.5) ;;
    full) words=(--serverCount=16 --spineCount=8 --leafCount=8 --FlowLaunchEndTime=2 --EndTime=7) ;;
    esac
    # other flows for each run of full, and the same ones with other random numbers otherwise
    if [ "$size" = full ]; then words+=("--randomSeed=$((21 + draw))"); else words+=("--draws=$draw"); fi
    case $condition in
    symmetric | none) ;;
    asymmetric) words+=(--asymCapacity2=true) ;;
    slow) words+=(--asymCapacity=true --asymCapacityPoss=20) ;;
    drops) words+=(--enableRandomDrop=true --randomDropRate=0.02) ;;
    hole) words+=(--blackHoleMode=1 --blackHoleSrcAddr=10.1.1.0 --blackHoleSrcMask=255.255.255.0) ;;
    # 7 of 16 hosts of the first rack: the mask that the README has
    half) words+=(--blackHoleMode=1 --blackHoleSrcAddr=10.1.1.0 --blackHoleSrcMask=255.255.255.240) ;;
    esac
    # shellcheck disable=SC2086
    reproductions/conga-2014/ns-3.sh "$SCHEME" "$load" $EXTRA "${words[@]}" >"cases/$out" || echo "$out failed"
    echo "@time $out: $(grep -c FLOW "cases/$out") flows in $((SECONDS - start)) s, $(free -m | awk 'NR == 2 { print $3 }') MB used"
}
export -f one
for draw in $(seq 0 $((draws - 1))); do
    for condition in $conditions; do
        for load in $loads; do echo "$load $condition $draw"; done
    done
done | xargs -P 4 -L 1 bash -c 'one "$@"' one
