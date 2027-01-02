# PowerTCP

[PowerTCP](https://www.usenix.org/conference/nsdi22/presentation/addanki) (Addanki, Michel and Schmid, NSDI 2022) sets the window of a flow from the queue length and its gradient, which switches write into the packets. Figure 4 of the paper has a 10:1 incast of 5 algorithms. We run this incast in margay and in the ns-3 that the authors [published](https://github.com/inet-tub/ns3-datacenter), with 4 of them, PowerTCP, θ-PowerTCP, HPCC and TIMELY, and with DCQCN and DCTCP. Averaged over 7 phases of the first flow, the peak queue of all 6 agrees within 2% and the average queue within 4%.

## Setup

One host sends to another on the same switch at 25 Gb/s. After 2 ms, 10 more hosts start sending to it at once, and no flow ends. We sample the port to the receiver every 6.96 µs for 2 ms. All flows use RoCEv2 with a window of rate × base RTT, as the authors' script sets it.

A packet of the first flow takes 349 ns, and the point at which the burst meets it moves the peak queue by up to 5%. So both simulators run at 7 phases: the first flow starts 0 to 300 ns later, in steps of 50 ns.

The reference is the authors' `powertcp-evaluation-burst` at commit `4dd55d8` with their configuration, run by [ns-3.sh](ns-3.sh). margay is `examples/powertcp_2022.rs` with the preset [`ns3-datacenter-4dd55d8`](../../src/model/presets/ns3-datacenter-4dd55d8.md).

## Results

The table shows the peak queue, the integral of the queue over time, the mean queue in the second millisecond, and the bytes the port could have sent after the first 20 µs but did not. Each has the range over the 7 phases, and margay over 5 seeds at each, which decide on ECN marks and on the order of packets that arrive at the same moment.

| Algorithm | Simulator | Peak queue, kB | Queue integral, B·s | Mean after 1 ms, kB | Lost throughput, kB |
| --- | --- | --- | --- | --- | --- |
| HPCC | ns-3 | 535.2 to 543.9 | 60.2 to 61.9 | 1.3 to 1.6 | 354 to 367 |
| | margay | 542.8 to 557.0 | 61.7 to 64.3 | 1.2 to 1.6 | 350 to 380 |
| PowerTCP | ns-3 | 307.4 to 317.2 | 45.7 to 48.0 | 1.9 to 2.2 | 10 to 16 |
| | margay | 306.3 to 323.7 | 46.0 to 48.5 | 2.1 to 2.3 | 23 to 32 |
| θ-PowerTCP | ns-3 | 209.3 to 220.2 | 15.4 to 18.3 | 1.5 to 1.9 | 45 to 86 |
| | margay | 210.4 to 222.4 | 15.5 to 18.0 | 1.7 to 2.1 | 63 to 121 |
| TIMELY | ns-3 | 1,042.3 | 390.0 to 392.1 | 139.2 to 139.9 | 1,032 to 1,042 |
| | margay | 1,042.3 to 1,043.3 | 393.3 to 397.9 | 137.8 to 139.7 | 1,019 to 1,034 |
| DCQCN | ns-3 | 684.3 to 694.8 | 341.1 to 342.6 | 252.8 to 256.6 | 2,500 to 2,505 |
| | margay | 672.8 to 717.9 | 333.6 to 358.0 | 250.0 to 266.8 | 2,424 to 2,524 |
| DCTCP | ns-3 | 599.5 to 600.5 | 452.8 to 458.4 | 160.8 to 162.8 | 50 to 51 |
| | margay | 587.9 to 606.8 | 442.5 to 453.8 | 154.6 to 161.5 | 55 to 56 |

Both reproduce what the paper says of the 4 in its figure. PowerTCP and θ-PowerTCP have the smallest queues and lose little throughput. HPCC drains the queue too, but leaves the link idle for a while, and TIMELY neither controls the queue nor keeps the link busy. DCQCN, which the figure does not have, does as TIMELY does, and DCTCP keeps the link busy with a longer queue.

## The first ACK of a flow

PowerTCP needs 2 ACKs to compute the gradient of a queue, and θ-PowerTCP that of the RTT. The published code compares the first ACK of a flow with uninitialized memory, so the start of a flow is not deterministic: 3 runs of PowerTCP with one configuration had a peak queue of 225.6, 240.9 and 243.1 kB, and θ-PowerTCP had 216.9 kB on x86-64 and 220.2 kB on arm64. [ns3-datacenter.patch](../ns3-datacenter.patch) initializes that memory to 0, and every run at phase 0 then has 312.8 kB with PowerTCP and 220.2 kB with θ-PowerTCP. The table shows the patched code. `KEEP_HOPS=1` runs it as published. The other 4 algorithms do not read this memory.

θ-PowerTCP takes the least RTT that a flow has seen for its base RTT. In this burst that is the RTT of its first packet, which waits for the packet that the first flow has on the wire. This is why the phase moves its peak queue the most.

## Differences

- margay's telemetry is exact. The INT header of the reference has units of 80 bytes for the queue, 128 bytes for bytes sent and 1 ns for time.
- ns-3 counts time in whole ns, so a packet takes 348 ns there and 348.8 ns in margay.
- Not run: Homa and the 255:1 incast of Figure 4.

## How to run

```console
$ reproductions/powertcp-2022/ns-3.sh powertcp 10 50
$ cargo run --release --features mimalloc --example powertcp_2022 -- powertcp senders=10 phase=50 seed=1
```

Both print the time since the start of the incast, the throughput of the port and its queue. The first run of the script fetches ns3-datacenter and builds it in `target/`.
