# Performance

margay is 1.4x to 36x faster than htsim and 42x to 199x faster than ns-3 on the same flows. On a leaf-spine fabric at 800 Gb/s it takes 24 ns per packet-hop, one packet transmitted on one link, with 256 hosts and 48 ns with 100,000 hosts on 1 thread. On 2 threads it takes 14 and 34 ns. A program written by hand for this one fabric takes 14 to 22 ns. A switch program adds 4 to 25 ns, and a shared buffer 1 to 6 ns. A permutation of 101,306 hosts that send 500 kB each with Ultra Ethernet takes 11.7 s on 1 thread.

## Method

The machine is a cloud VM with 2 cores (Intel Xeon, 2.3 GHz, 48 KiB of L1 data cache and 2 MiB of L2 per core). margay is built with Rust 1.100.1, link-time optimization and mimalloc 3.7.3, as the [README](../README.md#installation) shows. Other simulators run as their authors ship them.

We share the machine with others, and run times on it vary by 10% to 50%. Interference only adds time, so we report the least of 6 runs of margay, and of 2 to 6 runs of the other simulator. To compare 2 builds of margay we run the benchmarks `clos` and `ndp` of both in turn and compare medians (`benches/turns.sh`), or count instructions and cache misses with Cachegrind (`benches/count.sh`).

## Beside other simulators

The table shows the largest scenario of each reproduction. Both simulators run the same flows on 1 thread, and the time is wall-clock time of the whole program. The last column is the range of the speedup over all scenarios that we timed.

| Reproduction | Scenario | Simulator | Time | margay | Speedup | Range |
| --- | --- | --- | --- | --- | --- | --- |
| [Ultra Ethernet](../reproductions/ue-1.1/README.md) | permutation of 1,024 hosts, 2 MB each | uet-htsim | 9.5 s | 0.29 s | 33x | 4.4x to 36x |
| [NDP](../reproductions/ndp-2017/README.md) | permutation of 432 hosts, 20 MB each | htsim | 9.3 s | 0.85 s | 11x | 7.4x to 11x |
| [EQDS](../reproductions/eqds-2022/README.md) | permutation of 1,024 hosts, 2 MB each | htsim | 14.0 s | 0.41 s | 34x | 34x |
| [Swift](../reproductions/swift-2020/README.md) | permutation of 1,024 hosts, 2 MB each | htsim | 4.3 s | 0.34 s | 13x | 3.2x to 29x |
| [MPTCP](../reproductions/mptcp-2011/README.md) | permutation of 128 hosts, 8 subflows each | htsim | 20.3 s | 14.6 s | 1.4x | 1.4x to 1.5x |
| [Opera](../reproductions/opera-2020/README.md) | 648 hosts at 10% load for 100 ms | opera-sim, from htsim | 83.3 s | 23.8 s | 3.5x | 3.5x to 11x |
| [pFabric](../reproductions/pfabric-2013/README.md) | 144 hosts at 80% load for 200 ms | ns-2.35 | 351 s | 11.7 s | 30x | 30x |
| [PIAS](../reproductions/pias-2015/README.md) | 144 hosts at 80% load for 100 ms | ns-2.35 | 180 s | 3.9 s | 46x | 46x |
| [pHost](../reproductions/phost-2015/README.md) | 144 hosts at 60% load for 100 ms | YAPS | 21.8 s | 5.3 s | 4.1x | 3.9x to 4.1x |
| [dcPIM](../reproductions/dcpim-2022/README.md) | 144 hosts at 60% load for 10 ms | the authors' own, from YAPS | 36.2 s | 3.2 s | 11x | 11x |
| [ExpressPass](../reproductions/expresspass-2017/README.md) | 192 hosts at 60% load for 100 ms | ns-2.35 | 26.1 s | 2.3 s | 11x | 11x |
| [SIRD](../reproductions/sird-2025/README.md) | 144 hosts at 70% load for 10 ms | ns-2.34 | 539 s | 4.9 s | 110x | 110x |
| [Router buffers](../reproductions/appenzeller-2004/README.md) | 400 TCP flows for 400 s at 155 Mb/s | ns-2.35 | 11.7 s | 1.4 s | 8.6x | 7.3x to 8.6x |
| [HPCC](../reproductions/hpcc-2019/README.md) | 320 hosts at 50% load for 2 ms | ns-3 | 88.8 s | 2.0 s | 45x | 45x to 63x |
| [IRN](../reproductions/irn-2018/README.md) | 128 hosts at 40% load for 2 ms | ns-3 | 18.0 s | 0.33 s | 55x | 52x to 55x |
| [ConWeave](../reproductions/conweave-2023/README.md) | 128 hosts at 80% load for 5 ms | ns-3 | 182 s | 3.4 s | 53x | 42x to 113x |
| [Reverie](../reproductions/reverie-2024/README.md) | 256 hosts at 60% load for 50 ms | ns-3 | 307 s | 5.2 s | 59x | 59x |
| [BFC](../reproductions/bfc-2022/README.md) | 128 hosts at 60% load for 4 ms | ns-3 | 116 s | 1.4 s | 83x | 55x to 83x |
| [InfiniFlow](../reproductions/infiniflow-2026/README.md) | 1,024 hosts, 36,317 flows in 1 ms | ns-3 | 235 s | 5.5 s | 43x | 43x |
| [ABM](../reproductions/abm-2022/README.md) | 64 hosts at 40% load for 300 ms | ns-3 | 142 s | 1.0 s | 137x | 137x to 156x |
| [CONGA](../reproductions/conga-2014/README.md) | 32 hosts at 70% load for 300 ms | ns-3 | 122 s | 1.6 s | 75x | 61x to 75x |
| [DCTCP](../reproductions/dctcp-2010/README.md) | 40 flows for 1 s at 10 Gb/s | ns-3.49 | 13.8 s | 0.13 s | 103x | 103x |
| [BBR](../reproductions/bbr-2016/README.md) | 1 flow for 60 s at 100 Mb/s, 0.01% loss | ns-3.49 | 20.1 s | 0.10 s | 199x | 70x to 199x |
| [ASTRA-sim](../bindings/README.md#astra-sim) | all-gather of 1 MB, 16 ranks | ns-3 | 6.9 s | 0.04 s | 164x | 135x to 182x |
| [Homa](../reproductions/homa-2018/README.md) | 144 hosts at 80% load for 50 ms, W5 | HomaSimulation, on OMNeT++ | 321 s | 3.5 s | 93x | 90x to 141x |

htsim is the closest to margay in what it does for a packet, except that its TCP returns ACKs to the sender without the network, so margay simulates more packets in the runs of MPTCP. ns-3 does more: it writes real headers into byte buffers and passes them through an IP layer and a socket, so it can write capture files and talk to real hosts.

The range leaves out 2 extreme cases. At 1% loss the run of BBR takes 457 s in ns-3 and 0.11 s in margay, because `TcpTxBuffer` of ns-3 searches the list of all segments in flight for every segment it sends. And our ns-2 script for [TCP incast](../reproductions/vasudevan-2009/README.md) spends its time polling in Tcl.

On 2 threads the runs of Ultra Ethernet, NDP and Opera take 0.15 s, 0.44 s and 15.3 s.

## Network size

`cargo bench --features mimalloc --bench clos` simulates a leaf-spine fabric at 800 Gb/s with 2 m cables to hosts, 50 m cables between switches, 250 ns per switch, and hosts that act on a packet after 500 ns. Every host sends one flow to a host half the fabric away, at line rate, in packets of 4 KiB that are sprayed over all spines. Each run has 20 to 40 million packet-hops.

| Hosts | Switches | 1 thread, ns per packet-hop | 2 threads | `Sequential` |
| --- | --- | --- | --- | --- |
| 256 | 32 | 24 | 14 | 200 |
| 2,048 | 96 | 25 | 14 | 425 |
| 8,192 | 192 | 42 | 24 | 846 |
| 100,000 | 1,100 | 48 | 34 | 1,210 |

`Sequential` is the reference that tests compare with, a plain binary heap of all events.

Instructions per packet-hop do not grow with the network, but cache misses do ([below](#the-floor)), because each pass writes and reads the messages of the whole network once. The run with 8,192 hosts needs 205 MiB of memory on 1 thread and 235 MiB on 2, and that with 100,000 needs 1.6 GiB and 2.0 GiB.

The cost also depends on the lookahead, 770 ns here, because it decides how many packets a port handles per pass. If hosts act on a packet immediately, the lookahead is 270 ns, a port handles 6 packets per pass instead of 18, and 1 thread takes 22% to 63% longer.

### Ultra Ethernet

The table shows `examples/ue_1_1.rs` with NSCC on a three-tier fat tree at 100 Gb/s. Every host sends 500 kB to the host half the network away, so every packet crosses 6 links. The times are those of the whole program with its setup.

| Hosts | Switches | 1 thread | 2 threads | Memory on 1 thread |
| --- | --- | --- | --- | --- |
| 1,024 | 320 | 0.07 s | 0.05 s | 31 MiB |
| 8,192 | 1,280 | 0.87 s | 0.55 s | 175 MiB |
| 27,648 | 2,880 | 3.1 s | 1.9 s | 631 MiB |
| 65,536 | 5,120 | 7.4 s | 4.8 s | 1.3 GiB |
| 101,306 | 6,845 | 11.7 s | 7.4 s | 2.3 GiB |

uet-htsim takes 2.1 s and 113 MiB for the first row, and 32.6 s and 1.8 GiB for the second.

Faster links cost less, because a port has more packets per pass. The traffic of the second row takes half the time at 800 Gb/s.

### Threads

Our VM has 2 cores, so these times are from runners of GitHub with 4 cores (Arm Neoverse-N2, 1 MiB of L2 per core). They are the medians of 3 runners, each with the least of 7 runs. Leaf-spine is `benches/clos.rs`, in ns per packet-hop, and Ultra Ethernet is `examples/ue_1_1.rs` at 400 Gb/s, in seconds for the whole program.

| Network and traffic | 1 thread | 2 | 3 | 4 |
| --- | --- | --- | --- | --- |
| leaf-spine, 256 hosts | 29 ns | 17 ns | 14 ns | 10 ns |
| leaf-spine, 2,048 hosts | 34 ns | 18 ns | 13 ns | 9.8 ns |
| leaf-spine, 8,192 hosts | 35 ns | 23 ns | 16 ns | 12 ns |
| Ultra Ethernet, 1,024 hosts, 8 MB each | 0.86 s | 0.49 s | 0.37 s | 0.25 s |
| Ultra Ethernet, 8,192 hosts, 2 MB each | 1.67 s | 1.00 s | 0.76 s | 0.59 s |
| the same network, 4 MB from each of the first 2,048 hosts to another of them | 0.91 s | 0.53 s | 0.45 s | 0.31 s |

4 threads are 2.8x to 3.5x as fast as 1. The rest goes to headers that are copied between threads, and in small networks to waiting for the last thread. The last row has all its traffic in one corner of the network, as with a job on neighboring racks. We have no measurements with more than 4 threads.

## The floor

How fast could a simulator be? `benches/floor.rs` is the same leaf-spine fabric written by hand, with arrays instead of a kernel, and without traits, trace or checksum. A port only has the time when it may send again and a FIFO of packets in flight. It orders ties as margay does, and delivers the last packet of every flow at the same picosecond. The table shows what both need per packet-hop.

| Hosts | Program | Time, ns | Instructions | L1 misses | L2 misses |
| --- | --- | --- | --- | --- | --- |
| 256 | floor | 14 | 174 | 1.0 | 0.0 |
| 256 | margay | 24 | 349 | 2.5 | 0.9 |
| 2,048 | floor | 17 | 182 | 1.5 | 0.9 |
| 2,048 | margay | 25 | 349 | 2.9 | 1.6 |
| 8,192 | floor | 22 | 189 | 2.3 | 1.0 |
| 8,192 | margay | 42 | 358 | 3.5 | 1.9 |

margay takes 1.5x to 1.9x the time. Of its instructions the kernel executes 40%, hosts and their transport 25%, the ports 19%, and switches 10%. A port of margay looks up the class of a packet, makes sure that no threshold can be reached, and counts, where the floor has nothing to check. A packet with its time and its edge is 32 bytes. A switch copies it once, or twice if it is still there at the end of a visit. The floor writes 24 bytes once.

## Switch programs and shared buffers

`cargo bench --features mimalloc --bench programs` simulates the leaf-spine fabric with something more to do at every switch. The table shows ns per packet-hop on 1 thread.

| At every switch | 256 hosts | 2,048 hosts |
| --- | --- | --- |
| nothing more | 23 | 24 |
| handle packets at egress (CSIG) | 29 | 31 |
| handle packets at ingress, and forward them | 30 | 32 |
| pick the port at ingress from a table | 27 | 30 |
| read 3 queues at ingress (DRILL) | 47 | 50 |
| hear of every packet that leaves its queue | 43 | 46 |
| share a buffer by dynamic thresholds | 24 | 25 |
| the same with PFC | 29 | 29 |
| credit-based flow control | 115 | 155 |

A program handles its events in order of time, and each port does its own work by itself, up to the time at which the program reads it. So a program pays for the ports that it reads. If it hears of every packet that leaves its queue, as BFC does, the switch does everything in one order.

A shared buffer costs little while none of its thresholds can be reached in a visit. The switch makes sure of that with a bound on the bytes that come, and goes through the visit in one order if it cannot.

With credits each packet-hop brings a CF_Update back, and a pass is as long as 2 of them take on a cable of 2 m, there and back: 120 ns if each end takes 50 ns to count credits. If that takes no time, a pass is 20 ns long with 1 or 2 events for each node, and a packet-hop takes 220 ns with 256 hosts.

## Short cycles

Passes only pay off if the lookahead is much longer than the time between the events of a node. `benches/relay.rs` is the opposite: a random graph in which every node forwards tokens on 8 edges with delays of 5 to 500 ns. With 1,000 nodes a node has 6 events per pass, and with 100,000 nodes 1 or none. On 1 thread `Parallel` is 2.0x to 5.5x faster than `Sequential`, where it is 8.2x to 25x faster on the leaf-spine fabric. A second thread gains nothing, because half of all tokens go from one thread to the other.

| Nodes | Pending events | 1 thread, ns per event | 2 threads | `Sequential` |
| --- | --- | --- | --- | --- |
| 1,000 | 100,000 | 53 | 54 | 293 |
| 100,000 | 1,000,000 | 506 | 575 | 1,033 |

Packet networks have no such cycles if switches run port by port. If switches share a buffer or run a program that forwards, the lookahead is the delay of one link, and the cost is in between. The run of Opera above is such a case, and so is credit-based flow control.

## Long links

`benches/long.rs` connects 2 sites, each a switch with 16 hosts at 800 Gb/s, with one link and sends one flow at line rate. On a link of 1,000 km most packets are thousands of passes ahead of the far end. They wait in a timing wheel until they are about 60 passes away, which costs the difference between the rows.

| Link, km | Passes ahead | ns per packet-hop |
| --- | --- | --- |
| 0 | 0 | 20 |
| 1 | 6 | 19 |
| 10 | 64 | 27 |
| 100 | 649 | 30 |
| 1,000 | 6,493 | 36 |
