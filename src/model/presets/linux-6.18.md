# linux-6.18

The Linux kernel at its tag v6.18, <https://github.com/torvalds/linux/tree/v6.18>. Read on 2026-12-25: `include/net/tcp.h`, `net/ipv4/tcp_cong.c`, `net/ipv4/tcp_dctcp.c` and `net/ipv4/tcp_input.c`, on 2026-12-27 `net/ipv4/tcp_plb.c`, `net/ipv4/tcp_timer.c` and `net/ipv4/tcp_ipv4.c`, on 2026-12-29 `net/ipv4/tcp_cubic.c` and `net/ipv4/tcp_output.c`, and on 2026-12-30 `net/ipv4/tcp_recovery.c`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `DCTCP.shift_g` | 4, a gain of 1/16 | `dctcp_shift_g` in `tcp_dctcp.c` |
| `DCTCP.initial_alpha` | 1,024, all | `dctcp_alpha_on_init` is `DCTCP_MAX_ALPHA` |
| `DCTCP.reduction` | `Prr` | `tcp_cwnd_reduction` brings the window down as acknowledgements come, and `tcp_cong_control` does not grow it meanwhile (`tcp_input.c`). A reduction ends when something sent after its start is acknowledged |
| `DCTCP.min_cwnd` | 2 | `dctcp_ssthresh` |
| `DCTCP.whole_segments` | yes | `snd_cwnd` counts packets, and `dctcp_ssthresh` rounds down what it takes off |
| `TCP.initial_window` | 10 segments | `TCP_INIT_CWND` in `tcp.h` |
| `TCP.min_rto` | 200 ms | `TCP_RTO_MIN` is HZ/5. Linux's first timeout is 1 s (`TCP_TIMEOUT_INIT`), and margay has one number for both |
| `TCP.rto_rule` | `Linux` | The 4 RTTVAR in the RTO are 200 ms at least (`tcp_rtt_estimator` and `__tcp_set_rto`). `tcp_xmit_retransmit_queue` starts the timer again when it sends the first segment again |
| `TCP.timer_margin` | 2 ms | `TCP_TIMEOUT_MIN_US` in `tcp.h`. `tcp_schedule_loss_probe` (`tcp_output.c`) waits so much longer than 2 RTTs, and with 1 segment in flight the least RTO longer. `tcp_rack_mark_lost` (`tcp_recovery.c`) waits so much longer for a segment that is late. Both wait for the RTO at most. Linux counts them in jiffies of 1 to 10 ms, and margay's timers are exact |
| `TCP.delayed_ack` | 40 ms | `TCP_DELACK_MIN` is HZ/25. Linux's wait moves between that and 200 ms (`TCP_DELACK_MAX`) and it ACKs at once in some states. margay holds a lone segment for one fixed time |
| `TCP.protective_reroute` | yes | `tcp_write_timeout` picks a new `sk_txhash`, and with it a new IPv6 flow label, unless `net.core.txrehash` is 0. A receiver does when a segment comes again with another flow label (`tcp_rcv_spurious_retrans`), the first time already. margay's does the second time, as the paper says |
| `PLB` | 12 RTTs with half the packets marked, 3 if nothing is in flight, and none for 60 s after an RTO | `tcp_plb_rehash_rounds`, `tcp_plb_cong_thresh`, `tcp_plb_idle_rehash_rounds` and `tcp_plb_suspend_rto_sec`. Linux adds a random time of up to 60 s. `tcp_plb_enabled` is 0 |
| `RENO.abc_limit` | no limit | `tcp_slow_start` and `tcp_cong_avoid_ai` in `tcp_cong.c` grow a window by the packets an acknowledgement covers, however many |
| `RENO` | `Increase::PerWindow`, the count starting again at a cut | `tcp_cong_avoid_ai` adds a packet once `snd_cwnd_cnt` reaches the window, and `tcp_init_cwnd_reduction` and `tcp_enter_loss` set that count to 0 (`tcp_input.c`) |
| `CUBIC` | C of 0.4, β of 0.7, fast convergence, HyStart | `tcp_cubic.c`: `bic_scale` is 41 and `beta` 717 of 1,024, `fast_convergence` and `hystart` are 1 |
| `TCP.mss`, `TCP.header_size` | 1,460 and 40 bytes | Not Linux's: margay's packet of 1,500 bytes |

`LinuxCubic` and `Reduction::Prr` are written from this source and count whole segments as it does. The observation window for DCTCP's α is that of RFC 8257, which is 1 segment longer than in `dctcp_update_alpha`. Loss recovery is NewReno, where Linux has SACK and RACK-TLP: `Recovery::Rack` is the choice for those. No preset here has been compared with a running kernel.
