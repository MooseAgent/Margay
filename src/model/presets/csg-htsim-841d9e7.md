# csg-htsim-841d9e7

htsim as Broadcom publishes it, <https://github.com/Broadcom/csg-htsim/tree/841d9e7>. Read on 2026-12-25: `sim/datacenter/main_ndp.cpp`, `sim/ndp.cpp` and `sim/cbrpacket.h`. Read on 2026-12-26: `sim/datacenter/main_swift.cpp`, `sim/swift.cpp`, `sim/swiftpacket.h` and `sim/swift_scheduler.cpp`. Read on 2026-12-27: `sim/datacenter/main_tcp.cpp`, `sim/tcp.cpp`, `sim/mtcp.cpp` and `sim/tcppacket.h`. Read on 2026-12-30: `sim/datacenter/main_eqds.cpp`, `sim/eqds.cpp` and `sim/eqdspacket.h`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `QUEUE_PACKETS` | 15 packets | `DEFAULT_QUEUE_SIZE` in `main_ndp.cpp` |
| `ndp(..).mss` | 9,000 bytes | `packet_size` in `main_ndp.cpp` |
| `ndp(..).header_size` | 64 bytes | `ACKSIZE` in `cbrpacket.h`, the size of a packet without its payload |
| `ndp(..).initial_window` | 15 packets | `cwnd` in `main_ndp.cpp` |
| `ndp(..).pull_interval` | a packet's time over 0.99 | `main_ndp.cpp` makes its pull pacers with a rate of 0.99 of the link |
| `ndp(..).class` | 1 | margay's: data in a class below headers and control, as htsim's queues serve headers first |
| `EQDS_MSS` and `EQDS_HEADER_SIZE` | 4,086 and 64 bytes | `packet_size` of 4,150 in `main_eqds.cpp`, less `_hdr_size` in `eqds.cpp` |
| `eqds(..)`, its `queue` and `window` | the caller's | `DEFAULT_QUEUE_SIZE` and `DEFAULT_CWND` in `main_eqds.cpp` are 35 and 50 packets |
| `eqds(..).rccc`, `grant_size` | 4,096 bytes | `_credit_per_pull` in `eqds.cpp`, 8 units of 512 bytes |
| `eqds(..).rccc`, `grant_interval` | 99% of the time of 4,198 bytes | `EqdsPullPacer` there: a packet of 4,160 bytes and a gap of 38 |
| `eqds(..).rccc`, `eqds` | true | `EqdsPullPacer::doNextEvent`, `EqdsSrc::spendCredit` and `EqdsSink::handlePullTarget` there |
| `EQDS_SPRAYING`, `EQDS_EVS` | `SkipOnce`, 64 | `nextEntropy`, `penalizePath` and `_max_penalty` there, `path_entropy_size` in `main_eqds.cpp` |
| `eqds(..).ack_gen_trigger` | every fourth full packet | `_bytes_unacked_threshold` in `eqds.cpp`, 16,384 bytes, which counts headers too |
| `eqds(..).rto` | 150 µs and 6 full queues | `_min_rto` in `main_eqds.cpp`. Its RTO does not grow |
| `SWIFT.mss` and `.header_size` | 4,000 and 0 bytes | `packet_size` in `main_swift.cpp`. A packet has no more bytes than its payload |
| `SWIFT.ack_size` | 40 bytes | `ACKSIZE` in `swiftpacket.h` |
| `SWIFT.ack_every` | every packet | `SwiftSubflowSink::receivePacket` in `swift.cpp` |
| `SWIFT.class` and `.ack_class` | one class | its queues are first in, first out |
| `SWIFT.nack_interval` and `.rto` | none | margay's: for queues that lose nothing. That simulator recovers as TCP does |
| `SWIFT.reschedule` | true | margay's: that simulator keeps the time its pacer has set |
| `swift(..).initial_window` | 15 packets | `cwnd` in `main_swift.cpp` |
| `swift(..).additive_increase`, `.decrease_factor`, `.max_decrease` | 1, 0.8, 0.5 | `_ai`, `_beta` and `_max_mdf` in `swift.cpp`, each a guess by its comment |
| `swift(..).min_cwnd` and `.max_cwnd` | 0.0025 and 1,000 packets | `_min_cwnd` of 10 bytes and `_max_cwnd` there |
| `swift(..).base_target` | 20 µs, and one `hop_target` | `_base_delay` there. It adds its `_h` for each link, one more than switches |
| `swift(..).hop_target` | 3,053,435 ps | `_h` there, `_base_delay` over 6.55 |
| `swift(..).flow_scaling` | 100 µs from 0.1 to 100 packets | `_fs_range`, `_fs_min_cwnd` and `_fs_max_cwnd` there |
| `TCP.mss` and `.header_size` | 1,460 and 40 bytes | margay's split of packets of 1,500 bytes, `DEFAULTDATASIZE` in `network.cpp`, and ACKs of 40, `ACKSIZE` in `tcppacket.h`. There a packet is all payload |
| `TCP.initial_window` | 10 packets | `_cwnd` in `tcp.cpp`. Its slow start ends at 100 packets, margay's at the first loss |
| `TCP.recovery` | NewReno | `TcpSrc::receivePacket` in `tcp.cpp` |
| `TCP`, minimum RTO | 250 ms | there too. The first RTO is 3 s there, and the minimum in margay |
| `TCP.class` and `.ack_class` | 1 and 0 | margay's: its ACKs reach the sender at once, by no queue |

[reproductions/ndp-2017](../../../reproductions/ndp-2017/README.md), [reproductions/eqds-2022](../../../reproductions/eqds-2022/README.md) and [reproductions/swift-2020](../../../reproductions/swift-2020/README.md) compare the simulators with these values.
