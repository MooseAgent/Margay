#!/bin/bash
# SPDX-License-Identifier: MIT
#
# perf.sh: the versions in try/versions against the first of them, on this machine. a line there: a
# name, and a commit. a line in try/cases: a name, a program, and its arguments, apart by `|`
#
# what makes the numbers comparable:
# - runners differ in CPU, caches and neighbors. a time is compared within one job only, and between
#   jobs its ratio to that of the first version
# - where code lies in memory changes its time by some percent, which is what we look for. so each
#   version is linked LAYOUTS times with its functions in another order (Mytkowicz et al., ASPLOS
#   2009, and Curtsinger and Berger, ASPLOS 2013), and the interval is over layouts
# - all programs run in turn, each at every place of a round, so a slow minute hits all of them
# - the first version is there twice with different layouts. its ratio to itself is what the method
#   cannot tell from nothing
# result lines start with @
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
layouts=${LAYOUTS:-6} rounds=${ROUNDS:-4} work=${WORK:-/tmp/perf}
mkdir -p "$work/bin"
[ -z "${CI:-}" ] || "$here/machine.sh"

perf=$(ls /usr/lib/linux-tools/*/perf /usr/lib/linux-tools-*/perf 2>/dev/null | head -1 || true)
[ -n "$perf" ] || perf=$(command -v perf || true)
events=cycles:u,instructions:u,branch-misses:u,L1-dcache-load-misses:u
counts=
[ -z "$perf" ] || counts=$("$perf" stat -x, -e "$events" true 2>&1 | grep -c '^[0-9]' || true)
if [ "${counts:-0}" -lt 4 ]; then
    perf=
    echo "@counters none"
fi

# Rust links with lld on x86-64 alone, and only lld can shuffle
lld=()
if [ "$(uname -m)" != x86_64 ]; then
    dir=$(find "$(rustc --print sysroot)" -type d -name gcc-ld | head -1)
    [ -n "$dir" ] || sudo apt-get install -y -q lld >/dev/null
    lld=(-C link-arg=-fuse-ld=lld ${dir:+-C "link-arg=-B$dir"})
fi

# compiles a program of SOURCE, and leaves the command that links it in $link and its output in $out
compile() {
    local source=$1 program=$2 what log
    what=(--example "$program" --release)
    [ ! -e "$source/benches/$program.rs" ] || what=(--bench "$program" --profile bench)
    log=$work/log
    (cd "$source" && CARGO_TARGET_DIR=$work/target/$(basename "$source") \
        cargo rustc --locked --features mimalloc "${what[@]}" -- \
        "${lld[@]}" -C save-temps -C strip=none --print link-args) >"$log" 2>&1 </dev/null || {
        grep -A9 '^error' "$log" | sed 's/^/@build /'
        return 1
    }
    link=$(grep '^LC_ALL="C" PATH=' "$log" | tail -1)
    out=$(sed -E 's/.*"-o" "([^"]*)".*/\1/' <<<"$link")
    [ -n "$link" ] && [ -e "$out" ]
}

# links it with layouts for NAME, whose seeds begin after FIRST
arrange() {
    local name=$1 first=$2 program=$3 layout to
    for ((layout = 1; layout <= layouts; layout++)); do
        to=$work/bin/$name.$layout.$program
        eval "${link/"\"-o\" \"$out\""/"\"-o\" \"$to\" \"-Wl,--shuffle-sections=.text*=$((first + layout))\""}"
    done
}

mapfile -t programs < <(cut -d'|' -f2 "$here/cases" | tr -d ' ' | sort -u)
names=()
while read -r name commit; do
    source=$work/src-$name
    [ -e "$source" ] || git -C "$root" worktree add -f -q --detach "$source" "$commit"
    for program in "${programs[@]}"; do
        compile "$source" "$program"
        arrange "$name" 0 "$program"
        [ ${#names[@]} -gt 0 ] || arrange "$name-again" 1000 "$program"
    done
    [ ${#names[@]} -gt 0 ] && names+=("$name") || names=("$name" "$name-again")
done <"$here/versions"
"$here/inputs.sh" "$work"

# time in ns, and events, of a program with its arguments
once() {
    local start end run=()
    [ -z "$perf" ] || run=("$perf" stat -x, -e "$events" -o "$work/events")
    start=$(date +%s%N)
    "${run[@]}" "$@" >/dev/null 2>"$work/errors"
    end=$(date +%s%N)
    printf '%s' $((end - start))
    [ -z "$perf" ] || awk -F, '/^[0-9]/ { printf " %s", $1 }' "$work/events"
    echo
}

cd "$work"
while IFS='|' read -r case program args; do
    case=$(xargs <<<"$case") program=$(xargs <<<"$program")
    all=()
    for ((layout = 1; layout <= layouts; layout++)); do
        for name in "${names[@]}"; do all+=("$name.$layout"); done
    done
    # the first run of each does not count
    for ((round = 0; round <= rounds; round++)); do
        for ((i = 0; i < ${#all[@]}; i++)); do
            one=${all[$(((i + round * 7) % ${#all[@]}))]}
            # shellcheck disable=SC2086
            line=$(once "bin/$one.$program" $args </dev/null)
            [ "$round" = 0 ] || echo "$case|$one|$line" >>raw
        done
    done
done <"$here/cases"
sed 's/^/@raw /' raw
python3 "$here/ratios.py" raw "${names[@]}" | sed 's/^/@ratio /'
