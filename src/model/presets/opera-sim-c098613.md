# opera-sim-c098613

The simulator that the authors of "Expanding across time to deliver bandwidth efficiency and low latency" (Mellette et al., NSDI 2020) published, an htsim with the topology of Opera, <https://github.com/TritonNetworking/opera-sim/tree/c0986138>. Read on 2026-12-26: `src/opera`, `topologies/opera_dynexp_topo_gen`, `Figure8_shuffle` and `Figure9_websearch`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `SPEED` | 10 Gb/s | `HOST_NIC` and `CORE_TO_HOST` in `datacenter/main.h` |
| `DELAY` | 500 ns | `delay_ToR2ToR` in `main_ndp_dynexpTopology.cpp`. A link to a host has no delay |
| `GUARD` | 48.8 µs and 1.7 µs | the first two of the slice times in the second line of a topology file, which `defineTopology_simple_1path.m` works out from the diameter and the queues |
| `RECONFIGURATION` | 10 µs | the third |
| `ndp(..).mss`, `header_size` | 1,436 and 64 bytes | `DEFAULT_PACKET_SIZE` and `DEFAULT_HEADER_SIZE` in `main_ndp_dynexpTopology.cpp` |
| `ndp(..).initial_window` | 20 packets for Figure 9 | `-cwnd` in `Figure9_websearch/opera/sim/run.sh` |
| `ndp(..).pull_interval` | the time of 1,436 bytes | `NdpPullPacer`, with `-pullrate 1` |
| `ROTOR_LB.mss`, `header_size` | 1,436 and 64 bytes | `_mss` and `_hdr` in `rlbmodule.cpp` |
| `ROTOR_LB.guard` | 1.7 µs | `_slot_time` there: a host sends until the second of the slice times before the reconfiguration |
| `ROTOR_LB.indirect` | off | Section 5.2 of the paper, for Figure 8 |
| `ndp(..).class` | 1 | margay's: data in a class below headers and control |
| `QUEUES` | 8 packets of data, and as many bytes of headers | `-q 8`, and `CompositeQueue`, which gives both queues the same size |

margay serves headers ahead of data always, where `CompositeQueue` serves 640 bytes of headers and then 1,500 of data while it has both. A receiver there paces the PULLs of each flow by itself, and margay's all of them together, as the NDP paper has it.

opera-sim shares out each slot for all hosts at once. In margay hosts offer and accept, and `ROTOR_LB.answer_delay`, 5 µs for the offers of a rack to arrive, is margay's own choice.
