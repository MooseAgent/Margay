# FlowBender

With [FlowBender](https://doi.org/10.1145/2674005.2674985) (Kabbani, Vamanan, Hasan and Duchene, CoNEXT 2014) the sender balances the load. When more than 5% of the ACKs of an RTT carry an ECN mark, it changes a header field that switches hash for ECMP, and the flow takes another path. PLB (SIGCOMM 2022), which Linux has, follows the same rule with other numbers. We run it in margay and in an ns-3 that has it on the same flows, 10 times each. The ranges of the mean FCT overlap in 3 of 4 cases, and in the other margay's is 4% lower. In the paper's own test, long flows between 2 racks, margay's mean FCT is within 10% of the paper's. ECMP is much slower in the paper than random hashing over the 8 routes.

## Comparison with ns-3

The setup is that of [CONGA](../conga-2014/README.md): 32 hosts, 4 leaves, 4 spines, 10 Gb/s, DCTCP and web search flows for 0.3 s. In the asymmetric case one leaf-spine link has 20% of the speed. The reference is [ns3-load-balance](https://github.com/snowzjx/ns3-load-balance) at commit `41a13506`, with `FlowBender` as the scheme. FCT is in ms, as the range over 10 runs.

| Links | Load | Scheme | Mean, ns-3 | margay | Mean up to 100 kB, ns-3 | margay | 99th percentile, ns-3 | margay |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Symmetric | 40% | ECMP | 4.25 to 4.66 | 4.24 to 4.74 | 0.58 to 0.61 | 0.57 to 0.61 | 41.5 to 58.9 | 44.8 to 54.3 |
| | | FlowBender | 4.43 to 4.63 | 4.42 to 4.56 | 0.50 to 0.53 | 0.50 to 0.53 | 50.2 to 55.9 | 50.8 to 55.6 |
| | 70% | ECMP | 8.40 to 9.87 | 8.05 to 9.75 | 0.88 to 0.92 | 0.89 to 0.92 | 89.7 to 105.3 | 86.2 to 112.3 |
| | | FlowBender | 10.82 to 11.03 | 10.30 to 10.64 | 0.74 to 0.77 | 0.74 to 0.77 | 126.2 to 134.3 | 116.2 to 131.7 |
| Asymmetric | 40% | ECMP | 9.31 to 20.19 | 11.58 to 18.07 | 1.02 to 1.16 | 1.01 to 1.20 | 153.7 to 471.8 | 263.4 to 457.2 |
| | | FlowBender | 5.76 to 6.31 | 5.58 to 6.32 | 0.74 to 0.86 | 0.71 to 0.85 | 56.9 to 74.7 | 56.0 to 76.0 |
| | 70% | ECMP | 10.32 to 13.33 | 9.77 to 12.76 | 1.56 to 1.74 | 1.56 to 1.94 | 169.0 to 316.5 | 145.3 to 260.1 |
| | | FlowBender | 7.86 to 9.20 | 7.85 to 8.89 | 1.49 to 1.77 | 1.61 to 1.97 | 105.4 to 121.9 | 104.3 to 125.5 |

Both simulators show the same gains and costs:

- FlowBender moves flows away from the slow link. At 40% load the mean is 57% below that of ECMP in ns-3 and 56% in margay.
- On symmetric links at 70% load flows up to 100 kB take 16% less time in ns-3 and 18% in margay, but the mean is 21% and 19% higher. Long flows pay for it: 1 RTT in 4 counts as congested, so they keep moving.

A segment on a shorter path also overtakes those sent before it, and NewReno takes that for loss. This is the smaller part of the cost: with RACK, which finds losses by time, the mean at 70% load is 2% lower.

## Long flows between two racks

In Section 4.2.2 of the paper 8, 16 or 24 flows of 250 MB go from one ToR to another in a different pod, over 8 routes of 10 Gb/s. `examples/flowbender_2014.rs` runs this with the preset [`flowbender-2014`](../../src/model/presets/flowbender-2014.md). FCT is in ms. margay has the mean over 10 seeds, and the paper one run or a mean, which it does not say.

| Flows | Scheme | Mean FCT, paper | margay | Longest FCT, paper | margay |
| --- | --- | --- | --- | --- | --- |
| 8 | FlowBender | 294 | 320 | 367 | 333 |
| | ECMP | 588 | 375 | 1,950 | 535 |
| 16 | FlowBender | 580 | 567 | 740 | 594 |
| | ECMP | 1,468 | 543 | 5,220 | 844 |
| 24 | FlowBender | 897 | 805 | 1,144 | 833 |
| | ECMP | 2,515 | 742 | 9,238 | 1,192 |

FlowBender's mean is within 9%, 2% and 10% of the paper's. The longest flow takes at most 1.05x the mean in margay and 1.3x in the paper.

ECMP does not agree. If each flow had 1 of the 8 routes at random, 8 flows could take at most 1,650 ms, with all of them on one route, and the paper has 1,950. So its ECMP spreads flows worse than a random hash, and the paper does not say how it hashes. Against random hashing, FlowBender lowers the longest FCT by 30% to 38%, where the paper finds 5x to 8x. It lowers the mean by 15% with 8 flows and raises it by 4% and 8% with 16 and 24.

The paper does not say how its TCP finds losses either. The table has RACK. With NewReno (`recovery=newreno`) the means are 312, 605 and 851 ms.

## PLB

PLB (Qureshi et al., SIGCOMM 2022) is `presets::linux_6_18::PLB`: a flow moves after 12 RTTs in a row with half of its packets marked, or after 3 if it has nothing in flight, and not within a minute after an RTO. A test checks these rules (`src/model/paths/repath.rs`). We have not reproduced a result of its paper, which reports on Google's production network.

## How to run

```console
$ reproductions/conga-2014/ns-3.sh FlowBender 0.4 >flows.txt
$ cargo run --release --features mimalloc --example conga_2014 -- flows.txt lb=flowbender until=800 seed=1
$ cargo run --release --features mimalloc --example flowbender_2014 -- flows=8
$ cargo run --release --features mimalloc --example flowbender_2014 -- flows=8 lb=ecmp
```
