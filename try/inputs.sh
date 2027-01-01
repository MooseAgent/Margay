#!/bin/bash
# SPDX-License-Identifier: MIT
#
# inputs.sh DIR: the connection matrices of the cases: half the network away, so many bytes each
set -euo pipefail
cd "$1"
matrix() {
    echo "Nodes $1"
    echo "Connections $1"
    awk -v n="$1" -v bytes="$2" 'BEGIN { for (i = 0; i < n; i++) printf "%d->%d id %d start 0 size %d\n", i, (i + n / 2) % n, i + 1, bytes }'
}
matrix 128 12000000 >128.cm
matrix 8192 300000 >8192.cm
