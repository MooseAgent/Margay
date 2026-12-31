# UCMP

[UCMP](https://doi.org/10.1145/3651890.3672245) (Li et al., SIGCOMM 2024) is uniform-cost multipath routing for ToRs that rotor switches join. A path is a chain of circuits, one after another in time, and a packet waits at a ToR for the next one. A path with more hops arrives sooner, and one with fewer hops leaves more of the network to others. UCMP adds both to one cost: the latency of a path, and for each hop a share α of the time that the bytes of the flow take on a link. Short flows then take the path that arrives first, and long flows wait to save hops.

We build the paper's 108 ToRs in margay, compute all paths and send flows over them. As in the paper 94.4% of the pairs of ToRs have more than 1 path in a time slot. A path has 2.38 hops on average, and 2.32 in the paper. By its paths UCMP uses the network with an efficiency of 0.64, and the paper has 0.63. In runs with NDP and DCTCP it is 0.57 to 0.58. Flows of up to 15 MB take 75% to 96% less time than with Opera on average, and 53% to 98% less in the paper.

## Setup

The network has 108 ToRs with 6 hosts and 6 uplinks each. An uplink leads to one of 6 rotor switches, which all turn at the same time, once in 50 µs. After 18 slots each ToR has had a circuit to every other. Links have 100 Gb/s, a circuit takes 500 ns from ToR to ToR, and α is 0.5. The matchings are random and disjoint. Flows have web search sizes, arrive as a Poisson process for 10 ms and offer 40% of the capacity of the hosts.

margay is `examples/ucmp_2024.rs` with the program `Ucmp` and the preset [`ucmp-2024`](../../src/model/presets/ucmp-2024.md). The simulator of the authors is not public, so we compare with the numbers in the text of the paper. Most of its results are figures, which we do not read off.

The paper compares UCMP with 3 other schemes. VLB sends a packet over any circuit and then waits for the one to its destination. We use RotorLB for it, as the paper does. KSP takes a shortest path over the circuits of the current slot. Opera does the same, but its rotor switches turn one after another, and the one that is about to turn is not used.

## Paths

A group has all paths that UCMP may choose for a pair of ToRs in one slot: for each number of hops those that arrive first, if they arrive sooner than those with fewer hops. The table shows averages over all pairs and slots.

| | Paper | margay |
| --- | --- | --- |
| Groups with more than 1 path | 94.4% | 94.4% |
| Groups with more than 5 paths | over 20% | 18.5% |
| Hops of a path in UCMP | 2.32 | 2.38 |
| Hops of a shortest path in KSP | 2.80 | 2.80 |
| Hops of a shortest path in Opera | 3.11 | 3.11 |

The averages differ by at most 0.01 hops and 0.2 points between 3 sets of random matchings, and those that Opera's authors publish give the same. We count 4.0 paths in a group on average, and the paper says about 3.2. A path is counted here once for each last hop, with one way to get there.

## Bandwidth efficiency

Bandwidth efficiency is the reciprocal of the hops that a byte takes on average. The paper gives 0.5 for VLB and, for UCMP, 1.26x the efficiency of VLB, 1.76x that of KSP and 1.55x that of Opera. This makes 0.63 for UCMP, 0.36 for KSP and 0.41 for Opera.

UCMP can know the size of a flow from its start, or take what the flow has sent so far (flow aging). The first 2 columns of the table are computed from the paths and the cost alone, for bytes that are spread evenly over the slots. The others are runs with NDP and DCTCP.

| Scheme | Paper | Computed | NDP | DCTCP |
| --- | --- | --- | --- | --- |
| UCMP, known sizes | 0.63 | 0.64 | 0.57 | 0.57 to 0.58 |
| UCMP, flow aging | not given | 0.51 | 0.43 to 0.44 | 0.47 |
| VLB, as RotorLB | 0.50 | 0.50 | 0.50 | 0.50 |
| KSP | 0.36 | 0.36 | 0.28 to 0.29 | 0.38 |
| Opera | 0.41 | 0.32 | 0.21 | not run |

RotorLB is a transport of its own, so its run stands in both columns. The ranges are over 3 seeds, and 2 for Opera.

The computed values are for flows whose bytes are spread evenly over the slots. A window spreads them otherwise: in slots in which the path is fast the ACKs come sooner, and the sender sends more. For UCMP such paths have more hops than others, and for KSP fewer. With a window of 10 packets and 10% load, where next to no queue is full, UCMP has 0.62 and KSP 0.41. Full queues then lower both. A packet that finds no room for its circuit leaves by another path, and one that misses its slot is routed anew. With NDP a ToR also trims packets that have already used a circuit. In the runs of UCMP 3% to 5% of the packets find no room, and 2% to 6% miss their slot. The paper reports 3.03% that are routed anew.

Opera has 0.41 in the paper and 0.32 here, because the paper sends flows of more than 15 MB by RotorLB on it. With shortest paths alone 40% load needs 124% of the uplinks. The queues then grow for as long as flows arrive, and 4.5% of the flows are not done when the run ends, 60 ms after the last arrival.

## Flow completion times

The table has the median FCT in µs by flow size, over the same seeds.

| Scheme | Transport | up to 100 kB | up to 1 MB | up to 15 MB | more |
| --- | --- | --- | --- | --- | --- |
| UCMP, known sizes | NDP | 15.0 to 15.6 | 94 to 99 | 1,730 to 1,780 | 37,700 to 38,200 |
| UCMP, flow aging | NDP | 30 to 33 | 168 to 184 | 1,870 to 2,070 | 21,400 to 21,500 |
| KSP | NDP | 86 to 98 | 442 to 533 | 4,340 to 5,190 | 15,100 to 16,600 |
| Opera | NDP | 272 to 273 | 1,250 to 1,290 | 11,800 to 12,000 | 25,300 to 25,500 |
| UCMP, known sizes | DCTCP | 22.7 to 23.2 | 156 to 158 | 2,440 to 2,500 | 36,800 to 37,500 |
| UCMP, flow aging | DCTCP | 23.3 to 23.9 | 166 to 176 | 2,350 to 2,470 | 21,800 to 22,100 |
| KSP | DCTCP | 28.0 to 28.8 | 222 to 239 | 2,520 to 2,650 | 12,000 to 12,600 |
| VLB | RotorLB | 955 to 958 | 1,750 | 2,780 to 2,830 | 7,870 to 8,350 |

A packet under VLB waits for the one circuit to its destination, up to 900 µs, so even the shortest flow takes that long. UCMP does not wait for short flows, and its longest flows pay for it: with known sizes all their packets wait for paths with few hops, and at the end of a run 1% to 4% of them are not done. With flow aging the first packets of a long flow go by the fast paths of short ones. That costs short flows up to 2.1x the time with NDP, and long flows are done 1.7x to 1.8x sooner.

## Differences

- The paper does not give the initial window of NDP, the parameters of DCTCP, or how long flows arrive.
- In the paper flows of more than 15 MB use RotorLB on Opera. We run all flows with NDP there.
- A ToR in the paper recirculates a packet that has no room, and drops it after 5 times. In margay it chooses among the paths of the current and the next slot at once.
- Not run: the data mining workload, other slots, other reconfiguration delays, failures, and the testbed.

## How to run

```console
$ cargo run --release --features mimalloc --example ucmp_2024 -- scheme=paths
$ cargo run --release --features mimalloc --example ucmp_2024 -- scheme=ucmp sizes=known
$ cargo run --release --features mimalloc --example ucmp_2024 -- scheme=ucmp transport=dctcp
```

The other schemes are `ksp`, `opera` and `vlb`.
