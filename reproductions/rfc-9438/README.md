# CUBIC

[RFC 9438](https://www.rfc-editor.org/rfc/rfc9438) (Xu, Ha, Rhee, Goel and Eggert, 2023) specifies CUBIC. Section 5 derives the average window of a flow with loss rate p: 1.054 (RTT/p)^0.75 segments, or the window of Reno where that is larger. Where Reno's window is larger, margay's CUBIC is within 4% of margay's Reno. Where the cubic function is larger, margay follows it from loss to loss within 2% in time and 1% in window. Its average over 200 losses is then 7% to 8% above the RFC's value, which is a limit that the function itself approaches slowly.

## Setup

One flow crosses one switch over 100 Gb/s links, so no queue builds up. The RTT is 100 ms or 10 ms, as in Tables 1 and 2 of the RFC, and the link drops every 1/p-th packet, the loss model of its derivation. C is 0.4 and β is 0.7. Fast convergence is off, as Section 4.7 recommends for a flow that is alone. We discard the first 50 losses and measure 200. No run has a timeout.

margay is `examples/rfc_9438.rs` with the preset [`rfc-9438`](../../src/model/presets/rfc-9438.md). The model is written from the RFC in integers.

## CUBIC region

The table shows the average window in segments at an RTT of 100 ms, where the cubic function is above Reno's window. The third column computes the RFC's function in floating point, starting from the first window that margay measured.

| Loss rate | margay | Cubic function | RFC 9438, Table 1 | margay, fast convergence |
| --- | --- | --- | --- | --- |
| 0.01% | 200.2 | 205.1 | 187 | 172.4 |
| 0.001% | 1,142.3 | 1,159.0 | 1,054 | 1,005.6 |

margay is 2.4% and 1.4% below the function. The window does not grow during the RTT of fast recovery, which is 1 RTT in about 50 and 88, and the function has no such RTT. We did not trace the rest. With fast convergence, which is meant for flows that share a link, the average is 8% and 5% below the RFC's value.

The RFC's value assumes that every loss finds the same window as the loss before. That window is a fixed point which the function approaches only as one over the root of the number of losses. By our arithmetic, at 0.001% a flow that starts 20% above it is still 12.4% above after 50 losses, 6.3% after 250 and 0.3% after 100,000. Slow start leaves a flow above it. `tests/tcp.rs` checks each epoch against the function: the next loss comes within 2% of its time and finds a window within 1% of its window.

## Reno-friendly region

The table shows the average window where Reno's window is larger and CUBIC has to match it (Section 4.3). margay's Reno is the C measured for [the square root law](../mathis-1997/README.md) at that loss rate, over √p.

| RTT | Loss rate | margay, CUBIC | margay, Reno | √(1.5/p) | RFC 9438 |
| --- | --- | --- | --- | --- | --- |
| 100 ms | 1% | 10.4 | 10.8 | 12.2 | 12 |
| 100 ms | 0.1% | 37.9 | 37.0 | 38.8 | 38 |
| 10 ms | 1% | 10.4 | 10.8 | 12.2 | 12 |
| 10 ms | 0.1% | 36.8 | 37.0 | 38.7 | 38 |
| 10 ms | 0.01% | 120.8 | 120.5 | 122.3 | 120 |
| 10 ms | 0.001% | 385.4 | 385.8 | 387.3 | 379 |

At 100 ms and 0.1% the cubic function overtakes Reno's window late in an epoch, which puts CUBIC 2.4% above Reno.

## Differences

- HyStart++ (RFC 9406), which the RFC recommends, is not implemented.
- The model follows the RFC. It has not been compared with Linux's `tcp_cubic.c` or ns-3.49's `TcpCubic`.
- Loss rates of 0.0001% and below are not run. At 100 ms an epoch then takes 38 s, and the average after 250 losses would be as far from the fixed point as above.

## How to run

```console
$ cargo run --release --features mimalloc --example rfc_9438
$ cargo run --release --features mimalloc --example rfc_9438 -- 100 100000
```

The second command is a single run with an RTT of 100 ms and a loss every 100,000 packets.
