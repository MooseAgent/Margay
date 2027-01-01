# enachescu-2006

"Routers with Very Small Buffers" (Enachescu, Ganjali, Goel, McKeown and Roughgarden, INFOCOM 2006), <https://doi.org/10.1109/INFOCOM.2006.240>. Read on 2026-12-26 from the paper.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `PACKET_SIZE` | 1,000 bytes | Section III: "the size of packets is 1,000 bytes" |
| `BASE_RTT` | 100 ms on average | Section III. The paper adds "a random jitter to the propagation delay of the access links" and does not say how much: 80 to 120 ms is margay's choice |
| `RENO.receive_window` | 32 packets | Section III: the maximum window, above which cwnd may go |
| `RENO.mss`, `header_size` | 960 and 40 bytes | margay's division of a packet |
| `RENO.min_rto` | 1 s | margay's choice |
| `PACED.pacing` | a window over an RTT | Section III: a timer "which regulates the injection time of packets" |

The paper runs ns-2 for 1,000 s and counts from 200 s.
