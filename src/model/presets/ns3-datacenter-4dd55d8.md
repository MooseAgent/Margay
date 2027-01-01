# ns3-datacenter-4dd55d8

The simulator that the authors of PowerTCP and ABM published, an ns-3.39 with the RDMA model of the HPCC authors, <https://github.com/inet-tub/ns3-datacenter/tree/4dd55d8>.

Read on 2026-12-25 for PowerTCP: `src/point-to-point/model/rdma-hw.cc`, `rdma-queue-pair.cc`, `switch-node.cc` and `switch-mmu.cc`, and in `examples/PowerTCP` the program `powertcp-evaluation-burst.cc` with `config-burst.txt` and `topology-256.txt`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `MSS` | 1,000 bytes | `PACKET_PAYLOAD_SIZE` |
| `HEADER_SIZE`, `TELEMETRY_SIZE`, `TIMESTAMP_SIZE` | 48, 42 and 8 bytes | `CustomHeader::GetStaticWholeHeaderSize` and `IntHeader::GetStaticSize` |
| `ACK_SIZE`, `TELEMETRY_ACK_SIZE` | 60 and 88 bytes | `RdmaHw::ReceiveUdp`: 34 bytes and `qbbHeader`, padded to 60 |
| `BASE_RTT` | 28.96 µs | `maxRtt`, which the program works out from the topology and prints |
| `MIN_RATE` | 100 Mb/s | `MIN_RATE` |
| `roce(..).ack_every` | 1 byte: every packet | `L2_ACK_INTERVAL` |
| `roce(..).nack_interval` | 500 µs | default of `NACKGenerationInterval` |
| `roce(..).class`, `ack_class` | 1 and 1 | `ACK_HIGH_PRIO` 0 |
| `roce(..).reschedule` | true for HPCC and PowerTCP | they set a rate by `ChangeRate`, which moves `m_nextAvail`. The others do not |
| `hpcc(..)` | η 0.95, maxStage 5, additive increase of 50 Mb/s | `U_TARGET`, `MI_THRESH`, `RATE_AI`. One rate for the path: `MULTI_RATE` 0 |
| `powertcp(..)` | γ 0.9, additive increase of 150 Mb/s, η 0.95, minimum current of half the link speed | `RdmaHw::UpdateRatePower` |
| `theta_powertcp(..)` | γ 0.7, and power against 1.05 base RTTs | the same function, with `PowerTCPdelay` |
| `timely(..)` | α 0.875, β 0.8, 50 µs, 500 µs and 20 µs for T_low, T_high and D_minRTT | defaults of `TimelyAlpha` and the like |
| `timely(..).additive_increase`, `hyper_increase`, `hyper_after` | 50 Mb/s, and 100 Mb/s after 5 in a row | `RATE_AI`, `RATE_HAI`, `UpdateRateTimely` |
| `dcqcn(..)` | g 1/256, α every 1 µs, cuts every 4 µs, increase every 900 µs, 1 step of fast recovery, 50 and 100 Mb/s | `EWMA_GAIN`, `ALPHA_RESUME_INTERVAL`, `RATE_DECREASE_INTERVAL`, `RP_TIMER`, `FAST_RECOVERY_TIMES`, `RATE_AI`, `RATE_HAI` |
| `dcqcn(..).clamp_target` | false | `CLAMP_TARGET_RATE` |
| `dctcp(..)` | g 1/256, additive increase of 1 Gb/s | `EWMA_GAIN`, `DCTCP_RATE_AI` |
| `window_rtt` of all of them | what the rate sends in the base RTT | `script-burst.sh yes`: `HAS_WIN` and `VAR_WIN` for every algorithm |
| `marking(..)` | 4 kB and 16 kB for each Gb/s, Pmax 0.2 | `KMIN_MAP`, `KMAX_MAP`, `PMAX_MAP`: 100 kB and 400 kB at 25 Gb/s |
| `buffer(..)` | 4 MiB besides the headroom, a pause at 1/8 of what is free | `BUFFER_SIZE`, and `SetAlphaIngress` in the program. The headroom of a port is three times its bandwidth-delay product |

margay's telemetry is exact, where the header there rounds a queue to 80 bytes, bytes sent to 128 and time to 1 ns.

Read on 2026-12-26 for ABM: `src/traffic-control/model/gen-queue-disc.cc`, `src/internet/model/tcp-socket-base.cc`, and in `examples/ABM` the program `abm-evaluation.cc` with `run-main.sh` and `alphas`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `abm()`, `alphas` | 1 for ACKs, 0.5 for data | the file `alphas` |
| `abm()`, `is_unscheduled` | the first 100 kB of a flow, and ACKs | `RTTBytes`, and `AddSocketTags`, which marks a packet by the bytes its socket has sent |
| `abm()`, `unscheduled_alpha` | 1,024 | default of `alphaUnsched`. The paper has 64 |
| `abm()`, `congested` | in part up to 28 kB, in full from there on | default of `sat`: 20 packets of 1,400 bytes. The paper has 0.9 of the threshold |
| `TCP`, `mss` and `header_size` | 1,400 and 66 bytes | `PACKET_SIZE`. PPP, IPv4, and TCP with timestamps |
| `TCP`, `initial_window` | 46 segments | `InitialCwnd` is 55, but the window in the SYN ACK is 65,535 bytes at most. The first ACK lifts that |
| `TCP`, minimum RTO | 10 ms | `rto` |
| `TCP`, `recovery` | `Sack` | `TcpTxBuffer`, which counts what has arrived after a segment |
| `TCP`, `class` | 1, and 0 for ACKs | `priority` of the applications |
