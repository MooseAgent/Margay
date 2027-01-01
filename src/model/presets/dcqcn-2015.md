# dcqcn-2015

Zhu, Eran, Firestone, Guo, Lipshteyn, Liron, Padhye, Raindel, Haj Yahia and Zhang, "Congestion Control for Large-Scale RDMA Deployments", SIGCOMM 2015, <https://doi.org/10.1145/2785956.2787484>. Read on 2026-12-26 in a [copy of the paper](https://courses.cs.duke.edu/fall19/compsci514/papers/dcqcn.pdf), through a tool that answers questions about the page.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `SPEED` | 40 Gb/s | Section 2.1, all links |
| `ROCE` | 1,024 bytes of payload and 62 of headers | margay's choice for an Ethernet MTU of 1,500 bytes: the largest MTU of RDMA that fits, and Ethernet, IPv4, UDP, BTH and ICRC. An ACK is four bytes longer. ACKs are in a class of their own |
| `DCQCN.gain` | 1/256 | Figure 14, g |
| `DCQCN.alpha_interval`, `cut` | 55 µs and 50 µs | Section 3.1: K, and N, the minimum time between two CNPs |
| `DCQCN.increase_timer`, `byte_counter` | 55 µs and 10 MB | Figure 14 |
| `DCQCN.fast_recovery_steps`, `additive_increase` | 5 and 40 Mb/s | Section 3.1 and Table 2 |
| `DCQCN.hyper_increase`, `min_rate` | 400 Mb/s and 10 Mb/s | margay's choice |
| `MARKING` | 5 kB, 200 kB and 1% | Figure 14 |
| `BUFFER` | 12 MB, 22.4 kB of headroom for each of 8 classes of 32 ports, β of 8 | Section 4. Its threshold for a pause is β / 8 of what is free |
| `BUFFER.pfc.xon_offset` | 3 kB below | margay's choice, two packets |
