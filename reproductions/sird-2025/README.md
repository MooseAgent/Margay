# SIRD

In [SIRD](https://www.usenix.org/conference/nsdi25/presentation/prasopoulos) (Prasopoulos et al., NSDI 2025) a receiver gives credit for its own link. All its senders together never hold more than 1.5 BDP of it, so no more than that queues in front of the receiver, apart from messages of up to 1 BDP, which are sent without credit. For links that it does not own it relies on signals: a sender sets a bit while it holds more credit than it can use, and switches in the core mark packets. The receiver then gives that sender less, by the rule of DCTCP. We run SIRD in margay and in the authors' simulator on the same messages. The mean completion time agrees within 0.2% for 2 of the 3 workloads and 1.5% for the third, and the 99th percentile slowdown within 1.2%. We also run the paper's 9 scenarios with SIRD, Homa, dcPIM and ExpressPass.

## Setup

The network is the paper's: 144 hosts at 100 Gb/s in 9 racks, 4 spine switches with 400 Gb/s links, an RTT of 5 µs in a rack and 7 µs between racks plus serialization, and unlimited queues. Every host sends messages to random hosts as a Poisson process. Their sizes are those of all RPCs of a Google datacenter (a), of Hadoop at Facebook (b) and of web search (c), with means of 3 kB, 125 kB and 2.5 MB. A receiver answers each message with 4 bytes. The paper has 3 configurations:

- balanced, as above
- core, with 200 Gb/s links to the spines, so the core is oversubscribed 2:1
- incast, where 7% of the load are messages of 500 kB that 30 random hosts send to another one at the same time

margay is `examples/sird_2025.rs` with the preset [`sird-2025`](../../src/model/presets/sird-2025.md). The reference is the authors' [simulator](https://github.com/epfl-dcsl/SIRD-Simulator) at commit `c5f80e5`, which is made from ns-2.34. [ns-2.sh](ns-2.sh) builds it and runs it with the parameters of their scripts on a list of messages that margay writes.

## Comparison with the authors' simulator

Slowdown is the completion time of a message over that of the same message alone in the network. The queue of a ToR switch is the sum over its ports, and we average it over the run and over the 9 switches. Messages of incasts are left out of all but the queues.

| Transport | Workload | Load | Time | Messages | Mean completion time, margay against ns-2 | 99th percentile slowdown, ns-2 | margay | Queue of a ToR switch, ns-2 | margay |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| SIRD | a | 50% | 5 ms | 1,538,868 | -1.5% | 1.70 | 1.68 | 143 kB | 152 kB |
| SIRD | b | 50% | 20 ms | 147,461 | -0.2% | 2.98 | 2.99 | 162 kB | 164 kB |
| SIRD | b | 70% | 20 ms | 206,851 | -0.2% | 5.17 | 5.18 | 253 kB | 256 kB |
| SIRD | c | 70% | 40 ms | 19,853 | -0.1% | 6.09 | 6.03 | 273 kB | 276 kB |
| SIRD | b, core | 34% | 20 ms | 100,227 | -0.1% | 2.44 | 2.44 | 89 kB | 90 kB |
| SIRD | c, core | 34% | 40 ms | 9,700 | -0.1% | 2.54 | 2.54 | 82 kB | 83 kB |
| SIRD | b, incast | 50% | 20 ms | 137,328 | 0.0% | 3.13 | 3.14 | 170 kB | 172 kB |
| Homa | a | 50% | 5 ms | 1,538,869 | -0.1% | 1.29 | 1.28 | 300 kB | 304 kB |
| Homa | b | 50% | 20 ms | 147,461 | 0.9% | 2.42 | 2.43 | 426 kB | 433 kB |
| Homa | c | 50% | 40 ms | 14,213 | 1.1% | 3.31 | 3.37 | 365 kB | 374 kB |
| Homa | b, incast | 50% | 20 ms | 137,328 | 0.9% | 5.81 | 5.83 | 893 kB | 897 kB |
| ExpressPass | b | 50% | 4 ms | 29,388 | 0.0% | 32.04 | 32.16 | 8 kB | 8 kB |
| ExpressPass | c | 50% | 8 ms | 2,758 | 0.0% | 22.15 | 20.99 | 11 kB | 7 kB |

In workload a 89% of the messages fit one packet, and those take 1.3% less time in margay. A host of the simulator looks for something to send every 30 ns. Homa's long messages take 1% longer in margay. As in the [simulator of Homa's authors](../homa-2018/README.md#comparison-with-homasimulation), a scheduled packet has 14 bytes more payload there.

## Comparison with the paper

Table 5 of the paper's [extended version](https://arxiv.org/abs/2312.15403) lists what its authors measured in each scenario. As there, we run 8 loads up to 95 Gb/s per host, or 53 Gb/s in the core configuration, and measure over the last tenth of each run. The paper concludes that SIRD queues far less than Homa, and that it has less slowdown than dcPIM and ExpressPass and more goodput. margay agrees. The table compares 2 transports at a time, by the range and the mean of their ratio over the scenarios.

| Ratio | Paper | margay |
| --- | --- | --- |
| Largest ToR queue, Homa to SIRD | 7.0 to 15.4, mean 12.0 | 5.6 to 16.0, mean 10.9 |
| 99th percentile slowdown, Homa to SIRD | 0.70 to 1.43, mean 0.93 | 0.70 to 1.44, mean 0.93 |
| 99th percentile slowdown, dcPIM to SIRD | 1.27 to 2.72, mean 1.86 | 1.00 to 3.20, mean 1.95 |
| 99th percentile slowdown, ExpressPass to SIRD | 7.3 to 12.6, mean 10.1 | 6.1 to 13.1, mean 9.8 |
| Largest goodput, SIRD to dcPIM | 0.96 to 1.35, mean 1.12 | 0.97 to 1.19, mean 1.04 |
| Largest goodput, SIRD to ExpressPass | 1.02 to 2.22, mean 1.41 | 1.04 to 2.29, mean 1.46 |

The next table is the 99th percentile slowdown at 50 Gb/s per host, or 28 Gb/s in the core configuration.

| | | a | b | c | a, core | b, core | c, core | a, incast | b, incast | c, incast |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| SIRD | paper | 1.70 | 3.53 | 3.99 | 1.37 | 2.28 | 2.54 | 1.65 | 3.76 | 5.79 |
| | margay | 1.67 | 3.52 | 4.09 | 1.35 | 2.28 | 2.53 | 1.62 | 3.71 | 5.48 |
| Homa | paper | 1.29 | 2.47 | 3.62 | 1.19 | 1.80 | 2.15 | 1.27 | 5.36 | 7.37 |
| | margay | 1.28 | 2.48 | 3.72 | 1.18 | 1.79 | 2.14 | 1.26 | 5.32 | 6.76 |
| dcPIM | paper | 2.16 | 7.37 | 6.66 | 1.88 | 6.20 | 5.76 | 2.11 | 7.70 | 11.48 |
| | margay | 1.71 | 8.23 | 7.33 | 1.34 | 7.30 | 6.73 | 1.63 | 8.95 | 11.46 |
| ExpressPass | paper | unstable | 36.94 | 29.26 | unstable | 28.56 | 24.42 | unstable | 47.45 | 47.45 |
| | margay | unstable | 37.58 | 27.97 | unstable | 28.63 | 24.28 | unstable | 48.50 | 33.34 |

Without incasts, SIRD, Homa and ExpressPass are within 5% of the paper in all 16 cases, and SIRD and Homa within 3%. With incasts, b and c depend on which messages meet one. Over 6 seeds SIRD has 3.61 to 3.71 for b and 5.43 to 5.99 for c, and Homa 5.31 to 5.43 and 6.76 to 7.83. The paper's value is in 3 of these 4 ranges, and SIRD's for b ends 1% below it. For ExpressPass the paper's table has the same 3 numbers for b and for c with incast, so one of the two may be a slip.

The next table is the largest goodput of a host over the 8 loads, in Gb/s.

| | | a | b | c | a, core | b, core | c, core | a, incast | b, incast | c, incast |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| SIRD | paper | 79.7 | 82.3 | 84.7 | 48.3 | 50.5 | 48.8 | 79.7 | 82.0 | 84.1 |
| | margay | 81.2 | 82.7 | 85.2 | 47.9 | 50.2 | 50.0 | 81.2 | 82.1 | 83.8 |
| Homa | paper | 83.4 | 85.2 | 83.5 | 47.7 | 49.7 | 50.0 | 83.4 | 84.9 | 82.8 |
| | margay | 83.4 | 84.8 | 81.8 | 47.5 | 49.7 | 50.5 | 83.4 | 84.2 | 81.7 |
| dcPIM | paper | 58.9 | 78.4 | 86.0 | 35.9 | 51.7 | 50.6 | 59.6 | 79.0 | 84.3 |
| | margay | 68.5 | 80.0 | 86.6 | 47.7 | 51.8 | 51.7 | 68.7 | 79.5 | 85.1 |
| ExpressPass | paper | 38.0 | 79.7 | 80.4 | 21.8 | 45.8 | 44.4 | 40.3 | 80.1 | 80.1 |
| | margay | 35.5 | 79.3 | 78.0 | 21.1 | 45.7 | 45.5 | 38.4 | 79.2 | 79.3 |

The last one is the largest queue of a ToR switch over the 8 loads, in MB.

| | | a | b | c | a, core | b, core | c, core | a, incast | b, incast | c, incast |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| SIRD | paper | 0.76 | 0.81 | 0.75 | 2.26 | 1.67 | 1.39 | 0.79 | 0.81 | 0.83 |
| | margay | 0.85 | 0.86 | 0.79 | 3.51 | 2.14 | 1.41 | 0.94 | 0.79 | 0.77 |
| Homa | paper | 8.63 | 9.46 | 8.37 | 15.91 | 18.68 | 14.68 | 12.17 | 12.17 | 11.75 |
| | margay | 8.67 | 9.82 | 8.63 | 19.64 | 18.39 | 12.28 | 12.60 | 12.61 | 10.51 |
| dcPIM | paper | 3.27 | 0.63 | 0.86 | 2.34 | 2.20 | 2.41 | 2.91 | 0.58 | 0.60 |
| | margay | 0.99 | 0.60 | 0.34 | 2.80 | 2.34 | 4.04 | 0.96 | 0.65 | 0.35 |
| ExpressPass | paper | 0.06 | 0.08 | 0.28 | unstable | 0.04 | 0.18 | 0.08 | 0.08 | 0.08 |
| | margay | 0.03 | 0.10 | 0.10 | unstable | 0.06 | 0.06 | 0.03 | 0.10 | 0.11 |

Workload a has the most headers. At 51 and 53 Gb/s per host they bring it above what the core can carry, so its queues there grow until the run ends. The paper ran dcPIM in the simulator of dcPIM's authors, and margay sets the parameters by the rules of [dcPIM's paper](../dcpim-2022/README.md) for an RTT of 7 µs. This dcPIM sustains 15% to 33% more of workload a, and its 99th percentile slowdown in b and c is 10% to 18% higher in 5 of 6 cases.

## Three details that are not in the paper

We found them in the authors' code and scripts, and the published numbers depend on them.

- A host draws the interval before a message and the size of the message from 2 generators with the same seed. So a long message always follows a long interval, in which its sender can finish the ones before. The example does the same by default, and `independent=1` draws them independently. With that, the 99th percentile slowdown of SIRD at 50 Gb/s is 1.73, 4.05 and 5.35 in place of 1.67, 3.52 and 4.09 for a, b and c in the balanced configuration. For Homa it is 1.32, 2.59 and 4.36 in place of 1.28, 2.48 and 3.72.
- Algorithm 1 of the paper adjusts the limit of a sender for every DATA packet. The code does it for every packet from that host, its CREDITs and REQUESTs too. With DATA packets alone, the 99th percentile slowdown in b at 50 Gb/s is the same after 20 ms, but 4.10 after 800 ms, where it is 3.52 with all packets and 3.53 in the paper. The preset has `every_packet: true`.
- A host sends RTTbytes of each Homa message without a grant. For 10,000 bytes on the wire Homa's authors set 9,328 bytes of payload, and for 100,000 the scripts of SIRD's runs set 100,000. So the 30 hosts of an incast send 200 kB more than RTTbytes, and short messages to that receiver wait up to 16 µs longer. With `unscheduled=93758`, the payload of 100,000 bytes on the wire, the 99th percentile slowdown of Homa in b with incast is 4.80 to 4.92 in place of 5.31 to 5.43.

## Differences

- In the simulator a port marks by the packets of both priorities, and in margay a queue marks by its own.
- A message of which every packet is lost is not asked for again. Nothing is lost in these runs.
- The timer that asks again for lost packets has a timeout of margay's choice, because the simulator has no such timer.
- Not run: DCTCP and Swift, which the paper compares with too, the study of SIRD's parameters, and the implementation on the testbed.

## How to run

```console
$ reproductions/fetch.sh target/sird-simulator https://github.com/epfl-dcsl/SIRD-Simulator c5f80e5c26d64ece607a036446336f570eae7908 $PWD/reproductions/sird-2025/sird-simulator.patch
$ SIZES=target/sird-simulator/scripts/r2p2/coord/config/homa-size-distributions
$ cargo run --release --features mimalloc --example sird_2025 -- $SIZES workload=c load=50 us=1000000 warm=900000
$ cargo run --release --features mimalloc --example sird_2025 -- $SIZES scheme=homa workload=b load=28 fabric=core us=714286 warm=642857
$ cargo run --release --features mimalloc --example sird_2025 -- $SIZES workload=b load=50 us=20000 write=messages.txt >/dev/null
$ cargo run --release --features mimalloc --example sird_2025 -- $SIZES workload=b load=50 us=24000 warm=0 flows=messages.txt each=1 >margay.txt
$ reproductions/sird-2025/ns-2.sh messages.txt 0.024 workload=b >ns-2.txt
```

Both print one line per message: sender, receiver, bytes, start and completion time in ns. The last line has what the ToR switches hold.
