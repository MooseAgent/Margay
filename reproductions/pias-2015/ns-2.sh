#!/bin/sh
# SPDX-License-Identifier: MIT
#
# PIAS, and what its paper compares with, in the authors' ns-2, on the flows of
# examples/pfabric_2013.rs.
#
#   reproductions/pias-2015/ns-2.sh <flows> [scheme=pias] [workload=web-search] [load=600] [paper=pias-2015]
#
# flows: a file that the example wrote with write=. scheme: pias, dctcp or l2dct, or pfabric,
# or las: pFabric by the bytes that a flow has sent. paper=pfabric-2013 has the parameters of
# that paper, for pfabric and dctcp. prints the number of each flow and its flow completion
# time in ns, as the example does with each=1, and before that what was dropped.
# the code of pFabric in this ns-2 is that of its authors. their scripts turn the probe mode
# on after 5 timeouts, but the code never reads that. PROBE=5 has it.
# the first run fetches ns-2.35 into target/ns2-xpass, where expresspass-2017/ns-2.sh has it
# too, and the code of PIAS into target/pias-ns2, and builds the two in target/ns2-pias. that
# needs the packages tcl-dev, tk-dev, libotcl1-dev, libtclcl1-dev, tclcl, libx11-dev and
# libxext-dev of Debian or Ubuntu. NS2_XPASS, PIAS_NS2 and NS2_PIAS name other places.
set -eu

usage() {
    sed -n '6p' "$0" >&2
    exit 2
}
[ $# -ge 1 ] || usage
flows=$1
shift
scheme=pias workload=web-search load=600 paper=pias-2015
for word in "$@"; do
    case $word in
    scheme=* | workload=* | load=* | paper=*) eval "${word%%=*}=\${word#*=}" ;;
    *) usage ;;
    esac
done
AFTER='' MARK=10000
case $paper/$scheme in
pias-2015/pfabric | pias-2015/las) HOST=0.00002 FIRST=70 QUEUE=140 RTO=0.00025 ;;
pias-2015/pias | pias-2015/dctcp | pias-2015/l2dct)
    HOST=0.00002 FIRST=70 QUEUE=240 RTO=0.002 MARK=65
    ;;
pfabric-2013/pfabric) HOST=0.0000025 FIRST=12 QUEUE=24 RTO=0.000045 ;;
pfabric-2013/dctcp) HOST=0.0000025 FIRST=12 QUEUE=150 RTO=0.0002 MARK=15 ;;
*) usage ;;
esac
# their scripts/run_pias_dctcp.py and run_pias_vl2.py
if [ "$scheme" = pias ]; then
    case $workload/$load in
    web-search/500) AFTER='1059 1412 1643 1869 2008 2115 2184' ;;
    web-search/600) AFTER='956 1381 1718 2028 2297 2551 2660' ;;
    web-search/700) AFTER='999 1305 1564 1763 1956 2149 2309' ;;
    web-search/800) AFTER='909 1329 1648 1960 2143 2337 2484' ;;
    web-search/900) AFTER='759 1132 1456 1737 2010 2199 2325' ;;
    data-mining/500) AFTER='805 1106 1401 10693 11970 21162 22272' ;;
    data-mining/600) AFTER='840 1232 1617 11950 12238 21494 25720' ;;
    data-mining/700) AFTER='907 1301 1619 12166 12915 21313 26374' ;;
    data-mining/800) AFTER='745 1083 1391 13689 14936 21149 27245' ;;
    data-mining/900) AFTER='750 1083 1416 13705 14952 21125 28253' ;;
    *) usage ;;
    esac
fi

here=$(cd "$(dirname "$0")" && pwd)
root=$here/../..
xpass=${NS2_XPASS:-$root/target/ns2-xpass}
pias=${PIAS_NS2:-$root/target/pias-ns2}
tree=${NS2_PIAS:-$root/target/ns2-pias}
"$root/reproductions/fetch.sh" "$pias" https://github.com/HKUST-SING/PIAS-NS2 \
    5fb5867c229372c2310b0c197cbe757af83b66c4
if [ ! -x "$tree/ns" ]; then
    "$root/reproductions/fetch.sh" "$xpass" https://github.com/kaist-ina/ns2-xpass \
        f4e38bcba7bd97f5c7dc80f8e2617008717d02c7 "$here/../expresspass-2017/ns2-xpass.patch"
    rm -rf "$tree"
    git -c advice.detachedHead=false clone -q "$xpass" "$tree"
    pias=$(cd "$pias" && pwd)
    DEB_HOST_MULTIARCH=$(cc -print-multiarch)
    export DEB_HOST_MULTIARCH
    (
        cd "$tree" &&
            git apply --ignore-whitespace "$here/../expresspass-2017/ns2-xpass.patch" &&
            # it is for ns-2.34. tcp/ comes whole, and the rest is not needed
            tr -d '\r' <"$pias/pFabric.patch" >pfabric.patch &&
            git apply -p2 -C1 --ignore-whitespace --include='common/*' \
                --include='queue/drop-tail.*' --include='tcl/lib/ns-default.tcl' pfabric.patch &&
            cp "$pias"/tcp/* tcp/ &&
            cp "$pias"/queue/* queue/ &&
            git apply --ignore-whitespace "$here/ns2-pias.patch" &&
            # its configure tests are C of before 1999, and it does not know the name aarch64
            sh ./configure --build="$(uname -m | sed s/aarch64/arm/)-linux-gnu" \
                --x-includes=/usr/include --x-libraries="/usr/lib/$DEB_HOST_MULTIARCH" \
                CFLAGS="-w -O2 -std=gnu89" CXXFLAGS="-w -O2 -fpermissive" &&
            make ns
    ) >"$tree.log" 2>&1 || { echo "build failed: $tree.log" >&2; exit 1; }
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
LIB=$pias/scripts/tcp-common-opt.tcl SCHEME=$scheme PROBE=${PROBE:-0}
export LIB SCHEME AFTER HOST FIRST QUEUE MARK RTO PROBE
"$tree/ns" "$here/leaf-spine.tcl" "$flows" "$work/out" >"$work/log" 2>&1 || {
    tail -5 "$work/log" >&2
    exit 1
}
grep '^dropped' "$work/log" >&2
awk '{ printf "%d %.0f\n", $1, $2 * 1e9 }' "$work/out" | sort -n
