# ns-3.49

ns-3 at its release 3.49, commit `418210e8914e` of <https://github.com/nsnam/ns-3-dev-git/tree/ns-3.49>. Read on 2026-12-25: `src/internet/model/tcp-socket.cc`, `tcp-socket-base.cc`, `tcp-dctcp.cc`, `tcp-linux-reno.cc`, `tcp-l4-protocol.cc` and `tcp-prr-recovery.cc`. `tcp-vegas.cc` on 2026-12-26.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `DCTCP.shift_g` | 4, a gain of 1/16 | `DctcpShiftG` is 0.0625 in `tcp-dctcp.cc` |
| `DCTCP.initial_alpha` | 1,024, all | `DctcpAlphaOnInit` is 1.0 |
| `DCTCP.reduction` | `Prr` | `RecoveryType` is `TcpPrrRecovery` in `tcp-l4-protocol.cc`, and a socket does not grow its window while it reduces it. That class counts bytes and takes the first ACK twice, where margay counts whole segments |
| `DCTCP.min_cwnd` | 1 | ns-3 has none: `TcpDctcp::GetSsThresh` sets no minimum window after a cut for marks. One segment is the least margay can say |
| `TCP.initial_window` | 10 segments | `InitialCwnd` in `tcp-socket.cc` |
| `TCP.min_rto` | 1 s | `MinRto` in `tcp-socket-base.cc` |
| `TCP.delayed_ack` | 200 ms | `DelAckTimeout`, with a `DelAckCount` of 2, in `tcp-socket.cc` |
| `RENO.abc_limit` | no limit | `TcpLinuxReno`, which `TcpDctcp` extends, grows a window by the segments an acknowledgement covers (`tcp-linux-reno.cc`) |
| `RENO` | `Increase::PerWindow`, the count kept at a cut | `TcpLinuxReno::CongestionAvoidance` adds a segment once `m_cWndCnt` reaches the window, and nothing in `tcp-linux-reno.cc` sets that count to 0 at a cut |
| `VEGAS` | 2, 4 and 1 segments, the minimum RTT of a window | `Alpha`, `Beta` and `Gamma` in `tcp-vegas.cc`, and `m_minRtt` there |
| `TCP.mss`, `TCP.header_size` | 1,460 and 40 bytes | Not ns-3's. Its `SegmentSize` is 536 bytes by default, and every program we compared sets its own |

ns-3 uses `TcpCubic` unless a program sets `SocketType` (`tcp-l4-protocol.cc`). `TCP` here has ns-3's timers and initial window with NewReno.

The presets have ns-3's parameters, not all of its behavior. For example, its receiver can leave 2 segments unacknowledged until its timer expires if the ECN state changes between them ([reproductions/dctcp-2010](../../../reproductions/dctcp-2010/README.md#two-bottlenecks-on-the-testbed)).
