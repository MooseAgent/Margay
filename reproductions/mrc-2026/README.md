# MRC

[MRC](https://arxiv.org/abs/2605.04333) (Araujo et al., 2026) connects each NIC to 4 or 8 parallel fabrics, sprays every connection over all of them by source routing, and stops using a path as soon as it loses a packet. The paper measures on hardware what failures cost. margay loses the same share of throughput for each failed port and T0 switch, and nothing for failures between switches. With 3 timers fitted it also follows the paper's all-reduce under packet loss. RoCEv2 on the same network suffers from ECMP collisions, PFC and packet loss as it does on the paper's testbed.

## Setup

margay is `examples/mrc_2026.rs`: the Ultra Ethernet transport with MRC's path handling. An entropy value (EV) is a path. It is retired on a loss, probed, and used again after 3 probes in a row succeed, and ACKs carry a bitmap of the ports that are down. The paper has no table of parameters, so the preset [`mrc-2026`](../../src/model/presets/mrc-2026.md) says where each value comes from. Headers are 138 bytes, and delays are set to match the 2 latencies that the paper measures.

We connect 2 hosts with 8 ports of 100 Gb/s each, and they send to each other for as long as the run lasts. The paper's experiments take seconds. Here each phase is some tenths of a millisecond, about 7 RTTs, because the sender reacts within a few RTTs.

## Failures

The table shows payload throughput in Gb/s. For the incast flows we read the paper's values from the drawing commands in its PDF.

| Experiment | Paper | margay |
| --- | --- | --- |
| No failure (Section 5.2.1) | about 770 | 763, or 770.3 without the ACKs of the other direction |
| 4 of 8 ports fail, one at a time (Figure 9a) | falls with each port | 763, 668, 572, 477, 382 |
| 4 ports fail at once (Figure 9b) | about half, then recovers | 382, then 763 |
| The T0 switch of one plane fails (Figure 10) | about 100 less | 95 less |
| 20 T0-T1 links fail one after another (Figure 9c) | minimal impact | at least 751 |
| A T1 switch fails (Figure 11) | no steady loss | at least 757 |
| 1 of 2 paths on a plane drops 20% (Figures 12 and 13) | replaced immediately, line rate kept | replaced within 0.2 ms, then 762 to 764 |
| 7:1 incast, and an eighth host sends to a neighbor of the receiver (Figure 18c) | 55.7 for each of the 7, 389 for the eighth | 51 to 58, and 385 |

A failed port costs 95.4 Gb/s, its payload rate minus the ACKs. In the last row the testbed runs without source routing, so its headers are 40 bytes shorter, which explains 389 against 385. The 7 flows get 378 Gb/s together, since headers of trimmed packets take the rest.

## Packet loss

In Figure 16 of the paper, 64 hosts with 4 ports of 100 Gb/s run a ring all-reduce while every NIC drops incoming packets at random, data and ACKs alike. The table shows throughput in Gb/s. The paper's curves are read from its PDF.

| Message size | No loss, paper | margay | 0.1% loss, paper | margay | 1% loss, paper | margay |
| --- | --- | --- | --- | --- | --- | --- |
| 4 MB | 43 | 34 | 12 | 15 | 6 | 6 |
| 16 MB | 104 | 106 | 31 | 36 | 17 | 14 |
| 64 MB | 183 | 228 | 81 | 69 | 45 | 40 |
| 256 MB | 272 | 325 | 131 | 156 | 75 | 80 |
| 1 GB | 378 | 365 | 220 | 280 | 106 | 104 |
| 4 GB | 381 | 377 | 339 | 349 | 146 | 159 |

The paper leaves 3 timers open: the RTO, the reordering window and the probe interval of retired paths. We fitted them to the points with loss up to 1 GB, which gives 144 µs, 72 µs and 1.73 ms. One set of values explains both loss rates within 28%. The 4 GB row was not part of the fit, so it is a prediction: 1%, 3% and 9% off. The fit does not pin down the reordering window: any value from 22 to 144 µs gives a typical error of 16% to 19% up to 256 MB.

At 1% loss the throughput is limited by the rule that a path carries data only until its first loss. Paths then retire about as fast as probes bring them back. During the 1 GB run the median host has about 225 of its 256 paths retired, against about 41 at 0.1% loss. Probing 4 times as often raises the throughput of this run to 240 Gb/s.

The paper does not describe the software that runs its ring. margay's ring waits for the ACK of each chunk before it sends the next one (`window=1`). NCCL sends data on as soon as it has arrived. A connection has 8 buffers, and a chunk of an all-reduce [takes 4 of them](https://github.com/NVIDIA/nccl/blob/351f33fd087e0c4d0cfb99f1c61dc13da7996c28/src/include/coll_sizes.h#L17), so 2 chunks can be on their way. With `window=2` and the same timers margay is within 2% of the paper at 1 GB and 4 GB without loss, and 28% to 52% above it for shorter messages, where the time that a GPU takes to reduce a chunk would count. margay leaves that at 0. With loss it is between 1% below and 67% above the paper.

## Beside RoCEv2

The paper compares MRC with RoCEv2 (ECMP, PFC and DCQCN) on 16 hosts in 4 racks under 4 spines, all at 400 Gb/s (Figures 18, 20 and 21). `examples/mrc_2026_roce.rs` runs the same network. The paper gives no RoCEv2 parameters. We use the buffer of a Tomahawk 5, a dynamic PFC threshold with α = 1/8, and DCQCN with the timers of its paper and with thresholds and steps scaled to 400 Gb/s. Each row covers 10 ECMP hash seeds. Throughput is payload in Gb/s, and line rate is 389.

In the first experiment the hosts of 2 racks each send to a host in the other 2 racks, which fills all uplinks.

| QPs, congestion control | Paper | margay |
| --- | --- | --- |
| 1 QP, PFC alone or with DCQCN | line rate for some, 50% or 33% for others, different in each run | of 80 transfers, 23 at line rate, 34 at 50%, 15 at 33% and 8 at 25%. With DCQCN the same, each within 13% of its share |
| 8 QPs, PFC alone | only marginally better: a paused NIC slows all its QPs | 130 to 389, mean 309, up from a mean of 228 with 1 QP |
| 8 QPs, DCQCN | avoids this | 334 to 389, mean 383 |
| MRC, 1 QP | 390 for all | 385 for all |

In the second, 7 hosts send to one, and an eighth host sends to a neighbor of the receiver over links that are not congested.

| QPs, congestion control | Victim flow, paper | margay |
| --- | --- | --- |
| 1 QP, PFC alone | 30 to 100 | 26 to 129, median 43 |
| 8 QPs, PFC alone | not in the text | 39 to 350, median 74 |
| 1 QP, DCQCN | about 25% below line rate | 199 to 344, mean 276, 29% below |
| 8 QPs, DCQCN | smaller loss on average, with seconds at 100 | 389 after the first 40 ms. Between 5 and 10 ms 23 to 75 for 9 of 10 seeds, and 389 for one |
| MRC, 1 QP | no loss | 385, no loss |

The result differs with 8 QPs and DCQCN. In margay the 56 QPs of the incast converge to their fair share, and after that no port sends a pause. On the testbed DCQCN never keeps the queue short enough to avoid PFC, and the authors call its tuning very hard.

## Collectives over RoCEv2

Figures 16 and 17 of the paper run the ring all-reduce and an all-to-all of the same 64 hosts over RoCEv2 as well, on one plane of 400 Gb/s with ECMP, PFC and DCQCN. `examples/mrc_2026_collectives.rs` does the same with 64 T1 switches and go-back-N. The messages of a transfer take the queue pairs (QPs) of a connection in turn, which is the [default](https://rocm.docs.amd.com/projects/rccl/en/latest/userguide/source/env.html) of the collective library. The paper gives neither the size of a message nor the RTO. We use 1 MB, since the paper's curves for 1 and 16 QPs are the same for transfers up to that size, and an RTO of 7 ms, which fits the 8 points with 1 QP, loss and up to 256 MB with a typical error of 24%. Everything else is a prediction.

The table shows the throughput of the ring in Gb/s, the mean over 3 to 10 ECMP hash seeds.

| QPs, loss | 4 MB, paper | margay | 16 MB, paper | margay | 64 MB, paper | margay | 256 MB, paper | margay | 1 GB, paper | margay |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1, none | 42 | 35 | 102 | 94 | 178 | 133 | 158 | 146 | 200 | 138 |
| 16, none | 42 | 36 | 96 | 107 | 179 | 198 | 269 | 313 | 301 | 366 |
| 1, 0.1% | 2.6 | 1.8 | 6.7 | 6 | 20 | 21 | 34 | 52 | 84 | 84 |
| 16, 0.1% | 1.8 | 1.7 | 4.9 | 7 | 13 | 23 | 20 | 39 | 48 | 64 |
| 1, 1% | 0.4 | 0.4 | 1.2 | 1.4 | 3.0 | 3.4 | 5.1 | 7 | 12 | 10 |
| 16, 1% | 0.4 | 0.4 | 1.0 | 1.3 | 2.0 | 3.4 | 3.7 | 7 | 7.5 | 16 |

As in the paper, 1 QP gets about half of the line rate at best, because some T0-T1 link nearly always has 2 or more of the 16 flows of a rack, and the ring is as fast as its slowest flow. With 16 QPs large transfers avoid that, and small ones do not, since a single message has a single path. At 0.1% loss the ring of 4 MB is 9x slower over RoCEv2 than over MRC, and 5x in the paper, because only the RTO finds the loss of a transfer's last packet.

In the all-to-all every host sends to all others at once. The table shows throughput in Gb/s with 1 QP per connection. With 16 QPs RoCEv2 does no better, in the paper and in margay.

| Transport, loss | 4 MB, paper | margay | 64 MB, paper | margay | 1 GB, paper | margay |
| --- | --- | --- | --- | --- | --- | --- |
| RoCEv2, none | 214 | 329 | 331 | 376 | 328 | 379 |
| RoCEv2, 0.1% | 12 | 4.6 | 66 | 63 | 239 | 288 |
| RoCEv2, 1% | 1.9 | 3.1 | 13 | 34 | 44 | 202 |
| MRC, none | 225 | 182 | 387 | 341 | 362 | 377 |
| MRC, 0.1% | 83 | 121 | 245 | 334 | 300 | 375 |
| MRC, 1% | 57 | 70 | 176 | 300 | 213 | 367 |

With loss MRC is far ahead for short messages, and at 0.1% both lose little for long ones, as in the paper. At 1% margay is up to 4.6x too fast for RoCEv2 and 1.7x for MRC. This is not traced.

Without loss the 4 MB take 0.12 ms over MRC if no transfer has a timeout. With 2 of 3 seeds at least 1 of the 4,032 has one, and the 4 MB take 0.25 ms. A transfer is 16 packets here, and a host sends 63 of them at a time. When a packet is trimmed, the NACK sets the window of its sender to what arrived in the last RTT, which can be less than it has in flight. It then waits for an ACK, and the receiver holds the ACK back until 16 KiB have arrived. Ultra Ethernet 1.1 leaves this case to the RTO, and to probes whose timing it does not give. The paper does not mention it.

## Which packets a SACK covers

The standard's example lets a receiver report each arrival once, from the lowest new one up (Section 3.5.12.4.3). That does not work when a path drops ACKs as well, as in Figure 12. What a lost ACK reported is never repeated, so the sender retires good paths, and throughput drops to 415 to 560 Gb/s for 0.5 ms. margay's receiver cycles through all packets it holds out of order instead. A lost ACK then costs one round, and the loss of throughput disappears.

## Differences

- The NICs of the paper take seconds to move all connections off a failed port. margay's sender takes 1 RTT. Only the steady state is compared.
- The latency of a NIC, 2.2 µs at each end, is part of the delay of its links.
- The all-to-all of margay has all 63 transfers of a host in flight. The paper does not say how many its library starts at a time.

## How to run

```console
$ cargo run --release --features mimalloc --example mrc_2026 -- ports
$ cargo run --release --features mimalloc --example mrc_2026 -- incast steps=1000
$ cargo run --release --features mimalloc --example mrc_2026 -- ring megabytes=64 permille=10 window=2
$ cargo run --release --features mimalloc --example mrc_2026_roce -- 10 40
$ cargo run --release --features mimalloc --example mrc_2026_collectives -- ring mb=64 qps=16 permille=1 seed=1
$ cargo run --release --features mimalloc --example mrc_2026_collectives -- all-to-all mb=64 transport=mrc permille=10
```

`mrc_2026` also has the experiments `cables`, `t0`, `t1`, `path` and `balance`. `mrc_2026_roce` takes 3 minutes.
