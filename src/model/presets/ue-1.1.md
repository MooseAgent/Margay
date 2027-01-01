# ue-1.1

Ultra Ethernet Specification v1.1, Ultra Ethernet Consortium, October 12, 2026, from <https://ultraethernet.org/>. Read on 2026-12-25 and 26: Sections 3.5.5, 3.5.12, 3.5.15, 3.5.16.6, 3.6.4, 3.6.8, 3.6.9.1, 3.6.10 to 3.6.14, 3.6.16, 3.6.17, 4.2 and 5.2.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `CSIG_INTERVAL` | 102.4 µs | Section 4.2.8, the interval a switch should support and start with |
| `cbfc(..).cf_min_timer` | 1,600 bytes | Section 5.2.11.2: about that much between two control ordered sets. Table 5-27 has 800 as the minimum |
| `cbfc(..).cc_msg_timer` | 10 µs | Table 5-27 allows 1 µs to 250 ms. margay's choice |
| `cbfc(..).overhead` | 0 | `PktOvhd`, which the buffer decides: -16 to 12 bytes in Table 5-27 |
| `cbfc(..).latency` | 50 ns | margay's choice, as the standard has no number. A control ordered set takes 88 ns at least through the PHYs of a link with 200 Gb/s per lane ([Ran, 2025](https://ethernetalliance.org/wp-content/uploads/2025/12/Ran_TEF_2512.pdf), slide 13), and each end counts credits besides |
| `ACK_GEN_TRIGGER` | 16 KB | Section 3.5.12.4.1, informative text: `ACK_Gen_Trigger` defaults to 16 KB |
| `ACK_GEN_MIN_PKT_ADD` | 1 KB | The same text: `ACK_Gen_Min_Pkt_Add` defaults to 1 KB |
| `MAX_RTO_RETX_CNT` | 5 | Section 3.5.5, `Max_RTO_Retx_Cnt`. Section 3.5.12.7 doubles the RTO with each retry |
| `BASE_BDP` | 150,000 bytes | Table 3-97, `base_BDP` |
| `GAMMA` | 0.8 | Table 3-97 |
| `MAX_MD_JUMP` | 0.5 | Table 3-97 |
| `QA_GATE` | 3 | Table 3-97 |
| `bdp(..)` | the slower link speed times `config_base_rtt` | Section 3.6.13.3, and Plane_BDP in 3.6.17 |
| `nscc(..).max_wnd` | 1.5 BDP | Table 3-97, `MaxWnd` |
| `nscc(..).target_qdelay` | 0.75 of the base RTT with trimming, else the base RTT | Section 3.6.13.3 |
| `nscc(..).qa_threshold` | 4 times the target without trimming, never with | Section 3.6.13.3: with trimming it is set high, to disable it |
| `nscc(..).fi` | 5 MTU `scaling_a` | Table 3-97. `scaling_a` is BDP over `base_BDP` |
| `nscc(..).fi_scale` | 0.25 `scaling_a` | Table 3-97 |
| `nscc(..).eta` | 0.15 MTU `scaling_a` | Table 3-97 |
| `nscc(..).alpha` | 4 `scaling_a` `scaling_b` MTU over the target | Section 3.6.13.3. `scaling_b` is the target over 12 µs |
| `nscc(..).adjust_bytes` | 8 MTU | Table 3-97, `adjust_bytes_threshold` |
| `nscc(..).adjust_period` | the base RTT | Table 3-97, `adjust_period_threshold` |
| `nscc(..).average_for_invalid` | false | Section 3.6.13.5: `OnACK` returns if the RTT is not valid |
| `nscc(..).fast_increase_below`, `delay_gain`, `drained_delay` | uet-htsim's | The pseudocode has "delay ~= 0" and leaves the average delay to the implementation (Section 3.6.13.6) |
| `CREDIT_MTUS` | 4 | Section 3.6.14.6: `k` is typically a small constant such as four |
| `CREDIT_RATE` | 99% | Section 3.6.14.7: marginally smaller than `linkspeed`, for example 99% |
| `rccc(..).max_wnd` | 1.5 BDP | Section 3.6.14.2, `MaxWnd` |
| `rccc(..).grant_size`, `grant_interval` | 4 MTU rounded down to 256 bytes, and their time at 99% of the links | Section 3.6.14.6, `OnCreditTimer` |
| `rccc(..).share` | false | Section 3.6.9.1 lets a sender ask for less than it could use, and gives no rule |
| `marking(..)` | 0.2 to 0.8 of Plane_BDP, at dequeue | Section 3.6.17 for the thresholds. Section 3.6.13 says switches mark at dequeue |

Section 3.6.17 also recommends a trim threshold of one Plane_BDP for the class of data, and without trimming a drop threshold of 2 to 5 Plane_BDP. A queue's size takes these.

The standard gives no RTO, since it depends on the network, and leaves open how packets are sprayed, how a loss is found before its RTO, and how many entropy values there are, of which it calls 256 typical (Section 3.6.16.3). It has no rule for a PDC that was idle. margay starts the interval of quick adapt again when such a PDC has something to send.

The specification's parameters are floating point of no set precision. margay keeps them in whole numbers: bytes, picoseconds, and parts per million.
