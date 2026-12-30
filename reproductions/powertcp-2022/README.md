# PowerTCP

[PowerTCP](https://www.usenix.org/conference/nsdi22/presentation/addanki) (Addanki, Michel and Schmid, NSDI 2022) sets the window of a flow from the queue length and its gradient, which switches write into the packets. Figure 4 of the paper has a 10:1 incast of 5 algorithms. We run this incast in margay and in the ns-3 that the authors [published](https://github.com/inet-tub/ns3-datacenter), with 4 of them, PowerTCP, θ-PowerTCP, HPCC and TIMELY, and with DCQCN and DCTCP. For all 6 the peak queue agrees within 3% and the average queue within 4%.

## Setup

One host sends to another on the same switch at 25 Gb/s. After 2 ms, 10 more hosts start sending to it at once, and no flow ends. We sample the port to the receiver every 6.96 µs for 2 ms. All flows use RoCEv2 with a window of rate × base RTT, as the authors' script sets it.

The reference is the authors' `powertcp-evaluation-burst` at commit `4dd55d8` with their configuration, run by [ns-3.sh](ns-3.sh). margay is `examples/powertcp_2022.rs` with the preset [`ns3-datacenter-4dd55d8`](../../src/model/presets/ns3-datacenter-4dd55d8.md).

## Results

The table shows the peak queue, the integral of the queue over time, the mean queue in the second millisecond, and the bytes the port could have sent after the first 20 µs but did not. margay has the range over 5 seeds, which decide on ECN marks and on the order of packets that arrive at the same moment.

| Algorithm | Simulator | Peak queue, kB | Queue integral, B·s | Mean after 1 ms, kB | Lost throughput, kB |
| --- | --- | --- | --- | --- | --- |
| HPCC | ns-3 | 543.9 | 61.9 | 1.6 | 354 |
| | margay | 549.4 to 554.8 | 62.8 to 64.0 | 1.2 to 1.6 | 359 to 375 |
| PowerTCP | ns-3 | 312.8 | 47.9 | 2.1 | 11 |
| | margay | 315.0 to 321.6 | 47.5 to 48.2 | 2.1 to 2.3 | 23 to 30 |
| θ-PowerTCP | ns-3 | 216.9 | 17.0 | 1.7 | 50 |
| | margay | 210.4 to 211.5 | 16.1 to 16.5 | 1.7 to 1.9 | 76 to 118 |
| TIMELY | ns-3 | 1,042.3 | 390.0 | 139.9 | 1,043 |
| | margay | 1,042.3 | 394.0 to 395.3 | 137.8 to 139.1 | 1,031 to 1,034 |
| DCQCN | ns-3 | 694.8 | 341.2 | 252.8 | 2,505 |
| | margay | 682.2 to 716.8 | 338.5 to 350.5 | 250.2 to 257.7 | 2,450 to 2,524 |
| DCTCP | ns-3 | 600.5 | 453.7 | 160.8 | 50 |
| | margay | 587.9 to 605.7 | 442.6 to 453.8 | 154.6 to 161.4 | 55 |

Both reproduce what the paper says of the 4 in its figure. PowerTCP and θ-PowerTCP have the smallest queues and lose little throughput. HPCC drains the queue too, but leaves the link idle for a while, and TIMELY neither controls the queue nor keeps the link busy. DCQCN, which the figure does not have, does as TIMELY does, and DCTCP keeps the link busy with a longer queue.

## The first ACK of a flow

PowerTCP needs 2 ACKs to compute the gradient of a queue. The published code compares the first ACK of a flow with uninitialized memory, so the start of a flow is not deterministic: 3 runs with one configuration had a peak queue of 225.6, 240.9 and 243.1 kB. [ns3-datacenter.patch](../ns3-datacenter.patch) initializes that memory to 0, and every run then has 312.8 kB. The table shows the patched code. `KEEP_HOPS=1` runs it as published. The other 5 algorithms do not read this memory.

## Differences

- margay's telemetry is exact. The INT header of the reference has units of 80 bytes for the queue, 128 bytes for bytes sent and 1 ns for time.
- Not run: Homa and the 255:1 incast of Figure 4.

## How to run

```console
$ reproductions/powertcp-2022/ns-3.sh powertcp
$ cargo run --release --features mimalloc --example powertcp_2022 -- powertcp seed=1
```

Both print the time since the start of the incast, the throughput of the port and its queue. The first run of the script fetches ns3-datacenter and builds it in `target/`.
