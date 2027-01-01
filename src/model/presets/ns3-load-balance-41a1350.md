# ns3-load-balance-41a1350

The ns-3 in which the authors of "Resilient Datacenter Load Balancing in the Wild" (Hermes, Zhang et al., SIGCOMM 2017) wrote load balancing schemes, <https://github.com/snowzjx/ns3-load-balance/tree/41a13506>. Read on 2026-12-26: `examples/load-balance/conga-simulation-large.cc`, `src/conga-routing`, `src/letflow-routing`, `src/drill-routing`, `src/traffic-control/model/red-queue-disc.cc`, `src/internet/model/tcp-socket-base.cc` and `tcp-dctcp.cc`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `SPEED`, `SLOW_SPEED` | 10 Gb/s, and a fifth of it | `spineLeafCapacity` and `asymCapacity2` in the example |
| `DELAY` | 10 µs | `linkLatency` |
| `QUEUES` | marks from 65 packets of 1,400 bytes, holds 600 | `RED_QUEUE_MARKING` and `BUFFER_SIZE`. The device below holds 10 packets more, which this queue does not see |
| `TCP.mss`, `header_size` | 1,400 and 54 bytes | `PACKET_SIZE`, and TCP with timestamps, IP and PPP |
| `TCP.initial_window` | 10 | `InitialCwnd` |
| `TCP.handshake` | 5 ms, 6 SYNs | `ConnTimeout`, and `ConnCount` of `TcpSocket` |
| `TCP.max_burst` | 2 | `SendPendingData` in `tcp-socket-base.cc` leaves its loop after two segments, so the first window is 2 in effect |
| `TCP.min_rto` | 5 ms | `MinRto` |
| `TCP.limited_transmit` | true | `LimitedTransmit` |
| `TCP.ack_duplicates` | false | `DoForwardUp`: the ACK for a segment that arrived before is commented out |
| `TCP.dctcp` | g 1/16, α 1 at first, one cut a window and no growth until it is acknowledged | `tcp-dctcp.cc`, and `CA_CWR` in `tcp-socket-base.cc` |
| `CONGA` | Tdre 30 µs, α 0.2, 3 bits, 10 ms | the example, and the constructor of `Ipv4CongaRouting`. margay stops at 7, the most that 3 bits say, where this goes on |
| `FLOWLETS` | 65,536 | margay's. This simulator has an entry for every flow |

The pause between flowlets is 500 µs for LetFlow and CONGA alike. DRILL looks at 2 random queues and the best one of last time. It keeps that one for each host a packet may be for, where margay keeps it for each leaf, as the paper does for each set of next hops.
