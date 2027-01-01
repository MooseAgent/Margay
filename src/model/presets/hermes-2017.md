# hermes-2017

"Resilient Datacenter Load Balancing in the Wild" (Zhang et al., SIGCOMM 2017), <https://doi.org/10.1145/3098822.3098841>. Read on 2026-12-31: Sections 3 to 5. Where the paper is silent, the values are those of the authors' ns-3, [`ns3-load-balance-41a1350`](ns3-load-balance-41a1350.md), `src/tlb/model/ipv4-tlb.cc`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `ecn` | 40% | Table 4, T_ECN |
| `low_rtt` | base RTT + 20 µs | Table 4, T_RTT_low |
| `HOP_DELAY` | 80 µs | Section 5.1, the one-hop delay of the simulations |
| `high_rtt` | base RTT + 1.5 x `HOP_DELAY` | Table 4, T_RTT_high |
| `better_ecn` | 5% | Table 4, Delta_ECN |
| `better_rtt` | `HOP_DELAY` | Table 4, Delta_RTT |
| `rate` | 30% of the link speed | Table 4, R |
| `sent` | 600 kB | Table 4, S. It counts from a flow's last move on, as `UpdateFlowPath` has it |
| `probes` | 500 µs | Table 4 |
| `timeouts` | 3 | Section 3.1.2 and Algorithm 1 |
| `loss`, `loss_period` | 1% in 10 ms | Section 3.1.2 |
| `grace` | 1 ms | `RetransFlow`. The paper does not say how it tells loss from reordering |
| `decay` | 20% each 30 µs | `DreAlpha` and `DreTime`. The paper has the DRE of CONGA and does not give its constants |
| `gain` | 50% | `SmoothAlpha`. The paper does not say how samples of a path are averaged |
| `ack_pause` | 300 µs | `AckletTimeout`. The paper does not say how ACKs take their paths |

margay's choices: a path without a sample is gray. A path that has failed stays so. After a pause the ACKs of a flow take another path than before, which the code of the authors does after 1 ms.
