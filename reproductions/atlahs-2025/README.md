# GOAL schedules

[ATLAHS](https://doi.org/10.1145/3712285.3759838) (Shen et al., SC 2025) records what an application does, from AI training to storage, and replays it on a simulated network. Its format is [GOAL](https://doi.org/10.1109/ICPP.2009.70) (Hoefler et al., ICPP 2009): a list of what each host computes, sends and receives, and of what has to come first. margay reads the text form with `OperationGraph::read_goal` and runs it over any transport and network. We replay the same schedules in margay and in LogGOPSim, the simulator that ATLAHS comes with. In 2,000 random schedules and 17 collectives every rank ends at the same nanosecond.

## Setup

In [LogGOPSim](https://doi.org/10.1145/1851476.1851564) (Hoefler et al., HPDC 2010) a message takes a latency L from host to host, and a CPU is busy for an overhead o when it sends or receives one. Bytes can take time as well, which we leave out. In margay a switch joins all hosts, half of L is on each of the 2 links, and a byte takes 1 ps. `examples/atlahs_2025.rs` uses `OperationGraph` with the open-loop transport.

The reference is LogGOPSim from [ATLAHS](https://github.com/spcl/atlahs) at commit `fb51a99`. L is 2,500 ns, and a send has ended when it leaves.

## Results

The table shows when the last rank ends. It is the same for both simulators, and so is the end of every other rank.

| Collective of `schedgen` | 8 ranks, ns | 16 ranks, ns |
| --- | --- | --- |
| Ring all-reduce | 35,000 | 75,000 |
| Recursive doubling all-reduce | 15,000 | 20,000 |
| Dissemination | 7,500 | 10,000 |
| Binomial tree broadcast and reduce, binary tree broadcast | 7,500 | 10,000 |
| Pipelined ring | 17,500 | 37,500 |
| Double ring | 20,000 | 40,000 |
| Linear barrier | 5,000 | 5,000 |
| Gather, scatter, all-to-all, bisection | 2,500 | 2,500 |

The script also draws schedules at random: 2 to 6 ranks, and 5 to 60 computations and messages that wait for up to 3 others each. In 1,000 schedules without an overhead and 1,000 with 1,500 ns every rank ends at the same nanosecond.

## Differences

- The collectives have one tag for all messages of an all-reduce, and the script gives each message a tag of its own. LogGOPSim keeps no order between events of one time. A rank begins all its receives at time 0, so the first message can end any of them. With the schedules as they are made, a ring all-reduce of 8 ranks ends after 22,500 ns, which is less than its 14 steps take, and one of 512 ranks after 67 ms and not 2.6 ms. In margay the first receive with a tag is for the first message that was sent with it.
- 2 operations that are ready at once and need the same CPU go in the order of the schedule in margay, and in any order in LogGOPSim. In the random schedules each operation has a CPU of its own.
- `irequires` makes an operation wait for the start of another. LogGOPSim sets the time of the one that waited to 0, so it can start before the other. margay starts it at the same time. The script leaves `irequires` out.
- A send above a size S waits for its receiver in LogGOPSim. In margay it ends when the transport is done with it, as the ACK of the last byte arrives.
- `schedgen` can also write the training of ResNet-152. The tags of its sends do not match those of its receives, so it does not end in either simulator. LogGOPSim does not say so. In margay `OperationGraph::unfinished` counts what is left.

ATLAHS has traces of real applications on its server. We have not run them. A trace needs nothing more than the example, but with a network of its own.

## How to run

```console
$ reproductions/atlahs-2025/loggopsim.sh 1000
$ cargo run --release --features mimalloc --example atlahs_2025 -- schedule.goal L=2500 o=1500
```

The first run of the script fetches ATLAHS and builds it in `target/`.
