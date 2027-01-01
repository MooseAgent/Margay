#!/bin/bash
# SPDX-License-Identifier: MIT
#
# what this machine is, and whether it counts events in hardware. result lines start with @
set -euo pipefail
lscpu | sed -nE 's/^ *(Model name|CPU\(s\)|Thread\(s\) per core|Core\(s\) per socket|L1d|L2|L3|Hypervisor vendor|NUMA node\(s\)):? +/@cpu \1: /p'
echo "@memory $(free -m | awk 'NR == 2 { print $2 }') MB, thp $(cat /sys/kernel/mm/transparent_hugepage/enabled), kernel $(uname -r)"
sudo apt-get update -q >/dev/null 2>&1 || true
sudo apt-get install -y -q valgrind >/dev/null 2>&1 && echo "@valgrind $(valgrind --version)"
sudo apt-get install -y -q linux-tools-common "linux-tools-$(uname -r)" >/dev/null 2>&1 || echo "@perf no package"
sudo sysctl -q -w kernel.perf_event_paranoid=-1 kernel.kptr_restrict=0 || true
perf=$(ls /usr/lib/linux-tools/*/perf /usr/lib/linux-tools-*/perf 2>/dev/null | head -1 || true)
[ -n "$perf" ] || perf=perf
"$perf" stat -x, -e cycles,instructions,branches,branch-misses,L1-dcache-load-misses,LLC-loads,LLC-load-misses,dTLB-load-misses,stalled-cycles-backend \
    sh -c 'i=0; while [ $i -lt 100000 ]; do i=$((i+1)); done' 2>&1 | awk -F, '{ print "@perf " $3 " " $1 }' || true
echo "PERF=$perf" >>"${GITHUB_ENV:-/dev/null}"
