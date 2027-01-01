# The square root law of TCP

[Mathis, Semke, Mahdavi and Ott](https://doi.org/10.1145/263932.264023) (CCR 1997) model the throughput of a long TCP flow with loss rate p as MSS/RTT × C/√p. They derive C for 4 cases (Table 1) and check the model in ns version 1. margay's flow follows the law. Its C does not depend on the segment size or the RTT, and at a loss rate of 0.01% it is 1.2% to 2.4% below the derived values. With random loss margay is at most 1.1% below ns-2.35 up to a loss rate of 0.1%, and further below at higher rates.

## Setup

One NewReno flow crosses one switch over 100 Gb/s links, so no queue builds up, as in Section 3.1 of the paper. The link from the sender drops either every nth packet (periodic) or each packet with probability p (random). ACKs are not dropped. The paper does not say whether its link drops them. Segments are 1,460 bytes and the RTT is 60 ms unless stated. We discard the first 50 losses and measure 400 for periodic loss and 4,000 for random loss. C is the number of segments acknowledged per RTT times √p.

margay is `examples/mathis_1997.rs` with the preset [`mathis-1997`](../../src/model/presets/mathis-1997.md). ns-2 is [ns-2.tcl](ns-2.tcl) on ns-2.35, with the same sender (`Agent/TCP/Newreno` without limited transmit) and random loss.

## Periodic loss

The table shows C in margay. With delayed ACKs the receiver acknowledges every second packet. The sender counts such an ACK once, as in the paper's derivation, or for both segments (appropriate byte counting, RFC 3465).

| Loss rate | ACK for every packet | Delayed ACKs | Delayed ACKs, byte counting |
| --- | --- | --- | --- |
| 1% | 1.076 | 0.762 | 1.042 |
| 0.33% | 1.151 | 0.785 | 1.151 |
| 0.1% | 1.170 | 0.810 | 1.159 |
| 0.033% | 1.190 | 0.832 | 1.190 |
| 0.01% | 1.205 | 0.855 | 1.205 |
| derived in the paper | 1.22 | 0.87 | not derived |

With segments of 536, 1,460 and 4,312 bytes and one-way delays of 3, 30 and 300 ms, C at a periodic loss of 0.1% is 1.1700 in all 9 runs.

C stays below the derived value because a real sawtooth consists of whole RTTs. For a loss every 1,000 packets the arithmetic is short. The sender has 50 segments in flight and halves its window to 25. The RTT of the retransmission sends 25, the next 25 RTTs send 25 to 49, and the RTT of the next loss sends 50. That is 1,000 packets in 27 RTTs, so C is 999/27/√1000 = 1.170. The sawtooth of the law takes 25.8 RTTs. `tests/tcp.rs` checks the 27 RTTs, the 25 segments and C.

## Random loss

The table shows C over 3 seeds. The paper derives 1.31 with an ACK for every packet and 0.93 with delayed ACKs. margay measures 2,000 losses in each run, and ns-2 the last 90% of 10,000 to 100,000 s.

| Loss rate | ACK for every packet, ns-2.35 | margay | Delayed ACKs, ns-2.35 | margay |
| --- | --- | --- | --- | --- |
| 1% | 1.133 to 1.149 | 1.111 to 1.113 | 0.770 to 0.781 | 0.723 to 0.731 |
| 0.33% | 1.235 to 1.240 | 1.214 to 1.222 | 0.850 to 0.857 | 0.827 to 0.830 |
| 0.1% | 1.267 to 1.274 | 1.262 to 1.265 | 0.883 to 0.886 | 0.873 to 0.877 |
| 0.033% | 1.286 to 1.291 | 1.283 to 1.287 | 0.901 to 0.906 | 0.897 to 0.900 |
| 0.01% | 1.297 to 1.307 | 1.289 to 1.301 | 0.911 to 0.917 | 0.907 to 0.915 |

ns-2 halves the congestion window with its fraction where RFC 5681 halves the data in flight, and it also grows the window on the ACK that ends a recovery. Windows are small at a high loss rate, so the fraction counts there. With the same packets lost, 1 in 58, ns-2 gets 84,810 segments through in 1,000 s and margay 82,630. With ns-2's two rules in its sender, margay gets 84,977 through.

The law does not model timeouts. margay's sender has 37 to 54 of them in 2,000 losses at 1%, 3 to 5 at 0.1%, and at most 1 at 0.01%. With periodic loss it has none.

## Differences

- Section 3.5 of the paper fits C to its simulations of NewReno: 1.357 ± 0.055 with an ACK for every packet and 0.935 ± 0.045 with delayed ACKs. At a loss rate of 0.01% ns-2.35 is 4% and 2% lower, and margay 5% and 3%. The paper fits over many loss rates and leaves out runs with timeouts. We did not build ns version 1.
- The window has to grow in fractions of a byte. If RFC 5681's equation 3 is rounded to whole bytes, C at 0.01% drops to 1.176, since an ACK is worth only 9 bytes at a window of 160 segments.
- Not run: Tahoe, Reno, SACK and FACK, Sections 3.2 and 3.3, where queueing adds to the RTT, and the measurements on the Internet.

## How to run

```console
$ cargo run --release --features mimalloc --example mathis_1997
$ cargo run --release --features mimalloc --example mathis_1997 -- chance 1000 2 1460 30 1
$ sudo apt install ns2
$ ns reproductions/mathis-1997/ns-2.tcl 1000 2 30 40000 1
```

The last two commands are single runs: random loss of 1 in 1,000, delayed ACKs, a one-way delay of 30 ms and seed 1. margay's also has the segment size of 1,460 bytes, and ns-2's the 40,000 s to simulate.
