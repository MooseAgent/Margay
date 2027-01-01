#!/bin/sh
# SPDX-License-Identifier: MIT
#
# build uet-htsim, the simulator of the Ultra Ethernet Consortium, at one commit, and run it.
#
#   reproductions/uet-htsim.sh [arguments of htsim_uec]
#
# first run fetches it into target/uet-htsim. UET_HTSIM names another place. the program runs
# here, in the directory of the caller.
set -eu

commit=65ea315b25725df9791a5b93b61cbd6938cba0a8
root=$(cd "$(dirname "$0")/.." && pwd)
tree=${UET_HTSIM:-$root/target/uet-htsim}

"$root/reproductions/fetch.sh" "$tree" https://github.com/ultraethernet/uet-htsim "$commit"
{
    [ -e "$tree/build/Makefile" ] ||
        cmake -S "$tree/htsim/sim" -B "$tree/build" -G "Unix Makefiles" -DCMAKE_BUILD_TYPE=Release
    make -C "$tree/build" -j "$(nproc)" htsim_uec
} >"$tree/build.log" 2>&1 || { echo "build failed: $tree/build.log" >&2; exit 1; }

exec "$tree/build/datacenter/htsim_uec" "$@"
