#!/bin/sh
# SPDX-License-Identifier: MIT
#
# have the source of another program at one commit, as it was published or with one patch.
#
#   reproductions/fetch.sh <directory> <repository> <commit> [patch]
#
# fetches it if the directory is not there. an error if what is there is anything else: another
# commit, another version of the patch, or a source file that somebody changed. a build may
# write over binary files that the repository has.
set -eu

[ $# -ge 3 ] || { sed -n '6p' "$0" >&2; exit 2; }
tree=$1 repository=$2 commit=$3 patch=${4:-}

if [ ! -e "$tree" ]; then
    trap 'rm -rf "$tree"' EXIT
    git init -q "$tree"
    git -C "$tree" fetch -q --depth 1 "$repository" "$commit"
    git -C "$tree" checkout -q FETCH_HEAD
    # some of the files end their lines with CR LF
    [ -z "$patch" ] || git -C "$tree" apply --whitespace=nowarn --ignore-whitespace "$patch"
    trap - EXIT
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# the commit with the patch in an index of its own, against the files that are there. a copy of
# the index knows which of them nobody touched
(
    export GIT_INDEX_FILE="$work/index"
    [ -e "$tree/.git" ] && [ "$(git -C "$tree" rev-parse HEAD)" = "$commit" ] &&
        cp "$(git -C "$tree" rev-parse --absolute-git-dir)/index" "$work/index" &&
        git -C "$tree" read-tree --reset HEAD &&
        { [ -z "$patch" ] || git -C "$tree" apply --cached --whitespace=nowarn --ignore-whitespace "$patch"; } &&
        git -C "$tree" diff --numstat --ignore-submodules=untracked >"$work/changes" &&
        ! grep -v '^-' "$work/changes" >&2
) || {
    echo "$tree is not $commit${patch:+ with $patch}: remove it, and it is fetched again" >&2
    exit 1
}
