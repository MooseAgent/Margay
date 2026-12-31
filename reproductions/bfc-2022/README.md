# BFC

[BFC](https://www.usenix.org/conference/nsdi22/presentation/goyal) (Goyal, Shah, Zhao, Nikolaidis, Alizadeh and Anderson, NSDI 2022) controls congestion hop by hop. A switch gives each flow a queue of its own while it has enough of them. A queue that gets too long pauses the queue its packets come from, at the switch or NIC before it. On the same flows margay and the authors' ns-3 have the same FCT slowdowns without incast. Under incast short flows have a shorter tail in margay, and we trace the difference to the pause frames and the hash function of the ns-3 program. That program also has a rule that the paper does not mention. Without it the tail of short flows under incast is 1.8x to 3.6x as long.

## Comparison with the authors' ns-3

The reference is [BFC_NS3_NSDI2022](https://github.com/prateshg/BFC_NS3_NSDI2022) at commit `2d3a229`, run by [ns-3.sh](ns-3.sh) with [bfc-ns3.patch](bfc-ns3.patch). margay is `examples/bfc_2022.rs` with the preset [`bfc-ns3-nsdi2022-2d3a229`](../../src/model/presets/bfc-ns3-nsdi2022-2d3a229.md).

Both simulate the paper's fabric: 128 hosts at 100 Gb/s, 8 leaves, 8 spines, 2:1 oversubscribed, 1 µs per link, and 32 queues per port. Flows have the sizes of all applications in a Google datacenter, which the paper takes from Homa. They arrive for 2 ms with lognormal gaps (σ = 2) and load the links between leaves and spines to 60%. With incast the load is 55%, and every 500 µs 100 hosts send 200 kB each to 1 host. Slowdown is the FCT over the FCT alone in the network, without the flows that start in the first 500 µs. Ranges are over 3 sets of flows, with 300,000 to 331,000 flows each.

| Flows | Mean slowdown, ns-3 | margay | 99th percentile, ns-3 | margay |
| --- | --- | --- | --- | --- |
| No incast, up to 3 kB | 1.03 | 1.03 | 1.10 to 1.11 | 1.10 to 1.11 |
| 3 to 30 kB | 1.18 to 1.20 | 1.17 to 1.19 | 1.79 to 1.98 | 1.78 to 1.90 |
| 30 to 300 kB | 1.96 to 2.13 | 1.95 to 2.11 | 4.28 to 5.17 | 4.09 to 4.96 |
| 300 kB to 3 MB | 2.78 to 3.09 | 2.80 to 3.16 | 5.92 to 6.59 | 5.41 to 6.27 |
| Incast, up to 3 kB | 1.26 to 1.47 | 1.23 to 1.35 | 9.06 to 18.2 | 8.72 to 13.4 |
| 3 to 30 kB | 1.58 to 1.78 | 1.50 to 1.61 | 15.5 to 24.6 | 13.4 to 17.2 |
| 30 to 300 kB | 2.80 to 3.12 | 2.82 to 3.08 | 40.1 to 48.4 | 45.0 to 47.1 |
| 300 kB to 3 MB | 3.03 to 4.06 | 3.29 to 4.18 | 10.6 to 33.4 | 30.2 to 35.6 |
| the incast itself | 62.5 to 63.2 | 60.9 to 63.0 | 82.5 to 87.6 | 78.3 to 84.6 |

Without incast margay's mean for each set is within 1% of that of ns-3 for flows up to 300 kB, and within 7% for 300 kB to 3 MB. The same holds with the flow sizes of a Hadoop cluster at Facebook, over 4 ms.

The longer tail of short flows in ns-3 has 2 causes. We built each into a copy of margay to test this.

- A switch in the ns-3 program sends a pause frame of 156 bytes from every port once per µs, and a pause waits for the next one. margay sends a pause at once, as the paper says, in a frame of 64 bytes. With the frames of the ns-3 program the 99th percentile slowdown of flows up to 3 kB is 13.0 on average over 12 runs of margay, and 10.6 without them. In ns-3 it is 13.0 over the 3 runs.
- The program finds the entry of a flow in its table by a sum of address, port and size, so flows that start at about the same time often share an entry, and with it a queue. This shows with the Hadoop sizes and incast: the 99th percentile for flows up to 3 kB is 9.03 to 12.2 in ns-3 and 1.40 to 3.28 in margay. With a better hash (`MIXED_HASH=1`) ns-3 has 1.45 to 4.05, and with the sum margay has 6.62 to 7.65.

Also different: a NIC has a queue for each flow in the ns-3 program and 31 in margay, as many as a switch port has for flows. The program has no limit on the buffer. margay has the paper's 12 MB per switch and uses at most 3.9 MB of it. Neither loses packets.

## Where the ns-3 program differs from the paper

The preset [`bfc-2022`](../../src/model/presets/bfc-2022.md) has the rules of the paper. The program has others in 4 places.

| Rule | Paper | ns-3 program |
| --- | --- | --- |
| Pause threshold, as time to drain the queue | 2 µs, the RTT of a hop | 3 µs |
| Time that a flow without packets in the switch keeps its queue | 4 µs | 6 µs |
| Entries of the flow table per port | 3,200 | 7,200 |
| A packet that is the only one of its flow in the switch | can cause a pause | never causes one |

The last rule matters under incast. At the port to the receiver of the incast all queues are long, so by the rules of the paper each short flow to that host pauses the queue it used in a spine until its packet has left the leaf. The spines run out of queues that are empty and not paused, and flows to other hosts of that leaf wait in paused ones. With `cc=bfc-2022` the 99th percentile slowdown of flows up to 3 kB is 26.4 on average over the same 12 runs, in place of 10.6. For each of the 3 sets of flows it is 1.9x, 1.8x and 3.6x as long. Without incast the means under the 2 presets are within 4%.

## Comparison with the paper

The table has the 99th percentile slowdown under HPCC over that under BFC, on the same flows with Google's sizes. The paper gives these ratios in Section 6.2.2. HPCC has the paper's parameters, η = 95% and maxStage = 5, and the others of [its own page](../hpcc-2019/README.md).

| Flows | HPCC over BFC, paper | margay |
| --- | --- | --- |
| Short flows, incast | 5 to 30 | 6.3 to 8.9 |
| Short flows, no incast | 2.3 to 3 | 2.7 to 3.0 |
| The incast itself | 2 | 1.3 to 1.5 |

In Table 1 of the paper 1 flow that never ends shares a link of 100 Gb/s with flows that load it to 60% and have the Hadoop sizes. We take 16 senders and 16 receivers for them, and run for 2 s. Ranges are over 3 seeds.

| Algorithm | Throughput of the long flow, paper | margay | 99th percentile queueing delay, paper | margay |
| --- | --- | --- | --- | --- |
| BFC | 37.3% of the link | 32.0% to 33.3% | 1.2 µs | 1.1 to 1.2 µs |
| HPCC | 22.9% | 15.0% to 16.3% | 23.9 µs | 14.6 to 14.9 µs |

BFC gives the long flow 86% of what the others leave, and HPCC 47% to 49%. They leave 37.4% to 38.6% of the link under BFC and 31.7% to 33.0% under HPCC, which has longer headers. The paper does not say how many hosts send the others, and it matters: with 1 sender in place of 16 the long flow has 35.2% to 36.3% of the link under BFC and 18.2% to 19.4% under HPCC, and the delay under HPCC is 4.5 to 4.6 µs. We leave out DCQCN, since the paper does not give its timers.

## How to run

```console
$ cargo run --release --features mimalloc --example bfc_2022 -- flows sizes=Google_AllRPC.txt load=55 incast=1 >flows.txt
$ reproductions/bfc-2022/ns-3.sh flows.txt >ns-3.txt
$ cargo run --release --features mimalloc --example bfc_2022 -- fabric flows.txt >margay.txt
$ cargo run --release --features mimalloc --example bfc_2022 -- table margay.txt
$ cargo run --release --features mimalloc --example bfc_2022 -- link cc=hpcc
```

The file of flow sizes is from [HomaSimulation](https://github.com/PlatformLab/HomaSimulation), see [Homa's page](../homa-2018/README.md#how-to-run). `Facebook_HadoopDist_All.txt` beside it has the Hadoop sizes. `cc` is `bfc`, `bfc-2022` or `hpcc`, and the first run of the script fetches the simulator and compiles it in `target/`.
