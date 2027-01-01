# dcpim-2022

Cai et al., "dcPIM: Near-Optimal Proactive Datacenter Transport", SIGCOMM 2022, <https://doi.org/10.1145/3544216.3544235>, and its simulator, <https://github.com/Neetanol/dcPIM/tree/687c7d6>, which is made from YAPS. Read on 2026-12-27: Sections 3 and 4 of the paper, and `py/load_100Gbps/load.py`, `coresim/leafSpineTopology.cpp`, `ext/pimhost.cpp`, `ext/pimflow.cpp` and `run/params.cpp` in `simulator`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `SHAPE`, `SPEEDS` | 9 leaves, 4 spines, 16 hosts at a leaf, 100 and 400 Gb/s | Table 1 |
| `DELAY` | 650 ns per link: 200 ns of propagation and the 450 ns of a switch | Table 1, `propagation_delay` in `load.py` |
| `QUEUE_SIZE` | 500 kB per port, here for each class | Table 1, `queue_size` there |
| `mss`, `header_size` and `control_size` | 1,460, 40 and 40 bytes | `run/params.cpp` |
| `packet_time` | the time of 1,500 bytes at 100 Gb/s | `ext/pimhost.cpp` |
| `channels`, `rounds` | 4 and 4 | Section 4.1, `pim_k` and `pim_iter_limit` in `load.py` |
| `round_time` | 1.3 times the RTT of control packets, 5.216 µs | Section 4.1, `pim_beta` there |
| `short_flow_packets`, `token_window` | 49 packets, the BDP: an RTT of 5.8 µs at 100 Gb/s | Section 3.4, `token_window` there |
| `window_timeout` | the time of 53.9 packets, 1.1 BDPs | `token_window_timeout` there |
| `resend_timeout` | the time of 49 packets | `token_resend_timeout` there |
| `token_expiry` | half an RTT of control packets and the time of 4 packets | `send_token_pkt` in `ext/pimflow.cpp` |
| `cutoffs` | up to 7, 7², 7³, 7⁴ and 7⁵ packets | `packet_priority` in `run/params.cpp` |
