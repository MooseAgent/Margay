# Performance

margay is 1.4x to 44x faster than htsim and 24x to 216x faster than ns-3 on the same flows. On a leaf-spine fabric at 800 Gb/s with 256 hosts it takes 28 ns per packet-hop, one packet transmitted on one link, on 1 core of an Arm Neoverse N2 and 34 ns on an AMD EPYC 7763. With 100,000 hosts it takes 36 and 43 ns. A program written by hand for this one fabric is 1.5x to 1.9x as fast. 4 threads are 2.5x to 3.2x as fast as 1 on a runner with 4 cores. A permutation of 101,306 hosts that send 500 kB each with Ultra Ethernet takes 8.7 s on 1 thread of the N2.

## Method

We measure on GitHub's runners, which anyone can use: virtual machines with 4 hardware threads and 16 GB of memory. With x86-64 these are 2 cores with 2 threads each, and with arm64 4 cores. Runners of one kind have different CPUs, so a table shows the one that most of ours had: an AMD EPYC 7763 (Zen 3, 32 KiB of L1 data cache and 512 KiB of L2 per core) and an Arm Neoverse N2 (64 KiB and 1 MiB). Speedups are ranges over all machines, which also had the EPYC 9V45 and 9V74, the Xeon 6973P-C, 6975P-C and 8573C, and the Neoverse V3.

Others use the same hosts. Interference only adds time, so we run each program 5 times in turn with the others and take the least, and a table has the median over the machines. Ratios within one machine say more than times.

margay is built with Rust 1.100.1, link-time optimization and mimalloc 3.7.3, as the [README](../README.md#installation) shows. Other simulators run as their authors ship them. Instructions and cache misses per packet-hop are counted by Cachegrind (`benches/count.sh`), with caches of 48 KiB and 2 MiB for both architectures.

The workflow `speeds` runs all of this, and `benches/page.py` makes the tables from what it saves.

To compare 2 commits of margay, `benches/compare.py` counts the instructions of both in 6 cases. Without a change in the code the counts agree to within 0.05%. Times say less, because code that lies elsewhere in memory is faster or slower by some percent. So the script links each commit several times with its functions in another order, runs all in turn, and reports the ratio of the times beside that of the first commit to itself. The workflow `performance` runs it on both architectures: for the instructions of every pull request, and by hand for times.

## Beside other simulators

The table shows the largest scenario of each reproduction. Both simulators run the same flows on 1 thread, and the time is wall-clock time of the whole program on the N2. `reproductions/times.py` runs them in turn on one core, 3 times each, and takes the least of both.

| Reproduction | Scenario | Simulator | Time | margay | Speedup, x86-64 | arm64 |
| --- | --- | --- | --- | --- | --- | --- |
| [Ultra Ethernet](../reproductions/ue-1.1/README.md) | permutation of 1,024 hosts, 2 MB each | uet-htsim | 8.9 s | 0.29 s | 20x to 30x | 18x to 33x |
| [Ultra Ethernet](../reproductions/ue-1.1/README.md) | 127:1 incast, 2 MB each | uet-htsim | 0.89 s | 0.16 s | 4.8x to 5.1x | 4.4x to 5.5x |
| [NDP](../reproductions/ndp-2017/README.md) | permutation of 432 hosts, 20 MB each | htsim | 9.3 s | 0.85 s | 6.9x to 11x | 9.9x to 11x |
| [EQDS](../reproductions/eqds-2022/README.md) | permutation of 1,024 hosts, 2 MB each | htsim | 13.1 s | 0.40 s | 22x to 32x | 20x to 35x |
| [Swift](../reproductions/swift-2020/README.md) | permutation of 1,024 hosts, 2 MB each | htsim | 4.3 s | 0.40 s | 9.2x to 12x | 9.7x to 11x |
| [MPTCP](../reproductions/mptcp-2011/README.md) | permutation of 128 hosts, 8 subflows each | htsim | 28.8 s | 19.1 s | 1.5x to 1.8x | 1.4x to 1.5x |
| [Opera](../reproductions/opera-2020/README.md) | 648 hosts at 10% load for 100 ms | opera-sim, from htsim | 89.6 s | 35.7 s | 3.0x to 3.4x | 2.4x to 2.6x |
| [pFabric](../reproductions/pfabric-2013/README.md) | 144 hosts at 80% load for 200 ms | ns-2.35 | 400 s | 14.7 s | 26x to 27x | 25x to 27x |
| [PIAS](../reproductions/pias-2015/README.md) | 144 hosts at 80% load for 100 ms | ns-2.35 | 209 s | 4.1 s | 46x to 48x | 45x to 51x |
| [ExpressPass](../reproductions/expresspass-2017/README.md) | 192 hosts at 60% load for 100 ms | ns-2.35 | 41.3 s | 2.9 s | 11x to 12x | 11x to 14x |
| [SIRD](../reproductions/sird-2025/README.md) | 144 hosts at 70% load for 10 ms | ns-2.34 | 495 s | 5.0 s | 79x to 102x | 79x to 102x |
| [pHost](../reproductions/phost-2015/README.md) | 144 hosts at 60% load for 100 ms | YAPS | 26.2 s | 5.9 s | 3.8x to 4.8x | 4.5x |
| [dcPIM](../reproductions/dcpim-2022/README.md) | 144 hosts at 60% load for 10 ms | the authors' own, from YAPS | 46.7 s | 3.4 s | 11x to 13x | 14x |
| [HPCC](../reproductions/hpcc-2019/README.md) | 320 hosts at 50% load for 2 ms | ns-3 | 141 s | 2.6 s | 44x to 50x | 45x to 56x |
| [IRN](../reproductions/irn-2018/README.md) | 128 hosts at 40% load for 2 ms | ns-3 | 21.2 s | 0.39 s | 43x to 48x | 38x to 60x |
| [ConWeave](../reproductions/conweave-2023/README.md) | 128 hosts at 80% load for 5 ms | ns-3 | 211 s | 3.5 s | 33x to 50x | 36x to 67x |
| [Reverie](../reproductions/reverie-2024/README.md) | 256 hosts at 60% load for 50 ms | ns-3 | 210 s | 4.3 s | 45x to 51x | 44x to 51x |
| [ABM](../reproductions/abm-2022/README.md) | 64 hosts at 40% load for 300 ms | ns-3 | 165 s | 0.86 s | 163x to 168x | 127x to 195x |
| [BFC](../reproductions/bfc-2022/README.md) | 128 hosts at 60% load for 4 ms | ns-3 | 81.1 s | 1.7 s | 43x to 46x | 45x to 48x |
| [InfiniFlow](../reproductions/infiniflow-2026/README.md) | 1,024 hosts, 36,317 flows in 1 ms | ns-3 | 172 s | 5.0 s | 35x to 37x | 35x to 39x |
| [CONGA](../reproductions/conga-2014/README.md) | 32 hosts at 70% load for 300 ms | ns-3 | 141 s | 1.8 s | 61x to 75x | 49x to 79x |
| [DCTCP](../reproductions/dctcp-2010/README.md) | 40 flows for 1 s at 10 Gb/s | ns-3.49 | 18.1 s | 0.18 s | 93x to 115x | 99x to 103x |
| [BBR](../reproductions/bbr-2016/README.md) | 1 flow for 60 s at 100 Mb/s, 0.01% loss | ns-3.49 | 25.6 s | 0.14 s | 163x to 216x | 180x to 190x |
| [Shoal](../reproductions/shoal-2019/README.md) | 20,000 flows between 128 nodes at 50% load | the authors' own | 155 s | 17.5 s | 5.8x to 8.2x | 7.5x to 8.9x |
| [Homa](../reproductions/homa-2018/README.md) | 144 hosts at 80% load for 50 ms, W5 | HomaSimulation, on OMNeT++ | 464 s | 3.9 s | 75x to 91x | 77x to 118x |
| [ASTRA-sim](../bindings/README.md#astra-sim) | all-reduce of 1 MB over 8 ranks | ns-3 | 0.61 s | 0.03 s | 29x to 30x | 24x to 25x |

htsim is the closest to margay in what it does for a packet, except that its TCP returns ACKs to the sender without the network, so margay simulates more packets in the runs of MPTCP. ns-3 does more: it writes real headers into byte buffers and passes them through an IP layer and a socket, so it can write capture files and talk to real hosts.

margay gains most where many ports are busy at the same time. In the incast all packets wait for one port, and it is 4.4x to 5.5x faster.

2 cases are left out as extreme. At 1% loss the run of BBR takes 457 s in ns-3 and 0.11 s in margay, because `TcpTxBuffer` of ns-3 searches the list of all segments in flight for every segment it sends. And our ns-2 script for [TCP incast](../reproductions/vasudevan-2009/README.md) spends its time polling in Tcl.

## Network size

`cargo bench --features mimalloc --bench clos` simulates a leaf-spine fabric at 800 Gb/s with 2 m cables to hosts, 50 m cables between switches, 250 ns per switch, and hosts that act on a packet after 500 ns. Every host sends one flow to a host half the fabric away, at line rate, in packets of 4 KiB that are sprayed over all spines. Each run has 20 to 40 million packet-hops. The table shows ns per packet-hop by threads.

| Hosts | Switches | CPU | 1 thread | 2 | 3 | 4 | `Sequential` |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 256 | 32 | EPYC 7763 | 34 | 19 | 19 | 16 | 282 |
|  |  | Neoverse-N2 | 28 | 17 | 13 | 10 | 236 |
| 2,048 | 96 | EPYC 7763 | 35 | 20 | 21 | 16 | 364 |
|  |  | Neoverse-N2 | 29 | 16 | 12 | 9.4 | 329 |
| 8,192 | 192 | EPYC 7763 | 40 | 24 | 25 | 20 | 612 |
|  |  | Neoverse-N2 | 33 | 20 | 14 | 10 | 423 |
| 100,000 | 1,100 | EPYC 7763 | 43 | 28 | 30 | 24 | 882 |
|  |  | Neoverse-N2 | 36 | 25 | 18 | 14 | 635 |

`Sequential` is the reference that tests compare with, a plain binary heap of all events. `Parallel` on 1 thread is 7.8x to 26x as fast.

Instructions per packet-hop do not grow with the network, but cache misses do ([below](#the-floor)), because each pass writes and reads the messages of the whole network once. The run with 8,192 hosts needs 208 MiB of memory on 1 thread and 269 MiB on 4, and that with 100,000 needs 1.6 GiB and 2.2 GiB.

4 threads are 2.5x to 3.2x as fast as 1 on the 4 cores of a runner with arm64, and 1.6x to 2.1x on the 2 cores of one with x86-64. The rest goes to headers that are copied between threads, and in small networks to waiting for the last thread. We have no measurements with more than 4 threads.

The cost also depends on the lookahead, 770 ns here, because it decides how many packets a port handles per pass. If hosts act on a packet immediately, the lookahead is 270 ns, a port handles 6 packets per pass instead of 18, and 1 thread takes 24% to 38% longer.

### Ultra Ethernet

The table shows `examples/ue_1_1.rs` with NSCC on a three-tier fat tree at 100 Gb/s. Every host sends 500 kB to the host half the network away, so every packet crosses 6 links. The times are those of the whole program with its setup.

| Hosts | Switches | CPU | 1 thread | 2 | 4 | Memory on 1 thread |
| --- | --- | --- | --- | --- | --- | --- |
| 1,024 | 320 | EPYC 7763 | 0.08 s | 0.06 s | 0.05 s | 34 MiB |
|  |  | Neoverse-N2 | 0.07 s | 0.04 s | 0.04 s | 34 MiB |
| 8,192 | 1,280 | EPYC 7763 | 0.83 s | 0.51 s | 0.42 s | 190 MiB |
|  |  | Neoverse-N2 | 0.66 s | 0.40 s | 0.24 s | 190 MiB |
| 27,648 | 2,880 | EPYC 7763 | 2.9 s | 1.8 s | 1.5 s | 632 MiB |
|  |  | Neoverse-N2 | 2.3 s | 1.4 s | 0.91 s | 632 MiB |
| 65,536 | 5,120 | EPYC 7763 | 6.8 s | 4.3 s | 3.6 s | 1.3 GiB |
|  |  | Neoverse-N2 | 5.5 s | 3.5 s | 2.2 s | 1.3 GiB |
| 101,306 | 6,845 | EPYC 7763 | 10.7 s | 6.8 s | 5.9 s | 2.3 GiB |
|  |  | Neoverse-N2 | 8.7 s | 5.5 s | 3.7 s | 2.3 GiB |

uet-htsim takes 1.8 s and 113 MiB for the first size on the N2, and 25 s and 1.8 GiB for the second.

Faster links cost less, because a port has more packets per pass: with 8,192 hosts the same traffic takes 58% to 66% of the time at 800 Gb/s. If all traffic is in one corner of the network, 2 MB from each of the first 2,048 of 8,192 hosts to another of them, as with a job on neighboring racks, 4 threads are still 2.8x to 2.9x as fast as 1 on 4 cores, and 2.0x to 2.2x on 2.

## The floor

How fast could a simulator be? `benches/floor.rs` is the same leaf-spine fabric written by hand, with arrays instead of a kernel, and without traits, trace or checksum. A port only has the time when it may send again and a FIFO of packets in flight. It orders ties as margay does, and delivers the last packet of every flow at the same picosecond. The table shows what both need per packet-hop.

| Hosts | Program | EPYC 7763, ns | Neoverse-N2, ns | Instructions, x86-64 | arm64 | L1 misses | L2 misses |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 256 | floor | 19 | 15 | 174 | 153 | 1.0 | 0.0 |
| 256 | margay | 34 | 28 | 352 | 309 | 2.5 | 1.0 |
| 2,048 | floor | 20 | 17 | 182 | 160 | 1.5 | 0.9 |
| 2,048 | margay | 35 | 29 | 350 | 307 | 2.9 | 1.7 |
| 8,192 | floor | 24 | 19 | 189 | 166 | 2.3 | 1.0 |
| 8,192 | margay | 40 | 33 | 352 | 308 | 3.1 | 1.6 |

margay takes 1.5x to 1.9x the time. Of its instructions the kernel executes 40%, hosts and their transport 30%, the ports 18%, and switches 10%. A port of margay looks up the class of a packet, makes sure that no threshold can be reached, and counts, where the floor has nothing to check. A packet with its time and its edge is 32 bytes. A switch copies it once, or twice if it is still there at the end of a visit. The floor writes 24 bytes once.

## Switch programs and shared buffers

`cargo bench --features mimalloc --bench programs` simulates the leaf-spine fabric with something more to do at every switch. The table shows ns per packet-hop on 1 thread.

| At every switch | EPYC 7763, 256 hosts | 2,048 | Neoverse-N2, 256 hosts | 2,048 |
| --- | --- | --- | --- | --- |
| nothing more | 34 | 36 | 28 | 29 |
| handle packets at egress (CSIG) | 40 | 47 | 36 | 38 |
| handle packets at ingress, and forward them | 43 | 46 | 37 | 38 |
| pick the port at ingress from a table | 41 | 45 | 34 | 36 |
| read 3 queues at ingress (DRILL) | 69 | 71 | 63 | 65 |
| hear of every packet that leaves its queue | 68 | 76 | 60 | 67 |
| share a buffer by dynamic thresholds | 35 | 36 | 30 | 30 |
| the same with PFC | 42 | 42 | 35 | 35 |
| credit-based flow control | 154 | 171 | 139 | 152 |

A program handles its events in order of time, and each port does its own work by itself, up to the time at which the program reads it. So a program pays for the ports that it reads. If it hears of every packet that leaves its queue, as BFC does, the switch does everything in one order.

A shared buffer costs little while none of its thresholds can be reached in a visit. The switch makes sure of that with a bound on the bytes that come, and goes through the visit in one order if it cannot.

With credits each packet-hop brings a CF_Update back, and a pass is as long as 2 of them take on a cable of 2 m, there and back: 120 ns if each end takes 50 ns to count credits. If that takes no time, a pass is 20 ns long with 1 or 2 events for each node, and a packet-hop takes 290 ns with 256 hosts on the N2.

## Short cycles

Passes only pay off if the lookahead is much longer than the time between the events of a node. `benches/relay.rs` is the opposite: a random graph in which every node forwards tokens on 8 edges with delays of 5 to 500 ns. With 1,000 nodes a node has 6 events per pass, and with 100,000 nodes 1 or none. On 1 thread `Parallel` is 1.7x to 5.3x as fast as `Sequential` here. A second thread gains nothing, because half of all tokens go from one thread to the other. The table shows ns per event.

| Nodes | Pending events | CPU | 1 thread | 2 | `Sequential` |
| --- | --- | --- | --- | --- | --- |
| 1,000 | 100,000 | EPYC 7763 | 62 | 62 | 261 |
|  |  | Neoverse-N2 | 66 | 66 | 293 |
| 100,000 | 1,000,000 | EPYC 7763 | 401 | 404 | 867 |
|  |  | Neoverse-N2 | 452 | 459 | 825 |

Packet networks have no such cycles if switches run port by port. If switches share a buffer or run a program that forwards, the lookahead is the delay of one link, and the cost is in between. The run of Opera above is such a case, and so is credit-based flow control.

## Long links

`benches/long.rs` connects 2 sites, each a switch with 16 hosts at 800 Gb/s, with one link and sends one flow at line rate. On a link of 1,000 km most packets are thousands of passes ahead of the far end. They wait in a timing wheel until they are about 60 passes away, which costs the difference between the rows. The table shows ns per packet-hop.

| Link, km | Passes ahead | EPYC 7763 | Neoverse-N2 |
| --- | --- | --- | --- |
| 0 | 0 | 36 | 27 |
| 1 | 6 | 32 | 25 |
| 10 | 64 | 44 | 35 |
| 100 | 649 | 49 | 38 |
| 1,000 | 6,493 | 55 | 43 |
