# flowbender-2014

Kabbani, Vamanan, Hasan and Duchene, "FlowBender: Flow-level Adaptive Routing for Improved Latency and Throughput in Datacenter Networks", CoNEXT 2014, <https://doi.org/10.1145/2674005.2674985>. Read on 2026-12-27.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `FLOWBENDER.congestion_threshold` | 5% of the ACKs of an RTT | T, Section 4.2.1. The paper moves a flow above 5%, and margay at 5% too |
| `FLOWBENDER.rounds` | 1 | N, Section 4.2.1 |
| `FLOWBENDER.suspend_after_rto`, `TCP.protective_reroute` | none, and yes | Section 3.3.2: a flow also moves after an RTO |
| `TCP.min_rto` | 10 ms | Section 4.2.1 |
| `TCP.dctcp.shift_g` | 4, a gain of 1/16 | Section 4.2.1 |
| `MARKING` | above 90 kB | Section 4.2.1 |
| `PATHS` | 8 | Section 4.2.2: 8, 16 and 24 flows are 1, 2 and 3 for each route on average. 4 pods share 8 cores (Section 4.2.1) |
| `HOST_LINK`, `LATENCY` | 20 µs and 1 µs | Section 4.2.1: host and switch delay. 4 hosts and 10 switches there and back make its RTT of 90 µs |

`FLOWBENDER.idle_rounds` is for connections that carry several flows, which the paper does not have.
