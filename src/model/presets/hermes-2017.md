# hermes-2017

"Resilient Datacenter Load Balancing in the Wild" (Zhang et al., SIGCOMM 2017), <https://doi.org/10.1145/3098822.3098841>. Read on 2027-01-01: Sections 3 to 5. Table 4 has a range for most parameters, and Section 3.3 the value that the authors use. Where the paper is silent, the values are those of the authors' ns-3, [`ns3-load-balance-41a1350`](ns3-load-balance-41a1350.md), `src/tlb/model/ipv4-tlb.cc`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `ecn` | 40% | Table 4, T_ECN |
| `low_rtt` | base RTT + 20 µs | Section 3.3, T_RTT_low. Table 4 has 20 µs to 40 µs |
| `HOP_DELAY` | 80 µs | Section 3.3, the one-hop delay of the simulations: the time of a link for as many bytes as its queue holds when ECN begins to mark |
| `high_rtt` | base RTT + 1.5 x `HOP_DELAY` | Table 4, T_RTT_high. The simulations of the paper have 180 µs |
| `better_ecn` | 5% | Section 3.3, Delta_ECN. Table 4 has 3% to 10% |
| `better_rtt` | `HOP_DELAY` | Table 4, Delta_RTT |
| `rate` | 30% of the link speed | Section 3.3, R. Table 4 has 20% to 40% |
| `sent` | 600 kB | Section 3.3, S. Table 4 has 100 kB to 800 kB. It counts from a flow's last move on, as `UpdateFlowPath` has it |
| `probes` | 500 µs | Section 3.3. Table 4 has 100 µs to 500 µs |
| `timeouts` | 3 | Section 3.1.2 and Algorithm 1 |
| `loss`, `loss_period` | 1% in 10 ms | Section 3.1.2 |
| `grace` | 1 ms | `RetransFlow`. The paper does not say how it tells loss from reordering |
| `decay` | 20% each 30 µs | `DreAlpha` and `DreTime`. The paper has the DRE of CONGA and does not give its constants |
| `gain` | 50% | `SmoothAlpha`. The paper does not say how samples of a path are averaged |
| `ack_pause` | 300 µs | `AckletTimeout`. The paper does not say how ACKs take their paths |

ACKs have priority over data (Section 4), so that an RTT has the queues of one direction only. With margay's transports, give data class 1 and leave ACKs in class 0.

margay's choices: a path without a sample is gray. A path that has failed stays so. After a pause the ACKs of a flow take another path than before, which the code of the authors does after 1 ms.
