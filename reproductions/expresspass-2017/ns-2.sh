#!/bin/sh
# SPDX-License-Identifier: MIT
#
# ExpressPass in the authors' ns-2, on the networks and the flows of
# examples/expresspass_2017.rs. prints what that does.
#
#   reproductions/expresspass-2017/ns-2.sh dumbbell <flows> [ms=20]
#   reproductions/expresspass-2017/ns-2.sh parking-lot <links> [ms=20]
#   reproductions/expresspass-2017/ns-2.sh convergence
#   reproductions/expresspass-2017/ns-2.sh fat-tree <flows> [ms=1000]
#
# all take [seed=1], [alpha=2], [w=16], [credits=8], [bytes=84] and [spread=8], and all but
# fat-tree [delay=16]. fat-tree runs for `ms` milliseconds.
# the first run fetches the simulator into target/ns2-xpass, with ns2-xpass.patch applied, and
# builds it with the packages tcl-dev, tk-dev, libotcl1-dev, libtclcl1-dev, tclcl, libx11-dev and
# libxext-dev of Debian or Ubuntu. NS2_XPASS names another place.
set -eu

commit=f4e38bcba7bd97f5c7dc80f8e2617008717d02c7
usage() {
    sed -n '7,10p' "$0" >&2
    exit 2
}
here=$(cd "$(dirname "$0")" && pwd)
root=$here/../..
tree=${NS2_XPASS:-$root/target/ns2-xpass}
network=${1:-}
case $network in
dumbbell | parking-lot | fat-tree)
    [ $# -ge 2 ] || usage
    what=$2
    shift 2
    ;;
convergence)
    what=
    shift
    ;;
*) usage ;;
esac
ms=20 seed=1 alpha=2 w=16 credits=8 bytes=84 spread=8 delay=16
case $network in
convergence) ms=22 ;;
fat-tree) ms=1000 ;;
esac
for word in "$@"; do
    case $word in
    ms=* | seed=* | alpha=* | w=* | credits=* | bytes=* | spread=* | delay=*) eval "${word%%=*}=\${word#*=}" ;;
    *) usage ;;
    esac
done

"$root/reproductions/fetch.sh" "$tree" https://github.com/kaist-ina/ns2-xpass "$commit" \
    "$here/ns2-xpass.patch"
tree=$(cd "$tree" && pwd)
if [ ! -x "$tree/ns" ]; then
    DEB_HOST_MULTIARCH=$(cc -print-multiarch)
    export DEB_HOST_MULTIARCH
    # its configure tests are C of before 1999, and it does not know the name aarch64
    (
        cd "$tree" &&
            sh ./configure --build="$(uname -m | sed s/aarch64/arm/)-linux-gnu" \
                --x-includes=/usr/include --x-libraries="/usr/lib/$DEB_HOST_MULTIARCH" \
                CFLAGS="-w -O2 -std=gnu89" CXXFLAGS="-w -O2 -fpermissive" &&
            make ns
    ) >"$tree/build.log" 2>&1 || { echo "build failed: $tree/build.log" >&2; exit 1; }
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# it writes there
mkdir "$work/outputs"
if [ "$network" = fat-tree ]; then
    cp "$what" "$work/flows"
    what=flows
fi
cd "$work"
inverse() { awk -v x="$1" 'BEGIN { print 1 / x }'; }
SEED=$seed US=$((ms * 1000)) ALPHA=$(inverse "$alpha") W=$(inverse "$w") CREDITS=$credits
BYTES=$bytes SPREAD=$spread DELAY=$delay
export SEED US ALPHA W CREDITS BYTES SPREAD DELAY
"$tree/ns" "$here/networks.tcl" "$network" ${what:+"$what"} >log 2>&1 || {
    tail -5 log >&2
    exit 1
}
case $network in
convergence) awk -v US=0 -v DELAY="$delay" -f "$here/trace.awk" trace ;;
fat-tree)
    awk 'NR == FNR { flow[NR - 1] = $0; next } $1 == "done" { print flow[$2], $4 }' flows log
    awk '$1 == "queues" { printf "a queue of a switch holds %.2f KB at most\n", $2 / 1e3 }' log >&2
    ;;
*) awk -v US="$US" -f "$here/trace.awk" trace ;;
esac
