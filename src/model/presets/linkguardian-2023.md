# linkguardian-2023

"Masking Corruption Packet Losses in Datacenter Networks with Link-local Retransmission" (Joshi, Song, Khooi, Budhdev, Mishra, Chan and Leong, SIGCOMM 2023), <https://doi.org/10.1145/3603269.3604853>. Read on 2026-12-30 in a [copy of the paper](https://www.comp.nus.edu.sg/~chanmc/papers-by-year/2023-link-guardian.pdf), through a tool that answers questions about the page, beside the [P4 code of the authors](https://github.com/NUS-SNL/linkguardian) at commit bd46f4b, directory `switch_impl`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `LINKGUARDIAN.copies` | 1 | section 4.1: 1 copy at loss rates of 10⁻⁵ and 10⁻⁴, 2 at 10⁻³. In general the fewest for which the loss rate to the power of copies + 1 is 10⁻⁸ or less, which gives 3 at 10⁻² |
| `LINKGUARDIAN.dummies` | 3 | `dummy_pkt_max_count` in `sender/devtest_cmds.py`. The paper has 1 in its text |
| `LINKGUARDIAN.header_size` | 3 bytes | `linkradar_data_h` and `linkradar_lack_h` in `common/linkradar_hdr.p4` |
| `LINKGUARDIAN.control_size` | 64 bytes | the least of Ethernet |
| `REORDERING_100G`, `REORDERING_25G`, `REORDERING_10G`, `timeout` | 7, 7.5 and 13.5 µs | `TIMEOUT_VAL_100NS` in `receiver/receiver.p4`, ackNoTimeout in the paper |
| their `pause_threshold` and `resume_threshold` | 500 and 460, 537 and 497, 662 and 622 cells of 80 bytes | `receiver/setup-ae.py` |
| `LOOPBACK` | 100 Gb/s, 1.11 µs | `receiver/setup-ae.py` for the speed. The time is ours: in the 10,000 delays of `data_analysis/retx_latency/test.pcap` a copy that is found a round later takes 1.23 µs more, and 0.12 µs of these are the packet itself |
| `DELAY` | 740 ns | ours: from a resume frame to the next packet the paper has up to 1.6 µs at 100 Gb/s, which is twice this and the packet |
