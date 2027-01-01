# Opus

[Opus](https://arxiv.org/abs/2602.12521) (Ding et al., SIGCOMM 2026) joins the servers of a training job by optical circuits alone, and changes the circuits within an iteration, from one phase of communication to the next. This page runs the iteration of Figure 12, LLaMA-80B on 128 GPUs, in packets. Its time is within 0.02% of that in the authors' simulator in all 18 cases, once the GPUs there hear in time that their group is ready.

In the published code they do not. A GPU that waits for the others of its group looks again only when something of its own ends, such as a computation. With a delay of 100 ms for a new circuit the iteration takes 5.3% longer than with an electrical network, as the paper says. If the GPUs hear at once it takes 3.2% longer, and 0.1% at 10 ms in place of 2.4%. So Opus costs less here than its paper says.

## Setup

The model is divided into 4 pipeline stages. A stage has 4 servers with replicas of its 24 layers, and a server has 8 GPUs. GPU n of every server is on rail n, which has a circuit switch of its own. All rails do the same, so margay runs one of them, with 16 GPUs.

- A GPU has 2 fibers of 50 GiB/s. In one phase they join the 4 replicas to a ring, for all-reduces of gradients. In the other they lead to the stages before and after, for activations and gradients of 268 MB.
- A controller changes the circuits of a stage once all its GPUs have asked for it and none uses them. The GPUs ask when they need the circuits, or with provisioning as soon as the phase before has ended.
- Computations and collectives within a server take the time that the authors' simulator gives them. [`opus_2026.rs`](../../examples/opus_2026.rs) has them as 10 steps per layer. If each transfer takes what it takes there, these steps end after 11.931082455 s, to the nanosecond as in that simulator.
- Data goes in packets of 4 kB over Ultra Ethernet, with a NIC at each fiber. Requests to the controller and its commands are packets on a network of 100 Gb/s.

The authors' simulator is ASTRA-sim with a network whose links change. [`astra-sim.sh`](astra-sim.sh) builds it and generates the workload. At 10 ms it gives 12.259180900 s, the published value. [`opus.patch`](opus.patch) lets a GPU hear at once that its group is ready or that the circuits can change, as that code does for the workloads of Figure 14.

## Results

Time of the iteration in s, by how long a new circuit is dark:

| Delay | On demand, published code | GPUs hear at once | margay | Provisioned, published code | GPUs hear at once | margay |
| --- | --- | --- | --- | --- | --- | --- |
| 1 ms | 12.199 | 11.940 | 11.938 | 12.196 | 11.931 | 11.929 |
| 10 ms | 12.259 | 12.021 | 12.019 | 12.223 | 11.945 | 11.943 |
| 25 ms | 12.394 | 12.156 | 12.154 | 12.268 | 11.990 | 11.988 |
| 50 ms | 12.630 | 12.392 | 12.389 | 12.343 | 12.065 | 12.063 |
| 100 ms | 13.130 | 12.892 | 12.889 | 12.565 | 12.311 | 12.309 |
| 250 ms | 14.630 | 14.392 | 14.389 | 13.465 | 13.211 | 13.209 |
| 500 ms | 17.130 | 16.892 | 16.889 | 14.965 | 14.711 | 14.709 |
| 1 s | 22.130 | 21.892 | 21.889 | 17.965 | 17.711 | 17.709 |

Without a delay, and so without a need to provision, it takes 12.193 s, 11.931 s and 11.929 s. With all circuits at all times, which stands for an electrical network, it takes 11.931 s in the authors' simulator and 11.929 s in margay.

- In the published code 3 of 4 GPUs begin each all-reduce of a layer 2.7 ms after the last one is ready. That is 262 ms in an iteration, at every delay.
- The circuits change 10 times in an iteration. On demand 9 of these changes delay it by the whole delay, and the tenth by what exceeds 40 ms, as the GPUs compute meanwhile.
- With provisioning there are 11 changes, and 5 of them begin more than 1 s before their circuits are needed. Of the others 3 begin 5.2 ms before and 3 begin 68.1 ms before. So up to 1 s a delay d costs 3 max(0, d - 5.2 ms) + 3 max(0, d - 68.1 ms), which gives every value of the last column within 0.1 ms.
- The switch of the authors' testbed takes 200 ms, and its NICs at least 3 s more until a link is up. With both the iteration takes 35.0 s, and with the switch alone 12.9 s. The paper expects NICs that bring a link up at once, and then less than 25 ms in all with newer switches.

The paper also compares Opus with circuits that are set once. Its baseline divides the bandwidth of all links among the 3 uses in the best way, also that within the servers, so 2 replicas have 137 GiB/s between them. It takes 12.172 s. If a GPU can only divide its own 2 fibers, half for each phase, the iteration takes 12.258 s in margay. That is longer than Opus with 50 ms and provisioning takes, and 0.4% shorter than with 100 ms.

## Differences

- margay is 0.02% faster. An all-reduce there also takes 13 µs in each of its 6 steps to go through local memory, which margay leaves out. In margay headers add 1.6% to all data.
- margay changes the circuits of a stage while other stages use theirs, as the paper describes it. The authors' simulator waits until no all-reduce is under way in the whole job. In this workload that makes no difference.

## How to run

```console
$ reproductions/opus-2026/astra-sim.sh 0.1 provision
12564864736
$ OPUS_WAKES=1 reproductions/opus-2026/astra-sim.sh 0.1 provision
12311164032
$ cargo run --release --features mimalloc --example opus_2026 -- delay=100000 provision=on
12.309096 s, 11 changes of circuits, 61002668 events
```

`fabric=both` has all circuits at all times, `fabric=half` circuits that are set once, and `lock=3000000` adds the 3 s of the NICs.
