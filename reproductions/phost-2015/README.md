# pHost

[pHost](https://doi.org/10.1145/2716281.2836086) (Gao et al., CoNEXT 2015) schedules flows from the hosts, over switches with a few priorities. A sender announces a flow with an RTS and then needs a token for each packet. A receiver sends one token per packet time, to the flow with the fewest packets left. The paper compares it with [pFabric](../pfabric-2013/README.md), which schedules in the switches, and with [Fastpass](https://doi.org/10.1145/2619239.2626309) (Perry et al., SIGCOMM 2014), which has a central arbiter. We run all 3 in margay and in YAPS, the simulator of the authors, on the same flows of 3 workloads. The mean flow completion time (FCT) agrees within 1% in all 9 cases.

## Setup

The network is that of pFabric: 144 hosts at 10 Gb/s, 9 leaf switches, 4 spine switches with 40 Gb/s links, 0.2 µs per cable and 36 kB per port. Flows arrive as a Poisson process at 60% load. Their sizes follow the web search and data mining workloads and IMC10, where half the flows are a single packet and the largest is 3 MB. FCT ends with the last ACK at the sender and is normalized to that of the flow in an idle network.

margay is `examples/pfabric_2013.rs` with `paper=phost-2015`, a scheme, and the preset [`phost-2015`](../../src/model/presets/phost-2015.md). [YAPS](https://github.com/NetSys/simulator) runs at commit `179b64ef` by [yaps.sh](yaps.sh), with the parameters of its own script. The Fastpass of both is that of YAPS: the arbiter matches senders and receivers for 8 packets at a time, the flow with the fewest packets left first, and needs no time to compute.

## Comparison with YAPS

| Workload | Transport | Mean normalized FCT, YAPS | margay | 99th percentile up to 100 kB, YAPS | margay |
| --- | --- | --- | --- | --- | --- |
| Web search, 6,371 flows | pFabric | 1.255 | 1.257 | 1.38 | 1.41 |
| | pHost | 1.428 | 1.433 | 2.68 | 2.76 |
| | Fastpass | 1.550 | 1.546 | 2.55 | 2.53 |
| Data mining, 5,684 flows | pFabric | 1.120 | 1.117 | 1.55 | 1.54 |
| | pHost | 1.131 | 1.134 | 1.57 | 1.59 |
| | Fastpass | 2.341 | 2.326 | 4.71 | 4.64 |
| IMC10, 55,207 flows | pFabric | 1.451 | 1.451 | 1.82 | 1.83 |
| | pHost | 1.491 | 1.493 | 1.87 | 1.89 |
| | Fastpass | 2.914 | 2.890 | 5.41 | 5.35 |

A flow alone in the network takes the same time in both, to the nanosecond. In the 9 runs the median over flows of the FCT in margay over that in YAPS is between 0.997 and 1.001. The rest comes from the order in which switches spray packets, which begins at random.

## Beside the paper

| | Paper | YAPS | margay |
| --- | --- | --- | --- |
| Mean FCT, pHost over pFabric | 4% above | 14%, 1% and 3% above | 14%, 1% and 3% above |
| Mean FCT, Fastpass over pHost | 1.3x to 4x | 1.1x, 2.1x and 2.0x | 1.1x, 2.0x and 1.9x |
| 100 MB from 5, 20 or 50 hosts to one, mean FCT | all 3 within 7% | within 7% | within 7% |
| Permutation of hosts, mean FCT, pHost over pFabric | pHost is significantly better | 12%, 1% and 2% above | 13%, 1% and 2% above |
| 6.2 kB per port, mean FCT of pHost, web search | less than 1% apart | 4% below | 4% below |
| 6.2 kB per port, mean FCT of pFabric, web search | less than 1% apart | 2.9x | 3.0x |

Entries with 3 values are for web search, data mining and IMC10. The paper's main result holds for the 2 workloads that are mostly short flows: pHost is within 3% of pFabric, and flows take twice as long under Fastpass, where even a single packet first waits for the arbiter. Under web search pHost is 14% behind, and 63% of the difference is due to flows of 9 to 68 packets, which cannot send anything until their first token. We see no advantage of pHost under a permutation, and pFabric does need its buffer. In these 3 points the published simulator disagrees with the paper too.

## Differences

- The paper's switches cut through, and YAPS lets them forward bits at 40 Gb/s that arrive at 10 Gb/s. margay does not, so both run here with switches that store and forward. With cut-through YAPS puts pHost 12%, 1% and 1% behind pFabric, and Fastpass at 1.1x, 2.5x and 2.4x pHost.
- When every flow of a receiver has used up its window, the receiver looks at them again only when the first `window_timeout` ends, up to 30 µs later. YAPS does so, and the paper does not say.
- The experiments with deadlines and with 2 tenants are not run.

## How to run

```console
$ cargo run --release --features mimalloc --example pfabric_2013 -- paper=phost-2015 scheme=phost write=flows.txt each=1
$ reproductions/phost-2015/yaps.sh flows.txt phost
$ cargo run --release --features mimalloc --example pfabric_2013 -- paper=phost-2015 scheme=fastpass workload=data-mining ms=400
$ cargo run --release --features mimalloc --example pfabric_2013 -- paper=phost-2015 scheme=phost workload=imc10 permutation=1
$ cargo run --release --features mimalloc --example pfabric_2013 -- paper=phost-2015 scheme=fastpass incast=50,2000000
```
