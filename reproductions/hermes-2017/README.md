# Load balancing under silent failures

A switch that loses packets and reports nothing is a gray failure. [Hermes](https://doi.org/10.1145/3098822.3098841) (Zhang et al., SIGCOMM 2017) is load balancing that finds such switches. This page runs 3 schemes that the paper compares it with, ECMP, [LetFlow and CONGA](../conga-2014/README.md), in margay and in the ns-3 of the authors, on the same flows and with the same failures. The mean flow completion time (FCT) of ns-3 is in margay's range over 10 seeds in 21 of 27 cases, and within 3% of it in the other 6. A black hole hurts CONGA most, as in the paper. At 50% load 17% of all flows never complete under CONGA in ns-3 and 14% to 16% in margay. Under ECMP it is 4% and 3% to 4%, and under LetFlow none. Hermes itself is not in margay.

## Setup

The fabric connects 128 hosts through 8 leaf and 8 spine switches. All links are 10 Gb/s with 10 µs of delay, so the fabric is 2:1 oversubscribed. Hosts run DCTCP. Flow sizes follow the web search workload, and flows arrive as a Poisson process for 0.1 s at 30%, 50% or 70% of the capacity between leaves. A run ends after 1.5 s. The first spine has 1 of 2 failures from the start:

- 2% loss: it loses each packet with a probability of 2%.
- Black hole: it loses every packet from the hosts of the first leaf. In the paper a black hole takes half of the host pairs of 2 racks.

margay has both as `Network::switch_loss`. The rest is as for [CONGA](../conga-2014/README.md#setup): the same example, preset, script and commit of ns3-load-balance.

## Results

Mean FCT is in ms, over the flows that completed in all runs of a case. ns-3 has 1 run, and margay shows the range over 10 seeds. The last 2 columns count the flows that the black hole kept from completing.

| Load | Scheme | No failure, ns-3 | margay | 2% loss, ns-3 | margay | Black hole, ns-3 | margay | Not completed, ns-3 | margay |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 30% | ECMP | 3.71 | 3.45 to 3.73 | 5.16 | 4.70 to 5.79 | 3.63 | 3.46 to 3.79 | 46 | 39 to 52 |
| | LetFlow | 3.62 | 3.41 to 3.80 | 4.75 | 4.22 to 4.64 | 3.74 | 3.69 to 4.27 | 0 | 0 |
| | CONGA | 2.89 | 2.86 to 3.00 | 4.58 | 4.03 to 4.64 | 2.95 | 2.85 to 3.12 | 164 | 122 to 144 |
| 50% | ECMP | 5.75 | 5.57 to 6.03 | 6.99 | 6.93 to 7.80 | 5.96 | 5.68 to 6.25 | 91 | 73 to 85 |
| | LetFlow | 5.82 | 5.43 to 5.84 | 7.08 | 6.29 to 6.97 | 5.92 | 5.68 to 6.49 | 2 | 0 |
| | CONGA | 4.31 | 4.27 to 4.46 | 6.13 | 5.77 to 5.97 | 4.06 | 4.14 to 4.34 | 399 | 334 to 380 |
| 70% | ECMP | 7.18 | 6.81 to 7.48 | 8.36 | 8.40 to 8.77 | 6.66 | 6.29 to 6.92 | 108 | 87 to 118 |
| | LetFlow | 7.01 | 6.80 to 7.45 | 8.27 | 7.95 to 8.66 | 7.39 | 7.21 to 7.78 | 2 | 0 to 1 |
| | CONGA | 5.14 | 5.26 to 5.47 | 6.84 | 6.65 to 7.00 | 4.53 | 4.48 to 4.70 | 654 | 626 to 674 |

Each scheme meets the black hole in its own way:

- ECMP hashes 1 flow in 8 to the first spine. A flow from the first leaf loses its data there, and a flow to it loses its ACKs. By arithmetic 45, 75 and 109 flows do not complete.
- LetFlow sends the next flowlet over another path at random, and an RTO begins one. So all flows complete. Those up to 100 kB take 39% longer at 50% load in ns-3 and 30% in margay.
- CONGA takes the path with the least load. A sender hears nothing from the black hole and sends next to nothing into it, so the path looks idle and gets more flows, also after an RTO.

With 2% loss CONGA keeps part of its lead. At 50% load its mean is 12% below that of ECMP in ns-3 and 20% in margay, where it is 25% in both without a failure.

## Differences

- With 2% loss the mean of ns-3 is 2% to 3% above margay's range for LetFlow at 30% and 50% load and for CONGA at 50%. The sender of ns-3 has [rules of its own](../conga-2014/README.md#differences) for duplicate ACKs. In a copy of margay that has them too, the mean of ns-3 is in the range for LetFlow and 0.2% below it for CONGA.
- At 50% load ns-3 has 5% more flows of CONGA that the black hole keeps from completing than margay has at most, and at 30% load 14% more. The load that it reports has no upper limit, where margay stops at the 3 bits of the CONGA paper. In a copy of margay that does the same there are 366 to 403 such flows at 50% load, and 135 to 157 at 30%.
- CONGA's mean at 70% load without a failure is 2% below margay's range in ns-3. This is not traced.
- At 50% and 70% load 2 flows never complete in ns-3 without a failure either. Each has the same port number as an earlier flow to the same server, and the socket of that flow gets its data.

## How to run

```console
$ reproductions/conga-2014/ns-3.sh Conga 0.5 --leafCount=8 --spineCount=8 --serverCount=16 --FlowLaunchEndTime=0.1 --EndTime=1.5 --blackHoleMode=1 --blackHoleSrcAddr=10.1.1.0 --blackHoleSrcMask=255.255.255.0 >flows.txt
$ cargo run --release --features mimalloc --example conga_2014 -- flows.txt lb=conga fault=hole leaves=8 spines=8 hosts=16 until=1500 seed=1
```

With `--enableRandomDrop=true --randomDropRate=0.02` in place of the 3 options of the black hole, and `fault=drops`, the spine loses 2% of its packets.
