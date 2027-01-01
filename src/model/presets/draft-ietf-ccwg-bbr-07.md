# draft-ietf-ccwg-bbr-07

"BBR Congestion Control" (Cardwell, Swett and Beshay), <https://datatracker.ietf.org/doc/draft-ietf-ccwg-bbr/07/>, the specification of BBR version 3. Read on 2026-12-26 in the [repository of the draft](https://github.com/ietf-wg-ccwg/draft-cardwell-ccwg-bbr), at the tag of version 07 and at commit `3e31426` of 2026-12-20, which corrects some of its pseudocode and which `tcp/bbr3.rs` follows.

| Preset | Value | Name in the draft |
| --- | --- | --- |
| `bbr3.pacing_margin` | 1% | `PacingMarginPercent` |
| `bbr3.loss_threshold` | 2% | `LossThresh` |
| `bbr3.beta` | 0.7 | `Beta` |
| `bbr3.headroom` | 0.15 | `Headroom` |
| `bbr3.full_loss_count` | 6 | `StartupFullLossCnt` |
| `bbr3.min_probe_wait`, `max_probe_wait` | 2 s and 3 s | `T_bbr`, 2 s and up to 1 s more at random |
| `bbr3.probe_rounds` | 63 | the bound in `IsRenoCoexistenceProbeTime` |
| `bbr3.min_rtt_window` | 10 s | `MinRTTFilterLen` |
| `bbr3.probe_rtt` | 200 ms | `ProbeRTTDuration` |

The gains of each state are in `tcp/bbr3.rs`: of the pacing rate 2.77, 0.5, 0.9, 1, 1, 1.25 and 1, and of cwnd 2, 2.25 in ProbeBW_UP, and 0.5 in ProbeRTT. TCP itself is `bbr_2016::TCP`.
