# Ultra Ethernet

[Ultra Ethernet](https://ultraethernet.org/) 1.1 sprays the packets of a connection over many paths and controls congestion for all of them together: with a window at the sender that reacts to ECN marks and delay (NSCC), with credit from the receiver (RCCC), or with both. We compare margay with [uet-htsim](https://github.com/ultraethernet/uet-htsim), the simulator of the Ultra Ethernet Consortium, on the same flows.

With NSCC, the median and the maximum flow completion time (FCT) have overlapping ranges over 4 seeds in all 12 scenarios below. So do the durations of 8 all-to-alls, and 4 packet spraying schemes around slow links, [REPS](https://doi.org/10.1145/3767295.3769320) (Bonato et al., EuroSys 2026) among them. With RCCC, alone or with NSCC, the ranges overlap or are less than 1% apart.

## Setup

Both simulate a fat tree with 100 Gb/s links, 1 µs per link and packets of 4,150 bytes. A flow has 64 entropy values (EVs). Switches mark between 0.2 and 0.8 BDP and trim at 1 BDP. Without trimming a queue holds 5 BDP. With RCCC the port that faces a host does not mark.

uet-htsim is commit `65ea315`, run as `htsim_uec` with `-sender_cc_only`, `-receiver_cc_only` or `-sender_cc -receiver_cc`. margay is `examples/ue_1_1.rs`. Its transport is written from the text of the standard and runs with uet-htsim's parameters, the preset [`uet-htsim-65ea315`](../../src/model/presets/uet-htsim-65ea315.md). Both read the connection matrices that come with uet-htsim.

## NSCC

Every flow is 2 MB. FCT is in µs, and each entry is the range over 4 seeds. EVs are picked by uet-htsim's default scheme, which reuses the EVs of unmarked ACKs, unless the row says otherwise.

| Scenario | Median FCT, uet-htsim | margay | Max FCT, uet-htsim | margay | Retransmissions, uet-htsim | margay |
| --- | --- | --- | --- | --- | --- | --- |
| 1 flow | 176.2 | 176.2 | 176.2 | 176.2 | 0 | 0 |
| 2:1 incast | 328.9 to 338.5 | 330.6 to 336.9 | 338.9 to 341.7 | 338.9 to 341.7 | 43 to 44 | 43 to 44 |
| 15:1 | 2,159 to 2,324 | 2,169 to 2,339 | 2,461 to 2,503 | 2,457 to 2,480 | 780 to 806 | 815 to 842 |
| 127:1 | 20,703 to 20,811 | 20,731 to 20,793 | 21,031 to 21,048 | 21,032 to 21,050 | 72,383 to 72,970 | 72,799 to 72,919 |
| Permutation, 16 hosts | 191.0 to 192.4 | 189.7 to 192.6 | 194.4 to 199.2 | 193.4 to 201.1 | 0 | 0 |
| 128 hosts | 193.7 to 194.3 | 193.2 to 194.4 | 201.7 to 205.6 | 202.6 to 209.0 | 0 to 5 | 0 to 7 |
| 1,024 hosts | 195.8 to 196.1 | 195.8 to 196.3 | 204.0 to 208.2 | 206.4 to 211.3 | 3 to 13 | 5 to 14 |
| 128 hosts, oblivious | 201.5 to 204.4 | 202.0 to 204.6 | 239.4 to 250.9 | 238.6 to 271.5 | 120 to 342 | 196 to 287 |
| 128 hosts, bitmap | 193.8 to 195.0 | 193.7 to 195.1 | 203.9 to 207.1 | 201.5 to 208.5 | 0 to 12 | 0 to 12 |
| 128 hosts, no trimming | 193.7 to 194.3 | 193.2 to 194.9 | 203.2 to 206.4 | 202.9 to 209.0 | 0 | 0 |
| 15:1, no trimming | 2,297 to 2,374 | 2,306 to 2,517 | 2,704 to 2,746 | 2,739 to 2,763 | 417 to 435 | 419 to 437 |
| 15:1, no trimming, early loss detection | 2,049 to 2,149 | 2,067 to 2,194 | 2,448 to 2,469 | 2,466 to 2,480 | 431 to 450 | 420 to 436 |

In the last row uet-htsim runs with `-sleek`, which counts packets that arrived out of order, and margay with a reordering window of 18 µs, 1.5 base RTTs.

## DCTCP in place of NSCC

uet-htsim has a second congestion control for the sender, which it calls DCTCP. The window grows by 1 packet per RTT, and an ACK with an ECN mark takes a third of its bytes off. `examples/ue_1_1.rs` has the same rules in 30 lines, outside of margay, as a study would add its own. All ranges over 4 seeds overlap, in FCT and in retransmissions:

| Scenario | Median FCT, uet-htsim | margay | Max FCT, uet-htsim | margay | Retransmissions, uet-htsim | margay |
| --- | --- | --- | --- | --- | --- | --- |
| 1 flow | 176.2 | 176.2 | 176.2 | 176.2 | 0 | 0 |
| 2:1 incast | 334.6 to 337.5 | 333.2 to 338.8 | 338.9 to 352.7 | 338.9 to 344.9 | 28 to 35 | 30 to 37 |
| 15:1 | 2,298 to 2,360 | 2,327 to 2,379 | 2,471 to 2,502 | 2,468 to 2,491 | 819 to 826 | 821 to 825 |
| 127:1 | 20,780 to 20,825 | 20,748 to 20,826 | 21,042 to 21,052 | 21,042 to 21,059 | 72,728 to 72,940 | 72,643 to 73,130 |
| Permutation, 16 hosts | 191.6 to 196.7 | 191.5 to 198.0 | 203.6 to 216.6 | 194.9 to 225.2 | 0 | 0 |
| 128 hosts | 196.4 to 199.4 | 196.8 to 198.8 | 219.4 to 222.2 | 217.3 to 224.6 | 0 to 5 | 0 to 7 |
| 1,024 hosts | 199.9 to 200.9 | 199.1 to 200.3 | 227.4 to 230.9 | 222.1 to 232.7 | 0 to 2 | 0 to 10 |

In the permutations the last flow takes 6% to 11% longer than with NSCC, in both simulators.

## All-to-all

Every host sends 1 MB to each other host, the host after it first, and a fixed number of transfers at a time. When one ends the next begins. The table shows when the last transfer ended in ms, as the range over 4 seeds.

| Hosts | Transfers at a time | Duration, uet-htsim | margay | Retransmissions, uet-htsim | margay |
| --- | --- | --- | --- | --- | --- |
| 16 | 1 | 1.53 to 1.56 | 1.53 to 1.55 | 0 | 0 |
| 16 | 2 | 1.37 to 1.40 | 1.36 to 1.41 | 333 to 499 | 442 to 551 |
| 16 | 4 | 1.32 to 1.37 | 1.32 to 1.33 | 411 to 649 | 307 to 552 |
| 16 | 15 | 1.24 to 1.32 | 1.24 to 1.25 | 0 to 141 | 0 |
| 128 | 1 | 32.8 to 34.8 | 32.7 to 43.5 | 133,194 to 166,006 | 122,860 to 190,107 |
| 128 | 2 | 19.2 to 21.4 | 20.3 to 22.5 | 258,957 to 265,586 | 246,487 to 262,457 |
| 128 | 4 | 17.2 to 18.6 | 17.2 to 18.2 | 254,840 to 282,223 | 266,746 to 291,047 |
| 128 | 16 | 11.6 to 11.8 | 11.5 to 11.7 | 97,223 to 99,934 | 92,888 to 102,390 |

With 1 transfer at a time the 128 hosts need 3x as long as with 16. They start in step, drift apart, and then several of them send to one receiver while others have none.

## Packet spraying around slow links

The standard leaves it to the sender how to pick an EV for each packet. We compare 4 schemes in a permutation of 1,024 hosts in which 8 core switches send to the first pod at 25% of the link speed (`-failed 8`). A flow has 128 EVs, and every packet is acknowledged.

| Scheme | Simulator | Median FCT, µs | 99th percentile | Max | Retransmissions |
| --- | --- | --- | --- | --- | --- |
| Oblivious | uet-htsim | 200.8 to 201.5 | 253.0 to 259.8 | 265.6 to 298.3 | 3,434 to 3,826 |
| | margay | 200.4 to 202.0 | 244.7 to 261.2 | 265.3 to 290.8 | 3,155 to 3,671 |
| Bitmap | uet-htsim | 194.5 to 194.7 | 212.0 to 215.9 | 220.0 to 223.5 | 640 to 724 |
| | margay | 194.6 to 194.8 | 210.6 to 213.9 | 217.7 to 224.3 | 642 to 716 |
| Recycle | uet-htsim | 188.6 to 188.9 | 202.4 to 203.8 | 203.6 to 207.8 | 212 to 257 |
| | margay | 188.7 to 188.9 | 202.3 to 203.6 | 205.7 to 207.7 | 226 to 290 |
| REPS | uet-htsim | 190.2 to 190.7 | 203.8 to 204.8 | 207.0 to 211.4 | 225 to 281 |
| | margay | 190.3 to 190.6 | 203.8 to 204.8 | 207.1 to 213.9 | 258 to 321 |

Oblivious cycles through all EVs. Bitmap skips EVs that came back with an ECN mark or a loss. Recycle, which uet-htsim calls `mixed`, first reuses the EVs of unmarked ACKs. REPS caches the last 8 of those and freezes the cache after a timeout.

The medians agree within 0.3%, and both simulators rank the schemes the same way. Feedback lowers the 99th percentile by 16% to 21% compared with oblivious spraying.

## RCCC

The table shows RCCC alone. In the last scenario 2 flows of 250 kB join a 2 MB flow to the same host after 40 µs.

| Scenario | Median FCT, uet-htsim | margay | Max FCT, uet-htsim | margay | Retransmissions, uet-htsim | margay |
| --- | --- | --- | --- | --- | --- | --- |
| 1 flow | 177.4 | 177.4 | 177.4 | 177.4 | 0 | 0 |
| 2:1 incast | 337.7 to 338.7 | 338.0 to 338.3 | 338.7 | 338.7 | 5 | 3 to 4 |
| 15:1 | 2,454 to 2,459 | 2,454 to 2,460 | 2,464 to 2,465 | 2,464 to 2,466 | 761 to 765 | 762 to 764 |
| 127:1 | 20,811 to 20,819 | 20,814 to 20,819 | 20,887 to 20,892 | 20,904 to 20,923 | 6,187 to 6,258 | 6,132 to 6,181 |
| Permutation, 16 hosts | 190.7 to 192.6 | 190.0 to 193.1 | 194.4 to 203.1 | 193.0 to 199.9 | 0 to 2 | 0 to 5 |
| 128 hosts | 194.6 to 195.9 | 193.1 to 194.4 | 203.2 to 207.1 | 201.7 to 206.0 | 108 to 167 | 98 to 240 |
| 1,024 hosts | 195.8 to 196.2 | 195.2 to 195.4 | 203.8 to 207.3 | 204.9 to 208.2 | 1,386 to 1,671 | 1,172 to 1,746 |
| 3:1, 2 of the senders with 9 other receivers each | 1,633 | 1,633 | 1,638 | 1,637 to 1,638 | 0 | 0 |
| 2 flows join another | 142.9 to 149.5 | 129.4 to 145.4 | 217.1 | 217.2 to 217.3 | 48 to 49 | 47 to 48 |

In the 127:1 incast RCCC has 11x to 12x fewer retransmissions than NSCC, because after the first window a sender only sends what the receiver has granted. In the core it is the other way around. In the permutation of 1,024 every receiver grants 99% of its link and nothing slows a sender down when a queue builds up on the way, so RCCC retransmits more than 1,000 packets where NSCC retransmits 3 to 14. With both, which the standard recommends, the permutation has 0 to 11 retransmissions in uet-htsim and 0 to 6 in margay, and the max FCT of the incast is 20,889 to 20,893 µs and 20,989 to 20,999 µs.

## CBFC and PFC on long cables

Section 5.2.2 of the standard says what happens on a cable longer than expected: PFC overflows the buffer, and credit-based flow control (CBFC) underutilizes the link. `examples/ue_1_1_cbfc.rs` shows both on a switch with 8 hosts at 800 Gb/s and 256 kB of buffer per port. With PFC, 144 kB of that is headroom, enough for 100 m. With CBFC all of it is credits.

| Cable | Throughput of 1 sender, PFC | CBFC | Drops in 5 ms of a 7:1 incast, PFC | CBFC |
| --- | --- | --- | --- | --- |
| 2 to 150 m | 100% | 100% | 0 | 0 |
| 200 m | 100% | 100% | 35 | 0 |
| 300 m | 100% | 71.5% | 31,508 | 0 |
| 500 m | 100% | 45.0% | 81,869 | 0 |

The throughput under CBFC is what the credits last for. At 500 m the credits of a packet return after 5,392 ns, 100 of them because each end takes 50 ns to count credits, and 256 kB of credits are 58 packets, or 2,424 ns on the wire: 45.0%. `tests/cbfc.rs` checks margay against this arithmetic to the picosecond.

## Differences

- The standard does not say when an RCCC sender requests an ACK. In the 127:1 incast a sender gets credit every 168 µs, longer than the RTO of 101 µs. By the text alone, margay had 30,921 timeouts for packets that had arrived and a max FCT of 31.3 ms. uet-htsim requests an ACK with the packet that uses up the credit, and margay does the same.
- A sender without credit asks for it again after an RTO (Section 3.6.14.3), and the standard does not say when it asks after that. margay doubles the wait each time. With a request every RTO, 0.5% of the receiver's link went to requests in the 127:1 incast, and the max FCT was 0.5% above that of uet-htsim.
- The max FCT of that incast is 0.1% higher in margay, where 22 to 30 packets time out although they arrived, just before others were trimmed. uet-htsim first asks whether such a packet has arrived, and margay retransmits it.
- An ACK for a packet that was sent more than twice has no valid RTT. The standard then leaves the window as it is (Section 3.6.13.5), and uet-htsim uses the average delay. The tables have uet-htsim's rule on both sides. With the standard's rule margay retransmits 4% more in the 127:1 incast.
- Not traced: under NSCC margay retransmits 4% more in the 15:1 incast on average.
- [The notes of the preset](../../src/model/presets/uet-htsim-65ea315.md) list 5 rules in which margay differs on purpose.
- Not compared: several planes, which this commit of uet-htsim rejects, and RCCC with a credit rate that changes, which margay does not have.

## How to run

```console
$ htsim_uec -tm connection_matrices/incast.cm -sender_cc_only -end 30000 -seed 1
$ cargo run --release --features mimalloc --example ue_1_1 -- 4 incast.cm seed=1
$ cargo run --release --features mimalloc --example ue_1_1 -- 4 incast.cm seed=1 cc=rccc
$ cargo run --release --features mimalloc --example ue_1_1 -- 4 incast.cm seed=1 cc=dctcp
$ cargo run --release --features mimalloc --example ue_1_1 -- 8 perm_128n_128c_2MB.cm seed=1 spraying=oblivious
$ cargo run --release --features mimalloc --example ue_1_1 -- 8 all-to-all peers=2 seed=1 write=all-to-all.cm
$ cargo run --release --features mimalloc --example ue_1_1 -- 4 incast.cm seed=1 trim=0 reordering=18
$ cargo run --release --features mimalloc --example ue_1_1 -- 16 perm_1024n_1024c_0u_2000000b.cm seed=1 spraying=reps evs=128 ack=4000 slow=8
$ cargo run --release --features mimalloc --example ue_1_1_cbfc
```

The first argument of `ue_1_1` is the number of ports per switch: 4, 8 and 16 give 16, 128 and 1,024 hosts.
