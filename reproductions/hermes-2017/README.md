# Hermes

[Hermes](https://doi.org/10.1145/3098822.3098841) (Zhang et al., SIGCOMM 2017) balances load from the end hosts. A host judges each path to a rack by the ECN marks and RTTs of its own packets, and of probes that one host of its rack sends for all. New flows take the best path, a flow leaves a congested path only if it has enough to gain, and nobody uses a path that loses packets. So Hermes also finds gray failures: switches that lose packets and report nothing. This page repeats the simulations of the paper with 128 hosts, and then compares margay with the ns-3 of the authors on the same flows.

SUMMARY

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

The same fabric, with flows that arrive for 0.1 s at 30%, 50% or 70% load, in margay and in [ns3-load-balance](https://github.com/snowzjx/ns3-load-balance) at commit `41a13506`. Both run the same flows. The RTO is 5 ms and a flowlet begins after 500 µs, as that simulator has them by itself, ACKs share the queues of data, and a run ends after 1.5 s. Hermes has the options of the script above there, and `RespondToFailure`. The black hole takes all packets from hosts of the first rack. Mean FCT is in ms, over the flows that completed in all runs of a case. All columns have the range over 10 runs with different random numbers. The last 2 count the flows that had not completed with the black hole, of 1,392, 2,389 and 3,348.

TABLE

TEXT
