# Load balancing under silent failures

A switch that loses packets and reports nothing is a gray failure. [Hermes](https://doi.org/10.1145/3098822.3098841) (Zhang et al., SIGCOMM 2017) is load balancing that finds such switches. This page runs 3 schemes that the paper compares it with, ECMP, [LetFlow and CONGA](../conga-2014/README.md), in margay and in the ns-3 of the authors, on the same flows and with the same failures, 10 times each. The ranges of the mean flow completion time (FCT) overlap in all 27 cases, and their averages are at most 6% apart. A black hole hurts CONGA most, as in the paper. At 50% load 16% to 17% of all flows never complete under CONGA in ns-3, and 14% to 16% in margay. Under ECMP it is 3% to 4% in both, and under LetFlow none. Hermes itself is not in margay.

## Setup

The fabric connects 128 hosts through 8 leaf and 8 spine switches. All links are 10 Gb/s with 10 µs of delay, so the fabric is 2:1 oversubscribed. Hosts run DCTCP. Flow sizes follow the web search workload, and flows arrive as a Poisson process for 0.1 s at 30%, 50% or 70% of the capacity between leaves. A run ends after 1.5 s. The first spine has 1 of 2 failures from the start:

- 2% loss: it loses each packet with a probability of 2%.
- Black hole: it loses every packet from the hosts of the first leaf. In the paper a black hole takes half of the host pairs of 2 racks.

margay has both as `Network::switch_loss`. The rest is as for [CONGA](../conga-2014/README.md#setup): the same example, preset, script and commit of ns3-load-balance.

## Results

Mean FCT is in ms, over the flows that completed in all runs of a case. All columns have the range over 10 runs with different random numbers. The last 2 count the flows that had not completed after 1.5 s with the black hole, of 1,392, 2,389 and 3,348.

| Load | Scheme | No failure, ns-3 | margay | 2% loss, ns-3 | margay | Black hole, ns-3 | margay | Not completed, ns-3 | margay |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 30% | ECMP | 3.56 to 3.83 | 3.45 to 3.73 | 4.58 to 5.48 | 4.58 to 5.66 | 3.53 to 3.81 | 3.50 to 3.83 | 34 to 56 | 39 to 52 |
| | LetFlow | 3.40 to 3.68 | 3.41 to 3.80 | 4.36 to 4.82 | 4.17 to 4.56 | 3.69 to 4.01 | 3.69 to 4.27 | 0 | 0 |
| | CONGA | 2.86 to 2.97 | 2.86 to 3.00 | 4.16 to 4.66 | 3.95 to 4.60 | 2.87 to 2.98 | 2.86 to 3.13 | 143 to 172 | 122 to 144 |
| 50% | ECMP | 5.40 to 5.78 | 5.57 to 6.03 | 6.75 to 7.34 | 6.88 to 7.71 | 5.49 to 5.93 | 5.59 to 6.21 | 66 to 91 | 73 to 85 |
| | LetFlow | 5.41 to 5.82 | 5.43 to 5.84 | 6.47 to 6.91 | 6.19 to 6.78 | 5.71 to 6.21 | 5.68 to 6.49 | 2 | 0 |
| | CONGA | 4.18 to 4.31 | 4.27 to 4.46 | 5.66 to 6.17 | 5.57 to 5.82 | 4.05 to 4.26 | 4.14 to 4.33 | 390 to 418 | 334 to 380 |
| 70% | ECMP | 6.86 to 7.56 | 6.81 to 7.48 | 7.93 to 8.63 | 7.97 to 8.45 | 6.35 to 7.00 | 6.25 to 6.88 | 99 to 122 | 87 to 118 |
| | LetFlow | 6.90 to 7.53 | 6.80 to 7.45 | 8.00 to 8.63 | 7.89 to 8.58 | 7.22 to 7.57 | 7.22 to 7.78 | 2 to 3 | 0 to 1 |
| | CONGA | 5.14 to 5.40 | 5.26 to 5.47 | 6.60 to 7.01 | 6.39 to 6.71 | 4.37 to 4.56 | 4.48 to 4.70 | 649 to 670 | 626 to 674 |

Each scheme meets the black hole in its own way:

- ECMP hashes 1 flow in 8 to the first spine. A flow from the first leaf loses its data there, and a flow to it loses its ACKs. By arithmetic 45, 75 and 109 flows do not complete.
- LetFlow sends the next flowlet over another path at random, and an RTO begins one. So all flows complete. Those up to 100 kB take 32% longer at 50% load in ns-3 and 30% in margay.
- CONGA takes the path with the least load. A sender hears nothing from the black hole and sends next to nothing into it, so the path looks idle and gets more flows, also after an RTO.

With 2% loss CONGA keeps part of its lead. At 50% load its mean is 15% below that of ECMP in ns-3 and 20% in margay, where it is 24% and 25% without a failure.

## Differences

- Under CONGA the black hole keeps more flows from completing in ns-3: on average 163 at 30% load and 403 at 50%, where margay has 132 and 357. The load that ns-3 reports has no upper limit, and margay stops at the 3 bits of the CONGA paper. A copy of margay that does as ns-3 does has 146 and 382.
- With 2% loss the mean is 1% to 6% lower in margay for LetFlow and 3% to 5% for CONGA. The sender of ns-3 has [rules of its own](../conga-2014/README.md#differences) for duplicate ACKs. In a copy of margay that has them too, the means at 30% and 50% load are within 2% of those of ns-3.
- At 50% and 70% load 2 flows never complete in ns-3 without a failure either. Each has the same port number as an earlier flow to the same server, and the socket of that flow gets its data.

## How to run

```console
$ reproductions/conga-2014/ns-3.sh Conga 0.5 --leafCount=8 --spineCount=8 --serverCount=16 --FlowLaunchEndTime=0.1 --EndTime=1.5 --blackHoleMode=1 --blackHoleSrcAddr=10.1.1.0 --blackHoleSrcMask=255.255.255.0 >flows.txt
$ cargo run --release --features mimalloc --example conga_2014 -- flows.txt lb=conga fault=hole leaves=8 spines=8 hosts=16 until=1500 seed=1
```

With `--enableRandomDrop=true --randomDropRate=0.02` in place of the 3 options of the black hole, and `fault=drops`, the spine loses 2% of its packets.
