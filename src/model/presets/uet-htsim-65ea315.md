# uet-htsim-65ea315

The simulator of the Ultra Ethernet Consortium, <https://github.com/ultraethernet/uet-htsim/tree/65ea315>. Read on 2026-12-25 and 26: `htsim/sim/uec.cpp`, `htsim/sim/uec_mp.cpp` and `htsim/sim/datacenter/main_uec.cpp`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `MSS`, `HEADER_SIZE` | 4,086 and 64 bytes | `packet_size` of 4,150 in `main_uec.cpp`, less `UecSrc::_hdr_size` in `uec.cpp` |
| `EVS` | 64 | `path_entropy_size` in `main_uec.cpp` |
| `DELAY` | 1 µs | `hop_latency` in `main_uec.cpp` |
| `FAST_INCREASE_BELOW` | 1 µs | `fast_increase` in `uec.cpp` |
| `DELAY_GAIN` | 0.0125 | `_delay_alpha` in `uec.cpp` |
| `DRAINED_DELAY` | 0.25 | `update_delay` in `uec.cpp`: a sample above target on a packet without ECN-CE counts as a quarter of the base RTT |
| `rto(..)` | 15 µs and six times the drain time of a queue | `main_uec.cpp`, where it sets `UecSrc::_min_rto` |
| `nscc(..).fi`, `eta`, `alpha` | the standard's, with the payload of 4,086 bytes for the MTU | `initNsccParams` in `uec.cpp` uses `_mss` |
| `nscc(..).qa_threshold` | 4 times the target | `initNsccParams`, with trimming and without |
| `nscc(..).average_for_invalid` | true | `processAck`: an ACK without a valid RTT is taken to have the average delay |
| `REPS` | 8 values, frozen for 10 ms | `repsBufferSize` and `exit_freeze_after` in `buffer_reps.cpp` |
| `rccc(..).grant_size` | 16,384 bytes | `UecSink::_credit_per_pull`: four packets of 4,096 bytes, whatever their size is set to |
| `rccc(..).grant_interval` | their time at 99% of the link | `main_uec.cpp` makes each `UecPullPacer` with a rate of 0.99 |
| `rccc(..).share` | true | `computePullTarget` in `uec.cpp` divides what it asks for by `activeSources()` |
| `SPRAYING` | `Recycle` | `mixed`, the default of `-load_balancing_algo`: `UecMpMixed` in `uec_mp.cpp` |
| `uet(..).ack_gen_trigger` | 16,128 bytes of payload | `UecSink::_bytes_unacked_threshold` is 16,384 bytes of whole packets, which four full packets pass. Less four headers, four payloads pass it |
| `uet(..).ack_gen_min_pkt_add` | 0 | The sink counts the bytes of a packet as they are |
| `uet(..).rto_doublings` | 0 | `startRTO`: a packet is timed for `_min_rto`, however often it was sent |
| `uet(..).early_loss` | none | Without `-sleek`, a loss is found by a NACK or by the RTO |
| `uet(..).class`, `rtx_class` | 1 | margay's: data in a class below ACKs and NACKs |
| `uet(..).probe_interval` | the RTO | margay's: this simulator has no ports that fail |

An entropy value is passed over once after ECN, 4 times after a NACK and 15 times after a timeout (`src/model/paths/spray.rs`), as in `UecMpBitmap`.

margay differs from this simulator in five rules. When several entropy values in a row are to be passed over, each uses up one of its times, as in Section 3.6.16.4 of the standard, where this simulator counts the first alone. A SACK covers 64 packets from a multiple of 64 on, and each ACK takes the next 64, round and round from the lowest packet missing to the highest that arrived, where this simulator starts at the packet that caused the ACK. The flows between two hosts share one connection and its window, where this simulator gives each its own. And a packet that waits for its ACK until the RTO is sent again, with RCCC as soon as there is credit, where this simulator first asks for an ACK with a packet of its own, an RTS, and takes the packet back if that says it has arrived. The largest window is a packet at least. It follows the lowest RTT, and that of a packet of a few bytes over cables of a few meters is too short for a full one. A window below a packet sends nothing, and neither this simulator nor the standard's pseudocode (`update_base_rtt`) rules it out.
