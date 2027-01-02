#!/bin/bash
# counters.sh: the scenarios below, each with what the machine counts (perf stat) and where (perf record): into counters/, the programs into programs/
set -uo pipefail
mkdir -p counters programs; export CARGO_PROFILE_RELEASE_DEBUG=line-tables-only CARGO_PROFILE_BENCH_DEBUG=line-tables-only MIMALLOC_PURGE_DELAY=-1
examples="ue_1_1 ndp_2017 eqds_2022 mptcp_2011 pfabric_2013 irn_2018 reverie_2024 conweave_2023 shoal_2019"
flags=$(for e in $examples; do echo "--example $e"; done)
cargo build --release --locked --features mimalloc $flags 2>&1 | tail -3
for e in $examples; do cp target/release/examples/$e programs/; done
cargo bench --locked --features mimalloc --bench clos --no-run 2>&1 | tee build.txt | tail -1
cp "$(sed -n 's/.*Executable.*(\(.*\))/\1/p' build.txt | tail -1)" programs/clos
cm() { python3 -I -c "
n,size=$1,$2
print('Nodes',n); print('Connections',n)
for i in range(n): print(f'{i}->{(i+n//2)%n} id {i+1} start 0 size {size}')"; }
cm 1024 16000000 >m1024-16M; cm 1024 4000000 >m1024-4M; cm 8192 1000000 >m8192-1M; cm 128 40000000 >m128-40M; cm 128 600000 >m128-600k
programs/conweave_2023 flows load=80 >cw.txt 2>/dev/null
while IFS='|' read -r name command; do
    [ -n "$name" ] || continue
    echo "== $name"
    sudo perf stat -x, -e cycles:u,instructions:u,r22:u,r23:u,r24:u,r4005:u taskset -c 1 programs/$command >/dev/null 2>counters/$name.a || tail -2 counters/$name.a
    sudo perf stat -x, -e cycles:u,r03:u,r17:u,r37:u,r2d:u,r34:u taskset -c 1 programs/$command >/dev/null 2>counters/$name.b
    sudo perf stat -x, -e cycles:u,r01:u,r3a:u,r3b:u,r3d:u,r3e:u taskset -c 1 programs/$command >/dev/null 2>counters/$name.c
    for event in cycles:200003 r22:1009 r17:1009 r37:503 r4005:100003; do
        code=${event%:*} every=${event#*:}
        sudo perf record -q -e $code:u -c $every -o p.data taskset -c 1 programs/$command >/dev/null 2>&1
        sudo perf script -i p.data -F ip,sym --no-demangle 2>/dev/null | awk '{print $1}' | sort | uniq -c | sort -rn | head -6000 | gzip >counters/$name.$code.gz
        # where the program lies in memory, for its addresses
        sudo perf script -i p.data --show-mmap-events 2>/dev/null | grep -m1 "r-xp.*programs/" >counters/$name.$code.map
        sudo rm -f p.data
    done
    cat counters/$name.a counters/$name.b counters/$name.c | cut -d, -f1,3 | tr '\n' ' ' | sed "s/^/@$name /"; echo
done <<'CASES'
forwarding|clos 16 16 20000 1
ue-800|ue_1_1 16 m1024-16M gbps=800
ue-100|ue_1_1 16 m1024-4M gbps=100
ue-8192|ue_1_1 32 m8192-1M gbps=100
ndp|ndp_2017 8 m128-40M
eqds|eqds_2022 8 m128-40M seed=1
mptcp|mptcp_2011 permutation 8 m128-600k subflows=8 cc=lia from=50 until=400
dctcp|pfabric_2013 scheme=dctcp ms=20
pfabric|pfabric_2013 load=800 ms=20
phost|pfabric_2013 paper=phost-2015 scheme=phost ms=20
roce-pfc|irn_2018 fat-tree roce load=70 ms=6
irn-pfc|irn_2018 fat-tree irn load=70 ms=6
conweave|conweave_2023 fabric cw.txt lb=conweave loss=irn
reverie|reverie_2024 tcp=40
shoal|shoal_2019 nodes=128 count=2000
CASES
ls -la counters | head -20
