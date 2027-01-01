# Hermes

[Hermes](https://doi.org/10.1145/3098822.3098841) (Zhang et al., SIGCOMM 2017) balances load from the end hosts. A host judges each path to a rack by the ECN marks and RTTs of its own packets, and of probes that one host of its rack sends for all. New flows take the best path, a flow leaves a congested path only if it has enough to gain, and nobody uses a path that loses packets. So Hermes also finds gray failures: switches that lose packets and report nothing. This page repeats the simulations of the paper with 128 hosts, and then compares margay with the ns-3 of the authors on the same flows.

Most results of the paper hold. Without losses Hermes has a lower mean flow completion time (FCT) than ECMP in all 16 cases, by 14% to 97%. With slow links it is at most 25% behind CONGA, which needs support in the switches. With a black hole at most 0.01% of its flows never complete, and under ECMP up to 1.5%. Two results differ:

- With web search at 70% and 90% load Hermes is 27% and 33% behind CONGA, where the paper has at most 17%.
- With 2% loss much of its gain comes from flows that never complete under the other schemes, because the receiver in the authors' ns-3 does not ACK a segment that arrives a second time.

On the same flows the mean under Hermes differs by up to 16% between margay and the authors' ns-3. The published code has other rules than the paper, and a copy of margay with its rules is within 2%.

## Setup

The fabric connects 128 hosts through 8 leaf and 8 spine switches. All links are 10 Gb/s with 10 µs of delay, so the fabric is 2:1 oversubscribed. Hosts run DCTCP with an initial window of 10 segments and an RTO of at least 10 ms. Flows go between random hosts of different racks and arrive as a Poisson process. The load is that of the links between leaves and spines. ACKs have priority over data, and a pause of 150 µs begins a new flowlet for CONGA and LetFlow.

The paper does not say how long its runs are. In the authors' script [`bootstrap-tlb-simulation4.sh`](https://github.com/snowzjx/ns3-load-balance/blob/41a13506/examples/load-balance/bootstrap-tlb-simulation4.sh) flows arrive for 2 s and a run ends after 7 s, and ours do the same. With the data mining workload, whose flows have up to 1 GB, it is 6 s and 15 s. Each number is the average of 10 runs with different flows, where the paper has 5.

margay is `examples/conga_2014.rs` with the presets [`hermes-2017`](../../src/model/presets/hermes-2017.md) and [`ns3-load-balance-41a1350`](../../src/model/presets/ns3-load-balance-41a1350.md). Hermes is `src/model/paths/hermes.rs`, written from the paper.

## Without failures

The table has the mean flow completion time (FCT) of Hermes, and those of the other schemes divided by it. In the cases with slow links, 20% of the links between leaves and spines have 2 Gb/s.

| Workload | Load | Hermes | ECMP | LetFlow | CONGA |
| --- | --- | --- | --- | --- | --- |
| Web search | 30% | 3.11 ms | 1.16 | 1.02 | 0.91 |
| | 50% | 4.31 ms | 1.28 | 0.97 | 0.86 |
| | 70% | 6.65 ms | 1.47 | 0.88 | 0.79 |
| | 90% | 16.3 ms | 1.61 | 0.78 | 0.75 |
| Web search, slow links | 30% | 3.96 ms | 18.5 | 1.01 | 0.89 |
| | 50% | 6.13 ms | 32.5 | 0.92 | 0.80 |
| | 70% | 18.7 ms | 15.7 | 0.87 | 0.83 |
| | 90% | 71.5 ms | 4.19 | 0.98 | 0.96 |
| Data mining | 30% | 9.40 ms | 1.33 | 1.12 | 1.00 |
| | 50% | 11.7 ms | 1.54 | 1.16 | 1.02 |
| | 70% | 16.2 ms | 1.60 | 1.10 | 0.99 |
| | 90% | 25.6 ms | 1.41 | 0.93 | 0.88 |
| Data mining, slow links | 30% | 9.98 ms | 3.98 | 1.34 | 1.19 |
| | 50% | 13.6 ms | 4.19 | 1.24 | 1.11 |
| | 70% | 23.4 ms | 3.07 | 1.02 | 0.96 |
| | 90% | 38.8 ms | 2.26 | 0.94 | 0.91 |

- Web search: Hermes is ahead of ECMP at every load, by 14% at 30% and 38% at 90%. The paper has up to 55%. It is 10% and 16% behind CONGA at 30% and 50% load, within the 17% of the paper, but 27% and 33% behind at 70% and 90%.
- Data mining: at 90% load Hermes is 29% ahead of ECMP, as in the paper. Up to 70% load it is within 2% of CONGA, and at 90% 14% behind. In the paper it is up to 4% ahead.
- Slow links: with web search Hermes is 4% to 25% behind CONGA, and 4% to 30% in the paper. With data mining it is 10% to 16% ahead of CONGA and 19% to 25% ahead of LetFlow up to 50% load. The paper has 5% to 10% and 13% to 20%. At 90% it is 10% and 7% behind them.
- Short flows: with slow links and web search at 90% load, flows up to 100 kB take 1.6x to 1.7x as long under LetFlow and CONGA as under Hermes. The paper has 1.5x to 3.3x.

## Switches that lose packets

The first spine loses packets from the start. In the first case it loses each packet with a probability of 2%. In the second it is a black hole: it loses all packets between some pairs of hosts and no others.

Some flows then never complete, and how they count decides who wins. In the ns-3 of the authors a receiver does not ACK a segment that arrives a second time, and margay's preset of it [does the same](../conga-2014/README.md#behavior-of-the-reference). So a flow that loses its last ACKs waits forever. The paper does not say how it counts such flows, but its numbers for the black hole fit a count until the end of the run: 1.5% of all flows, which wait 6 s on average, add 90 ms to the mean.

This table has the case of 2% loss. The last 3 columns are mean FCTs divided by that of Hermes: of the flows that complete, of all flows if the others count until the end, and of all flows if receivers ACK every segment that arrives (`ack_duplicates`), as RFC 9293 asks for.

| Load | Scheme | Never complete | Completed flows | All flows | With these ACKs |
| --- | --- | --- | --- | --- | --- |
| 30% | ECMP | 0.07% | 1.68 | 2.50 | 1.71 |
| | LetFlow | 0.04% | 1.19 | 1.61 | 1.19 |
| | CONGA | 0.10% | 1.26 | 2.56 | 1.27 |
| | Hermes | 0.01% | 3.53 ms | 4.13 ms | 3.53 ms |
| 50% | ECMP | 0.07% | 1.55 | 2.16 | 1.57 |
| | LetFlow | 0.04% | 1.09 | 1.44 | 1.10 |
| | CONGA | 0.17% | 1.17 | 2.92 | 1.18 |
| | Hermes | 0.01% | 4.98 ms | 5.57 ms | 4.97 ms |
| 70% | ECMP | 0.08% | 1.27 | 1.67 | 1.29 |
| | LetFlow | 0.06% | 0.80 | 1.10 | 0.80 |
| | CONGA | 0.19% | 0.79 | 1.90 | 0.80 |
| | Hermes | 0.01% | 9.27 ms | 9.83 ms | 9.28 ms |

If all flows count, the result is close to that of the paper, which has 1.7 to 2.3 for ECMP, about as much for CONGA and 1.5 for LetFlow. With ACKs that let every flow complete, Hermes still wins at 30% and 50% load, by less. At 70% LetFlow and CONGA are 20% ahead. They go on using a spine that delivers 98% of its packets. Hermes leaves it, and so has a load of 80% on the other 7.

This table has the black hole. Means are over all flows, divided by that of Hermes.

| Black hole | Load | Never complete: ECMP | LetFlow | CONGA | Hermes | Mean: ECMP | LetFlow | CONGA |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Half of the pairs of hosts of 2 racks | 30% | 0.21% | 0.01% | 0.01% | 0.00% | 5.1 | 1.2 | 1.1 |
| | 50% | 0.21% | 0.01% | 0.00% | 0.00% | 4.1 | 1.1 | 0.9 |
| | 70% | 0.21% | 0.03% | 0.01% | 0.00% | 3.3 | 1.1 | 0.9 |
| Half of the pairs of a host of 1 rack and any other | 30% | 1.51% | 0.05% | 0.07% | 0.00% | 28 | 1.9 | 2.3 |
| | 50% | 1.50% | 0.09% | 0.05% | 0.00% | 20 | 2.1 | 1.5 |
| | 70% | 1.53% | 0.20% | 0.13% | 0.01% | 13 | 2.4 | 1.8 |
| Paper | 30% to 70% | 1.5% | | more than ECMP | none | 9 to 22 | over 1.6 | more than ECMP |

Hermes stops using the path of a pair of hosts after 4 RTOs in a row. The paper describes the first black hole. By arithmetic ECMP sends 1 flow in 448 into it, with its data or its ACKs, which is 0.2% and not 1.5%. The second one takes 1 in 64, and its results are those of the paper, except for CONGA. That keeps more flows from completing than ECMP only if the black hole takes all pairs of the rack: 10% to 19% of all flows in place of 3%.

## Beside the authors' ns-3

The same fabric, with flows that arrive for 0.1 s at 30%, 50% or 70% load, in margay and in [ns3-load-balance](https://github.com/snowzjx/ns3-load-balance) at commit `41a13506`. Both run the same flows. The RTO is 5 ms and a flowlet begins after 500 µs, as that simulator has them by itself, ACKs share the queues of data, and a run ends after 1.5 s. Hermes has the options of the script above there, and `RespondToFailure`, which is off by itself and lets a flow leave its path after an RTO. The black hole takes all packets from hosts of the first rack. Mean FCT is in ms, over the flows that completed in all runs of a case. All columns have the range over 10 runs with different random numbers. The last 2 count the flows that had not completed with the black hole, of 1,392, 2,389 and 3,348.

| Load | Scheme | No failure, ns-3 | margay | 2% loss, ns-3 | margay | Black hole, ns-3 | margay | Not completed, ns-3 | margay |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 30% | ECMP | 3.56 to 3.83 | 3.45 to 3.73 | 4.58 to 5.48 | 4.58 to 5.66 | 3.53 to 3.81 | 3.50 to 3.83 | 34 to 56 | 39 to 52 |
| | LetFlow | 3.40 to 3.68 | 3.41 to 3.80 | 4.36 to 4.82 | 4.17 to 4.56 | 3.69 to 4.01 | 3.69 to 4.27 | 0 | 0 |
| | CONGA | 2.86 to 2.97 | 2.86 to 3.00 | 4.16 to 4.66 | 3.95 to 4.60 | 2.87 to 2.98 | 2.86 to 3.13 | 143 to 172 | 122 to 144 |
| | Hermes | 3.13 to 3.24 | 3.15 to 3.27 | 4.24 to 4.62 | 3.68 to 3.94 | 3.19 to 3.33 | 3.20 to 3.32 | 15 to 32 | 0 |
| 50% | ECMP | 5.40 to 5.78 | 5.57 to 6.03 | 6.75 to 7.34 | 6.88 to 7.71 | 5.49 to 5.93 | 5.59 to 6.21 | 66 to 91 | 73 to 85 |
| | LetFlow | 5.41 to 5.82 | 5.43 to 5.84 | 6.47 to 6.91 | 6.19 to 6.78 | 5.71 to 6.21 | 5.68 to 6.49 | 2 | 0 |
| | CONGA | 4.18 to 4.31 | 4.27 to 4.46 | 5.66 to 6.17 | 5.57 to 5.82 | 4.05 to 4.26 | 4.14 to 4.33 | 390 to 418 | 334 to 380 |
| | Hermes | 4.85 to 4.93 | 4.99 to 5.12 | 6.02 to 6.33 | 5.49 to 5.66 | 5.09 to 5.15 | 5.18 to 5.31 | 32 to 54 | 0 to 2 |
| 70% | ECMP | 6.86 to 7.56 | 6.81 to 7.48 | 7.93 to 8.63 | 7.97 to 8.45 | 6.35 to 7.00 | 6.25 to 6.88 | 99 to 122 | 87 to 118 |
| | LetFlow | 6.90 to 7.53 | 6.80 to 7.45 | 8.00 to 8.63 | 7.89 to 8.58 | 7.22 to 7.57 | 7.22 to 7.78 | 2 to 3 | 0 to 1 |
| | CONGA | 5.14 to 5.40 | 5.26 to 5.47 | 6.60 to 7.01 | 6.39 to 6.71 | 4.37 to 4.56 | 4.48 to 4.70 | 649 to 670 | 626 to 674 |
| | Hermes | 5.98 to 6.19 | 6.48 to 6.58 | 6.99 to 7.19 | 6.67 to 6.90 | 5.93 to 6.18 | 6.34 to 6.48 | 45 to 63 | 3 to 9 |

With ECMP, LetFlow and CONGA the ranges overlap in all 27 cases, and the averages are at most 6% apart. Each scheme meets the black hole in its own way:

- ECMP hashes 1 flow in 8 to the first spine. A flow from the first leaf loses its data there, and a flow to it loses its ACKs. By arithmetic 45, 75 and 109 flows do not complete.
- LetFlow sends the next flowlet over another path at random, and an RTO begins one. So all flows complete. Those up to 100 kB take 32% longer at 50% load in ns-3 and 30% in margay.
- CONGA takes the path with the least load. A sender hears nothing from the black hole and sends next to nothing into it, so the path looks idle and gets more flows, also after an RTO.
- Hermes gives up a path after 4 RTOs and after that sends nothing there.

Without failures the mean under Hermes is 1%, 3% and 7% higher in margay at 30%, 50% and 70% load. With 2% loss it is 16%, 10% and 4% lower, and with the black hole between 0.4% lower and 6% higher. margay has the rules of the paper, and the published code has others:

- It judges a path by one-way delay alone. ECN has a weight of 0.
- It sorts paths into steps of 10 µs of delay, and takes the one with the fewest flows of the host from the best step.
- A flow also looks for a better path after a pause of 500 µs. Each time it looks, it stays with a probability of 50%.
- It never gives up a path. That takes 10,000 RTOs or 140 MB of retransmissions of one flow. A lost probe should do it too, but `Ipv4TLB::ProbeTimeout` calls `TimeoutPath` with its 2 arguments in the wrong order, so no path matches. A flow just moves after an RTO.
- ACKs are hashed to a path and stay there. So 1 flow in 64 never completes with the black hole: it goes to the first rack, and its ACKs to the first spine. By arithmetic that is 22, 37 and 52 flows.

A copy of margay with these rules is within 1% of ns-3 without failures and with the black hole, where 28, 38 and 40 flows do not complete. With 2% loss it is 6%, 4% and 2% lower. If it also has the [rules for duplicate ACKs](../conga-2014/README.md#differences) of that ns-3, it is within 2% there too.

## Differences

- With web search at 70% and 90% load Hermes is further behind CONGA than in the paper. This is not traced. In a run with 1 s of flows at 70% load it is 27% behind, with the rules of the published code 18%, and with one threshold of the paper changed at a time at least 15%.
- Under CONGA the black hole keeps more flows from completing in ns-3: on average 163 at 30% load and 403 at 50%, where margay has 132 and 357. The load that ns-3 reports has no upper limit, and margay stops at the 3 bits of the CONGA paper. A copy of margay that does as ns-3 does has 146 and 382.
- With 2% loss the mean is 1% to 6% lower in margay for LetFlow and 3% to 5% for CONGA. In a copy of margay with the rules of ns-3 for duplicate ACKs, the means at 30% and 50% load are within 2% of those of ns-3.
- At 50% and 70% load 2 flows never complete in ns-3 without a failure either. Each has the same port number as an earlier flow to the same server, and the socket of that flow gets its data.

## How to run

This is one run of the first table, one of each failure, and one with data mining. The options of the other cases are in [`conga_2014.rs`](../../examples/conga_2014.rs).

```console
$ paper="leaves=8 spines=8 hosts=16 acks=first gap=150 rto=10"
$ cargo run --release --features mimalloc --example conga_2014 -- lb=hermes load=50 ms=2000 until=7000 $paper seed=1
$ cargo run --release --features mimalloc --example conga_2014 -- lb=hermes load=50 ms=2000 until=7000 $paper fault=drops seed=1
$ cargo run --release --features mimalloc --example conga_2014 -- lb=hermes load=50 ms=2000 until=7000 $paper fault=half seed=1
$ cargo run --release --features mimalloc --example conga_2014 -- lb=hermes load=50 ms=6000 until=15000 $paper workload=data-mining seed=1
```

`slow=20` gives 20% of the links between leaves and spines a fifth of the speed, and `fault=pairs` is the black hole for 2 racks. On the same flows as ns-3:

```console
$ options="--leafCount=8 --spineCount=8 --serverCount=16 --FlowLaunchEndTime=0.1 --EndTime=1.5"
$ script="--TLBRunMode=12 --TLBSmooth=true --TLBProbingEnable=true --TLBMinRTT=63 --TLBT1=66 --TLBRerouting=true --TLBProbingInterval=500 --TLBBetterPathRTT=100 --TLBHighRTT=180 --TLBS=640000 --quantifyRTTBase=10 --ns3::Ipv4TLB::RespondToFailure=true"
$ hole="--blackHoleMode=1 --blackHoleSrcAddr=10.1.1.0 --blackHoleSrcMask=255.255.255.0"
$ reproductions/conga-2014/ns-3.sh TLB 0.5 $options $script $hole >flows.txt
$ cargo run --release --features mimalloc --example conga_2014 -- flows.txt lb=hermes acks=shared fault=hole leaves=8 spines=8 hosts=16 until=1500 seed=1
```

With `--enableRandomDrop=true --randomDropRate=0.02` in place of the black hole, and `fault=drops`, the spine loses 2% of its packets.
