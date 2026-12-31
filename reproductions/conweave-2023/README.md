# ConWeave

[ConWeave](https://doi.org/10.1145/3603269.3604849) (Song et al., SIGCOMM 2023) balances the load of RDMA, whose NICs take packets that arrive out of order for lost ones. The ToR switch of the sender moves a flow to another path when a probe of its RTT is late, and the ToR switch of the receiver holds the packets of the new path until the last one of the old path has arrived. We run it beside ECMP, LetFlow, CONGA and DRILL in margay and in the authors' ns-3, on the same flows. Under IRN the mean FCT slowdown agrees within 1.4% for each set of flows with ECMP and ConWeave and within 2.6% with LetFlow, once margay's links have the speed that ns-3 gives them by rounding time to whole nanoseconds. As in the paper, ConWeave has the lowest tail.

## Comparison with the authors' ns-3

The reference is [conweave-ns3](https://github.com/conweave-project/conweave-ns3) at commit `236a801`, run by [ns-3.sh](ns-3.sh). margay is `examples/conweave_2023.rs` with the preset [`conweave-ns3-236a801`](../../src/model/presets/conweave-ns3-236a801.md).

Both simulate the authors' fabric: 128 hosts at 100 Gb/s, 8 leaves, 8 spines, 2:1 oversubscribed, 1 µs per link and 9 MiB of buffer per switch. Flows have the sizes of a storage cluster at Alibaba. They arrive as a Poisson process for 5 ms and load the links between leaves and spines to 50% or 80%. Hosts run DCQCN, over IRN without PFC or over go-back-N with PFC. Slowdown is the FCT over the FCT alone in the network, without the flows of the first ms. Ranges are over 3 sets of flows, with 48,000 to 78,000 flows each. margay runs with `ns=1`, which the next section explains.

| Transport, load | Scheme | Mean slowdown, ns-3 | margay | 99th percentile, ns-3 | margay |
| --- | --- | --- | --- | --- | --- |
| IRN, 50% | ECMP | 1.51 to 1.53 | 1.51 to 1.53 | 6.05 to 6.34 | 6.12 to 6.31 |
| | LetFlow | 1.51 to 1.52 | 1.50 to 1.54 | 6.28 to 6.31 | 5.92 to 6.46 |
| | CONGA | 1.45 to 1.47 | 1.46 to 1.50 | 5.45 to 5.89 | 5.52 to 5.83 |
| | DRILL | 1.28 to 1.31 | 1.31 to 1.33 | 7.84 to 8.30 | 8.83 to 9.13 |
| | ConWeave | 1.34 to 1.35 | 1.33 to 1.35 | 3.65 to 3.76 | 3.50 to 3.74 |
| IRN, 80% | ECMP | 2.63 to 2.79 | 2.62 to 2.76 | 14.3 to 16.6 | 14.0 to 16.2 |
| | LetFlow | 2.57 to 2.75 | 2.63 to 2.75 | 13.7 to 15.5 | 14.0 to 15.3 |
| | CONGA | 2.21 to 2.34 | 2.32 to 2.45 | 11.5 to 12.7 | 11.6 to 12.9 |
| | DRILL | 2.83 to 3.02 | 2.71 to 3.08 | 25.5 to 27.6 | 24.9 to 28.4 |
| | ConWeave | 1.89 to 1.98 | 1.91 to 2.00 | 6.83 to 7.50 | 7.07 to 7.77 |
| Go-back-N with PFC, 50% | ECMP | 1.77 to 1.89 | 1.84 to 1.85 | 8.8 to 10.5 | 9.4 to 10.2 |
| | LetFlow | 1.79 to 1.87 | 1.80 to 1.88 | 9.5 to 10.4 | 9.4 to 11.2 |
| | CONGA | 1.62 to 1.64 | 1.61 to 1.70 | 7.41 to 7.96 | 7.24 to 8.33 |
| | DRILL | 12.7 to 14.5 | 20.4 to 20.8 | 120 to 134 | 170 to 177 |
| | ConWeave | 1.44 to 1.48 | 1.44 to 1.48 | 5.14 to 5.46 | 5.13 to 5.58 |
| Go-back-N with PFC, 80% | ECMP | 4.60 to 4.93 | 4.46 to 5.22 | 26.3 to 27.6 | 25.1 to 31.2 |
| | LetFlow | 4.56 to 4.88 | 4.36 to 5.16 | 24.8 to 28.4 | 23.2 to 33.1 |
| | CONGA | 2.91 to 3.58 | 3.46 to 4.17 | 15.3 to 23.7 | 22.3 to 29.6 |
| | DRILL | 36.2 to 37.0 | 39.4 to 39.7 | 255 to 275 | 264 to 280 |
| | ConWeave | 2.22 to 2.42 | 2.24 to 2.50 | 9.1 to 10.1 | 9.4 to 11.5 |

With PFC at 80% load a few episodes of pausing decide the slowdown, and they differ from run to run in both simulators. ConWeave has few of them: over 10 seeds for each set of flows its mean in margay is 2.21 to 2.54, and its 99th percentile 9.1 to 12.5.

## Causes of the differences

ns-3 counts time in whole nanoseconds. A packet of 1,048 bytes takes 83.84 ns at 100 Gb/s and 83 ns in ns-3, so its links are 1% faster, and at 80% load that matters. With `ns=1` margay's links take 82.8 ns. Without it margay's mean slowdown under IRN is 0.5% to 4.6% above that of ns-3 at 50% load, and from 0.7% below to 6.2% above it at 80%.

The CONGA of conweave-ns3 differs from the paper of CONGA in 4 ways, and margay follows the paper. The program counts a packet as load when it is queued, not when it is sent, so its load estimate includes the queue and can exceed the speed of the link. A new flowlet takes the best of 4 paths, not of all 8. ACKs go by ECMP and carry no feedback. And feedback about paths goes back in random order. In a copy of margay with these 4 the mean slowdown under IRN is within 1.5% of ns-3 for each set. Counting at the queue alone would lower CONGA's mean by 17% to 18% at 80% load.

The DRILL of conweave-ns3 remembers the best queue of its last decision per destination host. margay remembers one per destination leaf, as the paper of DRILL does per set of next hops. With one per host margay's mean for go-back-N with PFC at 50% load is 12.6 to 14.0, from 11% below to 3% above that of ns-3.

[conweave-ns3.patch](../irn-2018/conweave-ns3.patch) gives the simulator the IRN sender of the IRN paper. As published, a NACK retransmits every packet in flight, which hurts DRILL most, as it reorders packets all the time. With `AS_PUBLISHED=1` DRILL's mean at 50% load is 1.50 in place of 1.31 on the first set of flows, and ConWeave's is 1.35.

## Comparison with the paper

The authors' script runs each case for 100 ms. The table shows how much lower ConWeave's slowdown is than that of the best other scheme, over 100 ms in margay after 5 ms of warm-up. These runs have 990,000 to 1.6 million flows and take margay about a minute each.

| Transport, load | Mean, paper | margay | 99th percentile, paper | margay |
| --- | --- | --- | --- | --- |
| Go-back-N with PFC, 50% | at least 23.3% | 13.5% | at least 45.8% | 33.5% |
| Go-back-N with PFC, 80% | at least 17.6% | 54.6% | at least 35.8% | 57.1% |
| IRN, 50% | at least 12.7% | -1.5%, or 9.9% without DRILL | at least 46.2% | 33.6% |
| IRN, 80% | at least 42.3% | 32.6% | at least 66.8% | 53.5% |

ConWeave wins in margay as in the paper, except for the mean under IRN at 50% load. It wins by less, except with PFC at 80% load. The runs of 5 ms in the authors' ns-3 have the same gap: there it is 10% to 12% at 50% load with PFC. Under IRN at 50% load DRILL's mean is 1.5% lower than ConWeave's, because the sender does not retransmit what is only late.

A ToR switch needs few queues to hold packets. In the paper a port has at most 15 flows held at a time, and in margay at most 8. With PFC at 80% load the packets held at a switch take up to 2.4 MB in the paper, 1.5 MB at the 99.9th percentile, and up to 4.4 MB in margay, 2.1 MB at that percentile.

## Differences

- Packets that a switch holds take no room in margay's shared buffer.
- The paper's testbed, its fat tree and its runs with other flow sizes are not reproduced.

## How to run

```console
$ cargo run --release --features mimalloc --example conweave_2023 -- flows load=80 >flows.txt
$ reproductions/conweave-2023/ns-3.sh flows.txt irn conweave
$ cargo run --release --features mimalloc --example conweave_2023 -- fabric flows.txt lb=conweave loss=irn ns=1 >fct.txt
$ cargo run --release --features mimalloc --example conweave_2023 -- table fct.txt
```

`lb` is `ecmp`, `letflow`, `conga`, `drill` or `conweave`, and `loss` is `irn` or `roce`. Both programs print a line for each flow: source, destination, size, start, FCT and FCT alone, in ns.
