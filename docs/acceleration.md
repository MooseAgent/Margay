# Acceleration

Since 2021 several systems have made network simulation 10 to 1,000 times faster. This page sorts them by what they leave out, explains which of them apply to a fabric that sprays and trims packets, and measures what margay could gain by leaving something out. margay itself leaves nothing out.

## Related systems

The numbers are those of the papers. We have not run these systems.

| System | Approach | Speedup reported | Error reported |
| --- | --- | --- | --- |
| [DONS](https://vincen.tl/files/gao23dons.pdf), SIGCOMM 2023 | batches packets by component and link delay for cache locality | 1,024 servers at 100 Gb/s for 1 s in 22 minutes on a laptop | none |
| [Unison](https://doi.org/10.1145/3627703.3629574), EuroSys 2024 | parallel ns-3 with fine-grained partitions | 40x with 24 cores | none |
| [UltraSim](https://arxiv.org/abs/2612.00096), 2026 | 1 GPU, conservative rounds, DCQCN with PFC | 4x to 82x over ns-3 on 32 threads | 0.0135% in mean FCT |
| [NSX](https://web.eecs.umich.edu/~chenang/papers/nsx-2025.pdf), NAIC 2025 | GPUs, devices in topological order | 524,288 NICs for 0.1 ms in under 2 s | few details of the models |
| [Multiverse](https://www.usenix.org/conference/nsdi25/presentation/gui), NSDI 2025 | 1 GPU, many experiments at once | 43x to 73x | within 3.0% of real training |
| [Wormhole](https://arxiv.org/abs/2602.10615), NSDI 2026 | skips periods in which every rate stays within 5% | 744x over ns-3 for GPT training | under 1% in FCT |
| [HyGra](https://arxiv.org/abs/2603.12671), 2026 | switches between packet and flow level | up to 15.4x | not in the abstract |
| [Parsimon](https://www.usenix.org/conference/nsdi23/presentation/zhao-kevin), NSDI 2023 | simulates links independently and adds up delays | 11 to 27 hours become 1 to 2 minutes | tail slowdown within 9% |
| [m3](https://foci.uw.edu/papers/sigcomm24-m3.pdf), SIGCOMM 2024 | flow-level simulation of sampled paths with a learned correction | up to 1,314x | 9.9% on average in p99 slowdown |
| [m4](https://arxiv.org/abs/2503.01770), 2025 | flow-level simulation with learned dynamics | up to 104x | 3.7% to 7.5% on average in FCT slowdown |
| [DeepQueueNet](https://doi.org/10.1145/3544216.3544248), SIGCOMM 2022 | learned device models that still see packets | nearly linear in the number of GPUs | not in the abstract |
| [MimicNet](https://doi.org/10.1145/3452296.3472926), SIGCOMM 2021 | simulates one cluster and learns the others | over 100x | within 5% |

[SimAI](https://www.usenix.org/conference/nsdi25/presentation/wang-xizheng-simai) (NSDI 2025) puts a training framework above ns-3 with Unison's threads. A [survey](https://arxiv.org/abs/2603.28394) of 2026 covers the field.

## Spraying and trimming

Ultra Ethernet and MRC spray each connection over many paths and trim packets instead of pausing links. This breaks 2 assumptions of the approximate systems and removes an obstacle for exact ones.

- One path per flow. Parsimon, m3 and m4 describe a flow by the links it crosses, and the authors of m4 say that it does not support spraying or flowlets. A sprayed connection crosses every uplink of its leaf.
- Independent groups of flows. Wormhole skips ahead for a group of flows that share links as soon as the group is steady. With spraying all flows share links, so the whole fabric is one group.
- Backpressure. PFC and shared buffers couple the ports of neighboring switches. A fabric that trims has neither, so every loop of dependencies passes through a host. margay uses this to advance every switch by the way from a host to it and back instead of the delay of a link ([design.md](design.md#parallel-execution)). The result stays exact.

## How often a sprayed fabric is steady

`examples/ue_1_1_steady.rs` measures how much a simulator could skip. It runs Ultra Ethernet with NSCC on 128 hosts at 800 Gb/s in a fat tree. All flows cross the core and always have data. A flow is steady if its rates in 5 consecutive windows are within 5% of their mean, Wormhole's bound. The base RTT is 12.3 µs. The table shows the share of windows in which a flow is steady, and in which all flows are steady at once.

| Flows per receiver | One flow, windows of 1 RTT | 4 RTTs | 10 RTTs | All flows, 1 RTT | 4 RTTs | 10 RTTs |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 90% | 99% | 99% | 0% | 62% | 94% |
| 2 | 13% | 61% | 74% | 0% | 0% | 0% |
| 8 | 2% | 16% | 14% | 0% | 0% | 0% |

With 1 flow per receiver a run of long flows could skip most of its time if rates are taken over 10 RTTs. As soon as flows share a last hop, their NSCC windows keep oscillating against each other and the fabric is never steady as a whole.

## Taking steady flows out of a run

The fabric need not be steady as a whole. A [prototype](https://github.com/MooseAgent/Margay/tree/fast-forward), which is not part of margay, takes the flows to one receiver out of a run while their rates keep their means, and puts them back. Every 4 base RTTs it stops the run and reads what each flow has delivered. After 5 of these windows to settle and 5 to measure, it assumes that each flow to the receiver keeps its mean rate. The senders stop, and the packets in flight arrive. Each flow has as many packets less to send as it would have delivered until the first of them nears its end. Then the senders go on with the congestion windows they had. All other flows run on in between.

The table has the fabric of the last section with flows of 1 to 2 GB, compared with full runs, over 3 seeds.

| Flows per receiver | Out of the run at once | Events | Mean FCT | FCT of one flow, mean error | Largest error |
| --- | --- | --- | --- | --- | --- |
| 1 | no limit | 30x fewer | -0.2% to +0.1% | 0.5% to 0.8% | 7.8% |
| | 100 windows | 10x fewer | -0.5% to -0.2% | 0.5% to 0.6% | 3.7% |
| 2 | no limit | 33x fewer | +1.6% to +2.1% | 3.5% to 3.9% | 16% |
| | 100 windows | 9x fewer | -0.3% to +0.1% | 1.6% to 1.7% | 9.7% |
| 8 | no limit | 25x fewer | -3.1% to -0.9% | 5.9% to 6.8% | 35% |
| | 100 windows | 9x fewer | -0.3% to +0.4% | 2.3% to 2.8% | 16% |

- What a receiver gets is easy to predict, and how its flows share it is not: the shares drift. A limit on the time out of the run trades speed for this error.
- With flows of 200 to 400 MB there are 6x to 7.5x fewer events. Web search flows, collectives with short steps and anything else that ends within a few dozen RTTs gain nothing.
- It works because the links to the receivers are the only bottleneck. With an edge oversubscribed 2:1, flows to different receivers share the uplinks. While some are out of the run, others get more than their share, and a mean is off by 10% and a flow by 51%.
- Skipping time for the whole fabric at once, by the same rule, saves only 3x to 5x, because some flow is always about to end.

The prototype adds 90 lines to margay: a way to change a transport between 2 calls of `run`, and for Ultra Ethernet the 3 operations stop, go on, and take packets off what a flow has left to send. Packets, switches, timers and the kernel stay as they are, and so does the clock. What it reads at each stop, and the copy of a run to compare with, margay has already. So this can become part of margay without a change to the interfaces that studies are written against.

## Leaving out the core

Spraying balances the uplinks, so a run might keep only the first and the last link. `examples/ue_1_1_core.rs` connects the edge switches of the same fabric directly, with links that have the delay of the core. The table shows how FCT differs from the full run on the same flows.

| Flows | Mean | 99th percentile | 90% of flows | Packet-hops, of the full run |
| --- | --- | --- | --- | --- |
| Web search at 40% load | 0.0% | +0.7% | -2.1% to +1.6% | 52% |
| Web search at 80% load | -0.3% | -0.3% | -15% to +11% | 53% |
| Permutation, 100 kB | -1.2% | -2.7% | -2.2% to -0.6% | 49% |
| Permutation, 2 MB | -11% | -16% | -15% to -6.9% | 50% |
| Permutation, 20 MB | -5.0% | -8.7% | -6.3% to -3.7% | 47% |
| 8:1 incasts, 1 MB | -2.7% | -3.9% | -8.7% to +3.3% | 59% |

Half of the packet-hops go away. For web search flows the mean and the 99th percentile stay within 1%. A permutation at line rate fills the core, where sprayed packets collide and their ECN marks slow NSCC down. Without a core it completes too early. Collectives send this way, so training workloads need the core, or a model that marks in its place.

## Computing the whole path at once

If every queue only held packets that were sent earlier, the path of a packet could be computed when it is sent, and 1 step would replace 6. For Ultra Ethernet on 128 hosts this is 3x faster, but it is wrong where it matters. In a 127:1 incast ports mark 1,583 packets instead of 6,174 and drop 97 instead of 0, because marking at dequeue depends on packets that arrive later. NSCC reads those marks, so margay does not do this.

## Open questions

- How long flows may stay out of a run. A model of how their shares drift could set the limit, and another of the load that they put on shared links could stand in for them where the core is a bottleneck.
- A stand-in for the core: one queue for the uplinks of a switch that marks as many packets as the core would.
- Repetition. A collective repeats its steps, and training its iterations. An application can take steps off what it has left to do, as the prototype does with packets. This is exact if the state of the network repeats, which random entropy values prevent and a fixed rotation over paths allows.
- GPUs. A pass gives every port a batch of packets, and the ports of a tier do not depend on each other.
