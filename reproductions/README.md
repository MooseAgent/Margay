# Reproductions

Each page takes published results, runs their scenario in margay, and compares. Where the original simulator still builds, we run it on the same flows. A difference is traced to its cause, or listed as not traced. FCT is the flow completion time.

## Ultra Ethernet and MRC

| Paper | Compared with | Agreement |
| --- | --- | --- |
| [Ultra Ethernet](ue-1.1/README.md) 1.1, NSCC | uet-htsim, up to 1,024 hosts | median and max FCT have overlapping ranges over 4 seeds in all 12 scenarios |
| [Ultra Ethernet](ue-1.1/README.md#rccc) 1.1, RCCC | uet-htsim | ranges overlap or are less than 1% apart in all 9 scenarios |
| [REPS](ue-1.1/README.md#packet-spraying-around-slow-links) and 3 other spraying schemes, EuroSys 2026 | uet-htsim, 1,024 hosts with slow links | median FCT within 0.3% |
| [MRC](mrc-2026/README.md), 2026 | hardware, 800 Gb/s per host | a failed port or T0 switch costs 12.5% of the throughput, a failure between switches nothing |
| [Ultra Ethernet](ue-1.1/README.md#all-to-all) 1.1, all-to-all | uet-htsim, 16 and 128 hosts | time of the last transfer: ranges over 4 seeds overlap in all 8 cases |
| [MRC and RoCEv2](mrc-2026/README.md#beside-rocev2) | testbed, 16 hosts at 400 Gb/s | ECMP collisions leave 50% or 33% of line rate. A victim of PFC gets 26 to 129 Gb/s, and 30 to 100 on the testbed |

## RoCEv2

| Paper | Compared with | Agreement |
| --- | --- | --- |
| [HPCC](hpcc-2019/README.md), DCQCN, TIMELY and DCTCP, SIGCOMM 2019 | the HPCC authors' ns-3, 320 hosts | mean FCT slowdown within 3% at 30% and 50% load |
| [DCQCN and PFC](dcqcn-2015/README.md), SIGCOMM 2015 | testbed at 40 Gb/s | a victim of PFC gets 9.3 Gb/s, and 10 on the testbed. With 2 more senders it gets 4.7 and 4.5 |
| [PowerTCP](powertcp-2022/README.md) and 5 others, NSDI 2022 | the authors' ns-3, 10:1 incast | peak queue within 2%, average queue within 4% |
| [IRN](irn-2018/README.md), SIGCOMM 2018 | the ConWeave authors' ns-3 with 2 rules corrected, 128 hosts | mean FCT 1% to 6% higher for IRN, and within 3% for go-back-N with PFC |
| | the paper, 54 hosts | IRN beats RoCEv2 with PFC by 2.7x to 3.7x at 70% load, and by 2.8x to 3.7x in the paper |
| [Bolt](bolt-2023/README.md), NSDI 2023 | the paper, 5,000:1 incast | 99th percentile queueing delay 51% below that of HPCC, and 41% in the paper |
| | the paper, 2 flows | after a flow ends the other fills the link in 8 µs under Bolt and 16 µs under HPCC, and in 1 and 20 µs in the paper |
| [BFC](bfc-2022/README.md), NSDI 2022 | the authors' ns-3, 128 hosts | mean FCT slowdown within 1% for flows up to 300 kB without incast. With incast the ranges over 3 sets of flows overlap |
| | the paper | 99th percentile FCT of short flows under HPCC 6x to 9x that under BFC with incast, and 5x to 30x in the paper |
| [InfiniFlow](infiniflow-2026/README.md), SIGCOMM 2026, with credit-based flow control and PFC | the authors' ns-3, 1,024 hosts | mean FCT slowdown within 2% for each |
| | the paper, 1,024 hosts | mean FCT slowdown within 3% in the 6 cases of Table 1 |
| | the authors' FPGA | credits and limits within 3 packets, of 64 in the buffer |
| [Swift](swift-2020/README.md), SIGCOMM 2020 | htsim with 2 bugs fixed, up to 1,024 hosts | FCT per flow within 0.3% on average in a permutation, 2% in incasts |

## Receiver-driven transports and priorities

| Paper | Compared with | Agreement |
| --- | --- | --- |
| [NDP](ndp-2017/README.md), SIGCOMM 2017 | htsim, 432 hosts | median, 99th percentile and max FCT within 0.5% |
| [EQDS](eqds-2022/README.md), NSDI 2022 | htsim, 128 hosts | mean FCT within 0.3%, 99th percentile within 0.8% in a permutation |
| | the paper, 1,024 hosts | TCP gets 39% of the capacity in a permutation, and 40% in the paper. EQDS gets as much as NDP in both |
| [Homa](homa-2018/README.md), SIGCOMM 2018 | the authors' simulator on OMNeT++, 144 hosts | mean completion time within 0.5% for 3 workloads and 1.2% for 2 |
| | the paper | 13 of 15 mean queue lengths identical |
| [SIRD](sird-2025/README.md), NSDI 2025 | the authors' ns-2, 144 hosts | mean completion time within 0.2% for 2 workloads and 1.5% for the third, 99th percentile slowdown within 1.2% |
| | the paper, 9 scenarios | 99th percentile slowdown within 3% in 8 of them. The largest queue of a ToR switch is 5x to 15x below that of Homa, and 7x to 15x in the paper |
| [ExpressPass](expresspass-2017/README.md), SIGCOMM 2017 | the authors' ns-2, 192 hosts | mean FCT within 0.9%. Data rate of a link shared by 4 to 1,024 flows within 0.1 points |
| [pFabric](pfabric-2013/README.md), SIGCOMM 2013 | the authors' ns-2, 144 hosts | mean FCT within 0.6% for pFabric and 0.3% for DCTCP |
| | the paper, 10% to 80% load | mean FCT 1.1% to 17.4% above the ideal, and 0.7% to 17.8% in the paper |
| [PIAS](pias-2015/README.md), NSDI 2015 | the authors' ns-2, 144 hosts | mean FCT within 1.9% for PIAS, DCTCP and LAS, and the 99th percentile for flows up to 100 kB within 2.4% |
| | the paper, 90% load | mean FCT 42% below that of LAS, and 37% in the paper |
| [pHost](phost-2015/README.md), CoNEXT 2015, and Fastpass | YAPS, the authors' simulator, 144 hosts | mean FCT within 1% for 3 workloads |
| [dcPIM](dcpim-2022/README.md), SIGCOMM 2022 | the authors' simulator, 144 hosts | mean FCT within 0.2% for 3 workloads |

## Load balancing, failures and buffer management

| Paper | Compared with | Agreement |
| --- | --- | --- |
| [CONGA](conga-2014/README.md) (SIGCOMM 2014), LetFlow (NSDI 2017) and DRILL (SIGCOMM 2017) | the Hermes authors' ns-3, 32 hosts | mean FCT over 10 runs: with ECMP, LetFlow and CONGA the ranges overlap in all 12 cases, and averages are within 5%. With DRILL it is 6% and 10% lower |
| [Hermes](hermes-2017/README.md), SIGCOMM 2017, with silent failures | the paper, and the Hermes authors' ns-3, 128 hosts | mean FCT over 10 runs: lower than under ECMP in all 16 cases without losses. Behind CONGA by up to 33%, and 17% in the paper. Beside ns-3, with silent failures too: averages within 6% in all 27 cases under ECMP, LetFlow and CONGA, and within 16% under Hermes, whose published code has other rules than the paper |
| [ConWeave](conweave-2023/README.md), SIGCOMM 2023 | the authors' ns-3, 128 hosts | mean FCT slowdown under IRN within 1.4% for ConWeave and ECMP, and 2.6% for LetFlow |
| [FlowBender](flowbender-2014/README.md), CoNEXT 2014 | the Hermes authors' ns-3, 32 hosts | mean FCT over 10 runs: ranges overlap in 3 of 4 cases, and it is 4% lower in 1 |
| | the paper, 8 to 24 flows between 2 racks | mean FCT within 10% |
| [Protective ReRoute](protective-reroute-2023/README.md), SIGCOMM 2023 | the paper's model, 20,000 connections | the share of connections that have failed is within 0.5 points at all times |
| [LinkGuardian](linkguardian-2023/README.md), SIGCOMM 2023 | testbed of 2 Tofino switches | speed of a link that corrupts packets within 2% at 100 Gb/s, goodput of CUBIC over it within 0.1% |
| [ABM](abm-2022/README.md), SIGCOMM 2022 | the authors' ns-3, 64 hosts | 99th percentile FCT slowdown of incast flows under ABM of 10.0 to 10.5, and 10.1 to 10.3 in ns-3. Dynamic thresholds have 106 to 219, and 116 to 214 in ns-3 |
| | the paper, 256 hosts | ABM lowers it by 90% and 92% at 40% and 80% load, and by 90% and 94% in the paper |
| [Reverie](reverie-2024/README.md), NSDI 2024 | the authors' ns-3, 256 hosts with RoCEv2 and TCP | median FCT ratio of 1.00, with one error of the ns-3 corrected. At the paper's rate of queries Reverie has 57% fewer PFC pauses than SONiC under bursts of RDMA, and 60% in the paper. Up to 60% load bursts of TCP finish 33% sooner, and 33.7% in the paper |

## Optical circuits

| Paper | Compared with | Agreement |
| --- | --- | --- |
| [Opera](opera-2020/README.md), NSDI 2020 | the authors' simulator, 648 hosts | median FCT within 2%, mean within 3% at 1%, 5% and 10% load |
| | its published output, a shuffle by RotorLB | FCT from the shortest to the longest of 416,016 flows within 0.5% |
| [RotorNet](rotornet-2017/README.md), SIGCOMM 2017 | a linear program, 16 racks | RotorLB carries 90% to 100% of the most that two hops can |
| [UCMP](ucmp-2024/README.md), SIGCOMM 2024 | the paper, 108 ToRs | the same share of ToR pairs with more than 1 path, paths with 2.38 hops and 2.32 in the paper, bandwidth efficiency of the paths 0.64 and 0.63. In runs 0.57 to 0.58 |
| [Shoal](shoal-2019/README.md), NSDI 2019 | the authors' simulator, 64 to 512 nodes | all 500,000 flows end in the same time slot |
| | the paper, 512 and 1,024 nodes | at most 12 cells in a queue at 40% load and 13 at 50%, and 11 in the paper at high load. With twice the nodes the tail FCT is 1.35x as long at low load and 1.22x at high load, and 1.28x and 1.2x in the paper |
| [NegotiaToR](negotiator-2024/README.md), SIGCOMM 2024 | the paper, 128 ToRs | 99th percentile FCT of short flows within 6% at 10% to 75% load, and 9% to 11% lower at 100%. Goodput within 1.2 points |
| [Opus](opus-2026/README.md), SIGCOMM 2026 | the authors' simulator, 128 GPUs | time of a training iteration within 0.02% for delays up to 1 s, once GPUs there hear at once that their group is ready. It is 3.2% longer than without circuits at a delay of 100 ms, and 5.3% in the paper |
| [MixNet](mixnet-2025/README.md), SIGCOMM 2025 | the authors' simulator, 128 GPUs | time of a training iteration within 0.3% over circuits, and within 1.1% on a fat tree. It is 6% to 11% longer than on the fat tree if GPUs wait for circuits, and 1% to 4% shorter if circuits change while they compute |
| [TDTCP](tdtcp-2022/README.md), SIGCOMM 2022 | testbed | 22% more throughput than CUBIC, and 24% on the testbed |
| [reTCP](retcp-2020/README.md), NSDI 2020 | testbed | 1.92x the circuit utilization of CUBIC, and 1.91x on the testbed |
| [c-Through](c-through-2010/README.md), SIGCOMM 2010 | testbed | a flow fills a new circuit in 1 ms, and within 5 ms on the testbed |

## Applications

| Paper | Compared with | Agreement |
| --- | --- | --- |
| [GOAL schedules](atlahs-2025/README.md), as in ATLAHS, SC 2025 | LogGOPSim, 17 collectives and 2,000 random schedules | every rank ends at the same ns |
| [Swing](swing-2024/README.md), NSDI 2024 | the authors' published output of SST, tori of 64 to 4,096 hosts | goodput of all-reduces of 32 B to 512 MiB within 2% to 3% on average. Swing gains up to 3.2x over other algorithms on 128x8, and 3.1x in SST |

## TCP

| Paper | Compared with | Agreement |
| --- | --- | --- |
| [DCTCP](dctcp-2010/README.md), SIGCOMM 2010 | the paper's analysis, 2 to 40 flows | max queue within 1 packet |
| | ns-3.49 | max queue within 1 packet, period within 1.2% |
| | ns-2.35 with the first author's DCTCP | max queue within 2 packets, period within 2.5% |
| | testbed with 2 bottlenecks | throughput within 2.4% |
| [BBRv3](draft-ietf-ccwg-bbr-07/README.md) beside CUBIC | testbed with Linux (Zeynali et al., PAM 2024) | Jain's index within 0.04 for 5 buffer sizes and 0.12 for 2 |
| [BBRv1](bbr-2016/README.md), ACM Queue 2016 | ns-3.49 with a bug fixed | mean queue of 4.0 packets, and 3.1 in ns-3 |
| [MPTCP](mptcp-2011/README.md), SIGCOMM 2011 | htsim, 128 hosts | mean goodput of a permutation within 1.5 points with 1 to 8 subflows |
| | the paper | short flows take 25% to 38% longer beside MPTCP than beside TCP, and 24% in the paper |
| [CUBIC](rfc-9438/README.md), RFC 9438 | the RFC's window function | within 2% in time and 1% in window from loss to loss |
| [Vegas](low-2000/README.md), Low et al. 2000 | the paper's model | queue of 9.8 packets, and 10 in the model |
| [Square root law](mathis-1997/README.md), Mathis et al. 1997 | the paper's constants | 1.2% to 2.4% below at a loss rate of 0.01% |
| | ns-2.35, random loss | throughput 0.3% to 1.1% lower up to a loss rate of 0.1%, and 2% to 6% lower at 1% |
| [Sizing router buffers](appenzeller-2004/README.md), SIGCOMM 2004 | ns-2.35 | link utilization within 0.7 points in all 16 rows of the paper's table |
| [Very small buffers](enachescu-2006/README.md), INFOCOM 2006 | ns-2.35 | throughput within 0.02 for buffers of 1 to 200 packets |
| [Incast](vasudevan-2009/README.md), Vasudevan et al., SIGCOMM 2009 | ns-2.35 | goodput within 1% for up to 16 servers with a minimum RTO of 1 ms. With 200 ms it collapses in both |

## Running a comparison

Every page ends with its commands. The scripts fetch the other simulator at a fixed commit into `target/`, apply the patch beside them and build it. `reproductions/ns-3.sh` does this for a program or a patch against ns-3.49 and needs git, cmake, ninja, patch and a C++23 compiler. Patches are under the license of the code they change.

`check.sh` runs a short case of nearly every example and compares the output with [expected.txt](expected.txt). It takes about 40 s, with programs that end at a sum that overflows or an invariant that is broken. CI runs it on every commit, so a change to a model shows which pages have to be run again.

A directory has the name of the preset with its parameters, such as [`hpcc-2019`](../src/model/presets/hpcc-2019.md). [performance.md](../docs/performance.md#beside-other-simulators) has the run time of every simulator beside margay's.
