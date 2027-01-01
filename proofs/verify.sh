#!/bin/sh
# SPDX-License-Identifier: MIT
#
# check what Verus proves of margay.
#
#   proofs/verify.sh
#
# fetches a pinned release of Verus into target/verus, for Linux on x86-64 or arm64. VERUS
# names another program to run in its place
set -eu

release=0.2026.12.20.7c69201

die() {
    echo "$0: $*" >&2
    exit 1
}

root=$(cd "$(dirname "$0")/.." && pwd)
place=$root/target/verus/$release
mkdir -p "$root/target/verus"
made=$(mktemp -d "$root/target/verus/XXXXXX")
trap 'rm -rf "$made"' EXIT

if [ -z "${VERUS:-}" ] && [ ! -d "$place" ]; then
    case $(uname -m) in
    x86_64)
        machine=x86
        sha256=eadaef1792343e7bb8c220d63411d228d898085f5a66bca79e15754cf443b365
        ;;
    aarch64)
        machine=arm64
        sha256=56a7e8e065e86b8fb0532f5543c7290061f8c86b0788d15df8b6a8b1f22bb8aa
        ;;
    *) die "no Verus for $(uname -m): set VERUS" ;;
    esac
    archive=verus-$release-$machine-linux.zip
    curl -sSfL -o "$made/$archive" \
        "https://github.com/verus-lang/verus/releases/download/release%2F$release/$archive"
    echo "$sha256  $made/$archive" | sha256sum -c --quiet
    unzip -q -d "$made" "$made/$archive"
    mv "$made/verus-$machine-linux" "$place"
fi

# verify: what Verus says of `part.rs`, as a crate of its own
verify() {
    echo 'mod part;' >"$made/lib.rs"
    "${VERUS:-$place/verus}" --crate-type lib "$made/lib.rs" 2>&1
}

total=0
# prove FILE COUNT: Verus proves so many functions and lemmas of a file as it is. fewer means that
# something is no longer checked
prove() {
    file=$root/$1
    cp "$file" "$made/part.rs"
    output=$(verify) || die "$1: $output"
    verified=$(printf '%s\n' "$output" |
        sed -n 's/^verification results:: \([0-9]*\) verified, 0 errors$/\1/p')
    [ -n "$verified" ] || die "$1: verus gave no result: $output"
    [ "$verified" -ge "$2" ] || die "$1: $verified verified, want $2"
    total=$((total + verified))
}

# refuse CLAIM FALSE: the theorem of the same file must fail with a false claim. it would pass if
# its premises, or what Verus takes for true, contradicted each other
refuse() {
    [ "$(grep -cF "$1" "$file")" = 1 ] || die "the theorem does not say '$1' once"
    claim=$1 false=$2 awk 'index($0, ENVIRON["claim"]) { print ENVIRON["false"]; next } 1' \
        "$file" >"$made/part.rs"
    output=$(verify) && die "the theorem holds for '$2' too"
    printf '%s\n' "$output" | grep -q "results:: $((verified - 1)) verified, 1 errors" ||
        die "with '$2' as the claim, want one error: $output"
}

prove src/kernel/bounds.rs 39
refuse 'due >= had(pass, after),' 'false,'

echo "$total verified, 0 errors"
