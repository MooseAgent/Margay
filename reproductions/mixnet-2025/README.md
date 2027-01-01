# MixNet

[MixNet](https://arxiv.org/abs/2501.03905) (Liao et al., SIGCOMM 2025) connects servers that train a mixture of experts by optical circuits and an electrical fat tree side by side. For each layer of the model it chooses the circuits anew, by how many tokens go to which expert. This page runs a pipeline stage of Mixtral 8x22B on 128 GPUs. The time of an iteration is within 0.3% of that in the authors' simulator, and on the fat tree that they compare with it is within 1.1%.

The paper finds MixNet very close to a fat tree without oversubscription. In margay that depends on when the circuits change. In the authors' simulator all GPUs wait for the circuits of a layer in both passes, and an iteration takes 6% to 11% longer than on the fat tree. If the circuits change while the GPUs compute, it takes 1% to 4% less. A fat tree that sprays packets in place of ECMP is then 1% to 4% ahead again.

## Setup

- 2 groups of 8 servers with 8 GPUs train side by side. Each server of a group has 1 of the 8 experts, and each of its GPUs has an eighth of that expert.
- A layer has 4 exchanges. In the forward pass all servers send their tokens to the experts, and get them back once the experts have computed. In the backward pass the gradients take the same ways. A GPU has 100.7 MB in each exchange. How many tokens go to which expert is a matrix that comes with the authors' simulator.
- Every server has 8 NICs. With MixNet 6 of them have a fiber to the circuit switch of the group, and 2 are at a fat tree. Pairs of servers get a circuit in the order of their demand, and a second one only if no other pair can have its first. What has no circuit takes the fat tree. New circuits are dark for 25 ms.
- All GPUs of a group do one operation after the other, and begin the next once the last of them has ended the one before. Flows use DCTCP over ECMP, with packets of 9,000 bytes and marking above 50 packets.

The authors' simulator is htsim, and it reads what the GPUs do from a task graph. Those of the paper come from a profiler that needs a GPU, so [`graph.cc`](graph.cc) writes one for this page, and [`htsim.sh`](htsim.sh) runs it. How long the GPUs compute is therefore our choice. The paper says that the experts of Mixtral 8x7B take more than 100 ms for as many samples.

## Beside the authors' simulator

Time of an iteration of 4 layers in ms. In the forward pass the experts compute for 52 ms and all else takes 12 ms, and in the backward pass twice that:

| NIC | MixNet, authors | margay | Fat tree, authors | DCTCP corrected | margay, 10 seeds |
| --- | --- | --- | --- | --- | --- |
| 100 Gb/s | 1,285.9 | 1,289.4 | 1,184.2 | 1,183.1 | 1,175.8 to 1,206.5 |
| 200 Gb/s | 1,114.5 | 1,116.6 | 978.5 | 976.2 | 972.4 to 987.9 |
| 400 Gb/s | 1,028.7 | 1,030.1 | 879.2 | 873.4 | 870.9 to 878.9 |
| 800 Gb/s | 985.9 | 986.9 | 831.1 | 822.7 | 820.4 to 824.4 |

- 768 ms of each are computation. With MixNet another 175 ms are waits for circuits, 25 ms in each pass of each layer but where the passes meet. At 400 Gb/s and with delays of 1 ms, 100 ms and 1 s the iteration takes 0.02% to 0.2% longer in margay.
- An exchange over circuits takes as long as its largest demand between 2 servers, 268 MB over one circuit. That is 21.4 ms at 100 Gb/s, and 21.6 ms in margay, which counts the 64 bytes of headers in each packet.
- On the fat tree the limit is the busiest expert, whose GPUs receive 209 MB each, or 16.7 ms at 100 Gb/s. With ECMP it takes 26.0 ms on average in both simulators, because flows collide in the core.
- DCTCP in the authors' code reduces its window in every RTT as long as its estimate of marks is above 0, also if nothing is marked any more. At 800 Gb/s an exchange takes 15% longer with that. [`mixnet.patch`](mixnet.patch) corrects it, and the result is then in the range of margay.

## Results

Time of an iteration of 7 layers, a pipeline stage of Mixtral 8x22B, in ms. In the forward pass the experts compute for 100 ms and all else takes 25 ms:

| | 100 Gb/s | 200 Gb/s | 400 Gb/s | 800 Gb/s |
| --- | --- | --- | --- | --- |
| MixNet, circuits change when they are needed | 3,556 | 3,254 | 3,102 | 3,027 |
| MixNet, backward pass during the computation before | 3,406 | 3,104 | 2,952 | 2,877 |
| MixNet, both passes during the computation before | 3,231 | 2,929 | 2,777 | 2,702 |
| Fat tree, DCTCP over ECMP | 3,363 | 2,995 | 2,811 | 2,720 |
| Fat tree, Ultra Ethernet with packet spraying | 3,111 | 2,867 | 2,746 | 2,686 |
| Fat tree, oversubscribed 3:1, DCTCP over ECMP | 4,834 | 3,730 | 3,178 | 2,902 |

- The forward pass shows how many tokens go to which expert, so the circuits for the backward pass can be ready in time. The paper describes this, and its simulator does not do it. Before the forward pass the demand has to be predicted, for which the paper has a method. Both together save 325 ms here. That is more than NICs of twice the speed save, even at 100 Gb/s.
- With circuits that change in time MixNet beats the oversubscribed fat tree by up to 1.5x, and by up to 1.6x in the paper. It is 4% behind the fat tree with packet spraying at 100 Gb/s and 0.6% at 800 Gb/s. The paper, too, has its largest gaps at low speeds.
- At 400 Gb/s a delay of 1 s for new circuits makes the iteration 5.7x as long, and 1 ms costs 0.5%. The paper finds that only delays above 1 s matter. In its published simulator they matter as here: 4 layers take 9.1x as long with 1 s as with 1 ms.

## Differences

- Here the 4 exchanges of a layer are all the traffic. The paper also has activations between pipeline stages and all-reduces between the groups, which it says are under 6% of all data for Mixtral 8x7B.
- The authors' simulator has the same matrix for every layer, so no circuit would have to change. It waits all the same. margay has the experts of each layer at other servers, so the circuits do change.
- The paper's algorithm ends with the first pair that cannot have a circuit. The authors' code goes on with the others, and so does margay.
- In the authors' simulator 2 circuits between the same servers have a queue together, and here each has its own.

## How to run

```console
$ reproductions/mixnet-2025/htsim.sh mixnet 100
1285.900
$ MIXNET_CORRECTED=1 reproductions/mixnet-2025/htsim.sh fattree 800
822.749
$ cargo run --release --features mimalloc --example mixnet_2025 -- layers=4 expert=52000 attention=12000
1289.383 ms, 21.645 ms for an exchange, 175.070 ms without circuits, 124690675 events
$ cargo run --release --features mimalloc --example mixnet_2025 -- fabric=fat-tree transport=ue
3111.341 ms, 17.362 ms for an exchange, 0.000 ms without circuits, 866273521 events
```

`early=backward` and `early=both` change circuits during the computation before, `delay=1000000` is a delay of 1 s, and `over=3` oversubscribes the fat tree.
