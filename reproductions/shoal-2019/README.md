# Shoal

In [Shoal](https://www.usenix.org/conference/nsdi19/presentation/shrivastav) (Shrivastav et al., NSDI 2019) circuit switches without buffers connect the nodes of a rack. The circuits change after every cell of 64 bytes, by a schedule that does not depend on the traffic, and give each node a turn with every other one. A node sends the cells of a flow by all others in turn, and they send them on. A flow has at most one cell waiting at each of them, and the next one goes there once it finds no more in its queue than the last one did. We run margay and the authors' simulator on the same flows. All 500,000 flows end in the same time slot in both.

## Setup

The rack is the one of the paper's simulations: 512 nodes with 100 Gb/s each, and cells with 8 bytes of header. A slot takes 5.632 ns, of which 0.512 ns are for the circuits to change, and an epoch of 511 slots takes 2.9 µs. Flows start as a Poisson process, each from a random node to another one. Their sizes are of a Pareto distribution with a shape of 1.05 and a mean of 100 kB. So few flows have most of the bytes, and 100,000 or 1,000,000 of them have a mean of 40 to 50 kB. The load is in percent of the links, for a mean of 100 kB.

margay is `examples/shoal_2019.rs` with the preset [`shoal-2019`](../../src/model/presets/shoal-2019.md). A host is a node, and one cut-through switch stands for the circuits, since no 2 cells ever want the same port at once. The reference is the authors' [simulator](https://github.com/vishal1303/shoal) at commit `9084858`. [shoal.sh](shoal.sh) builds it and runs it on a list of flows that margay writes.

## Comparison with the authors' simulator

Each row has 100,000 flows. The time slot of a flow's last cell is the same in both programs for every one of them, and so is the longest queue. FCT is that of flows up to 100 kB, the short ones of the paper.

| Nodes | Load | Mean FCT, µs | 99.9th percentile | Most cells in a queue |
| --- | --- | --- | --- | --- |
| 64 | 50% | 4.57 | 38.29 | 10 |
| 128 | 50% | 5.34 | 37.11 | 9 |
| 512 | 10% | 6.91 | 22.04 | 5 |
| 512 | 30% | 9.55 | 31.87 | 11 |
| 512 | 50% | 11.81 | 42.39 | 12 |

## Comparison with the paper

| Where | The paper | margay |
| --- | --- | --- |
| Figure 12 | the throughput of a pair of nodes falls from that of the link to half of it, with more and more pairs | from 79.4 Gb/s for 2 pairs to 39.8 for 512. Headers and the time of the circuits leave 79.5 Gb/s of 100 |
| Figure 13 | if several nodes send 130 kB to one, the time of the last flow is linear in their number | 14.6 µs per sender for 8, 14.4 for 32 to 256, 13.7 for 511 |
| Equation 5 | no queue is longer than 1 more than the senders | as many cells as there are senders |
| Figure 16 | at high load 11 cells in the longest queue, and 336 at a node | 12 and 292 at a load of 40%, 13 and 394 at 50% |
| Section 7.3 | with 1,024 nodes the tail FCT is 1.28x as long at low load, and 1.2x at high load | 1.35x at 10%, 1.31x at 30%, 1.22x at 50% |

The paper does not say what a low and a high load are, and its flows are not in the simulator's repository. We ran 1,000,000 flows, as in the paper, at loads of 10% to 50%.

| Load | 10% | 20% | 30% | 40% | 50% |
| --- | --- | --- | --- | --- | --- |
| Most cells in a queue | 6 | 8 | 8 | 12 | 13 |
| Most cells at a node | 84 | 151 | 217 | 292 | 394 |
| 99.9th percentile FCT up to 100 kB, µs | 23.1 | 28.7 | 34.3 | 41.4 | 49.6 |
| the same with 1,024 nodes | 31.2 | 38.1 | 45.1 | 52.2 | 60.6 |
| Mean goodput of flows from 1 MB, Gb/s | 65.8 | 55.4 | 46.9 | 39.2 | 32.6 |

With every node sending, each cell crosses the fabric twice, so Shoal can carry half of what the links can.

## Differences

- A node with nothing to say leaves its slot empty. In the paper it sends an empty cell, by which others notice that it is alive.
- The paper's nodes have 4 links of 25 Gb/s, and slots of 23.25 ns on each. Its simulator has 1 link of 100 Gb/s, and so does margay. An epoch takes 2.9 µs in both.
- Not run: the comparison with DCTCP, DCQCN and NDP on packet switches and with a torus, nodes that fail, the traces of disaggregated workloads, and the FPGA prototype.

## How to run

```console
$ cargo run --release --features mimalloc --example shoal_2019 -- nodes=64 load=50 count=100000 write=flows.txt each=1 >margay.txt
$ reproductions/shoal-2019/shoal.sh flows.txt 64 >shoal.txt
$ cargo run --release --features mimalloc --example shoal_2019 -- load=50 count=1000000
$ cargo run --release --features mimalloc --example shoal_2019 -- pairs=512
$ cargo run --release --features mimalloc --example shoal_2019 -- incast=511
```

Both print a line for each flow: sender, receiver, cells and FCT in slots.
