#!/bin/sh
# SPDX-License-Identifier: MIT
#
# run a program of this directory against ns-3 at one commit.
#
#   reproductions/ns-3.sh <file.cc | file.patch> [arguments of the program]
#
# file.cc: compiled as it is.
# file.patch: applied to a copy of the ns-3 file its "--- a/" line names.
# first run fetches ns-3 into target/ns-3 and builds it. NS3 names another place. NS3_PATCH is
# a patch for ns-3 itself, which then has a directory of its own.
# program runs in target/reproductions/<name>, where its files land.
set -eu

commit=418210e8914e9f6bcb5cddbcc94a2cecb7853b68 # ns-3.49
modules="core;network;internet;point-to-point;traffic-control;applications"

[ $# -ge 1 ] || { sed -n '4,6p' "$0" >&2; exit 2; }
root=$(cd "$(dirname "$0")/.." && pwd)
patch=${NS3_PATCH:+$(realpath "$NS3_PATCH")}
as=${patch:+-$(basename "$patch" .patch)}
ns3=${NS3:-$root/target/ns-3$as}
file=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
shift

"$root/reproductions/fetch.sh" "$ns3" https://github.com/nsnam/ns-3-dev-git "$commit" "$patch"

if [ ! -e "$ns3/cmake-cache/build.ninja" ]; then
    cmake -S "$ns3" -B "$ns3/cmake-cache" -G Ninja -DCMAKE_BUILD_TYPE=release \
        -DCMAKE_CXX_FLAGS=-ffp-contract=off -DNS3_NATIVE_OPTIMIZATIONS=ON \
        -DNS3_ENABLED_MODULES="$modules" >"$ns3/configure.log" 2>&1 ||
        { echo "cmake failed: $ns3/configure.log" >&2; exit 1; }
fi
ninja -C "$ns3/cmake-cache" >"$ns3/build.log" 2>&1 || { echo "ninja failed: $ns3/build.log" >&2; exit 1; }

name=$(basename "$(dirname "$file")")-$(basename "$file" | sed 's/\.[a-z]*$//')$as
work=$root/target/reproductions/$name
mkdir -p "$work"

if [ ! "$work/program" -nt "$file" ]; then
    case $file in
    *.patch)
        from=$(sed -n 's|^--- a/||p' "$file" | head -n 1)
        patch -s -o "$work/program.cc" "$ns3/$from" "$file"
        source=$work/program.cc
        ;;
    *) source=$file ;;
    esac
    # shellcheck disable=SC2046 # one word a library
    g++ -O3 -DNDEBUG -std=c++23 -march=native -ffp-contract=off -I "$ns3/build/include" \
        "$source" -o "$work/program" \
        -L "$ns3/build/lib" -Wl,-rpath,"$ns3/build/lib" \
        $(ls "$ns3/build/lib" | sed -n 's/^lib\(ns3.*\)\.so$/-l\1/p')
fi

cd "$work"
exec ./program "$@"
