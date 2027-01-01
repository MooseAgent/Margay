# negotiator-2024

"NegotiaToR: Towards A Simple Yet Effective On-demand Reconfigurable Datacenter Network" (Liang, Song, Cheng, Wang, Liu, Liu, Zhao and Cui, SIGCOMM 2024), <https://doi.org/10.1145/3651890.3672222>. Read on 2026-12-30 [on arXiv](https://arxiv.org/html/2407.20045v1), through a tool that answers questions about the page. The authors' simulator is not public.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `PARALLEL`, `THIN_CLOS` | 128 ToRs with 8 uplinks. 8 AWGRs of 128 ports, or 64 of 16 | section 4.1 |
| `predefined` | 16 slots of 60 ns. 10 ns are for the lasers, and 50 ns for 30 bytes of messages and 595 bytes of data | section 4.1 |
| `scheduled` | 30 slots of 90 ns, for 10 bytes of header and 1,115 bytes of data | section 4.1 |
| `demotion_thresholds` | 1 kB and 10 kB | section 4.1: 3 queues, for the first 1 kB of a flow, the next 9 kB and the rest |
| `request_threshold` | 3 packets of 595 bytes, and 2 with `THIN_CLOS` | section 3.4.1 has 3: a ToR requests while more data waits. That this counts after the slot's own data has gone is our reading, and so are the 2. The [reproduction](../../../reproductions/negotiator-2024/README.md#the-request-threshold) says why |
| `without_piggybacking` | slots of 15 ns, 38 slots of data, a threshold of 0 | section 4.2: slots for the lasers and messages alone, and an epoch that is as long as before. 10 ns and 30 bytes are 12.4 ns, and 15 ns fill the epoch |
| `LINK` | 100 Gb/s, 1 µs | section 4.1: 2 µs from ToR to ToR |
| `HOST_RATE` | 400 Gb/s | section 4.1 |
| `FLOW_SIZES` | `hpcc_2019::HADOOP` | section 4.1 names a trace of a Hadoop cluster at Meta, with 60% of flows below 1 kB and over 80% of bytes in flows above 100 kB. These points have 60% and 92% |
