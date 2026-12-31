# reverie-2024

Addanki, Bai, Schmid and Apostolaki, "Reverie: Low Pass Filter-Based Switch Buffer Sharing for Datacenters with RDMA and TCP Traffic", NSDI 2024, <https://www.usenix.org/conference/nsdi24/presentation/addanki-reverie>, and its ns-3 program, `examples/Reverie` in <https://github.com/inet-tub/ns3-datacenter/tree/4dd55d8>. Read on 2026-12-27: Sections 3 and 4 of the paper, `reverie-evaluation-sigcomm2023.cc`, `reverie-evaluation-workload-lakewood.sh`, `config-workload.txt` and `leaf-spine.txt` in that directory, and `switch-mmu.cc` in `src/point-to-point/model`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `SHAPE`, `LINK` | 16 leaves with 16 hosts each and 4 spines, 25 Gb/s and 2 µs a link | Section 4.1, and `leaf-spine.txt` |
| `BASE_RTT` | 17.28 µs | Section 4.1: that of the longest path |
| `QUEUES` | RDMA in class 3 and TCP in class 1, which take turns packet by packet, and class 0 before them | `BEgressQueue` in `broadcom-egress-queue.cc` |
| `QUEUES.marking` | from 100 kB, all from 400 kB, up to 20% | `KMIN_MAP`, `KMAX_MAP` and `PMAX_MAP` |
| `reverie.size` | 2.56 MB for each switch | `BUFFERSIZE` in the script: 5.12 kB for each port and Gb/s, at a leaf with 20 ports |
| `reverie.headroom` | 18,456 bytes for each lossless queue | `headroom` in the program: 2 packets, 3,860 bytes and 2 delays of the link |
| `reverie.lossless` | class 3, and class 2, which has no traffic | The program sets headroom aside for a second class as well, that of control packets, whose bytes it does not count |
| `reverie.alpha` | 1 | Section 4.1, and `alphas` |
| `gamma` and `congested` | 0.999 and 20,480 bytes | Section 4.1, and `congestionIndicator` in `switch-mmu.cc` |
| `is_unscheduled` and `reverie.unscheduled_alpha` | the first 100 packets of a TCP flow, and 1,024 | `RTTBytes` in the program, and `SetABMalphaHigh`. The paper does not mention it, and `reverie` leaves it out |
| `reverie.xon_offset` and `.xon` | 2,496 and 1,248 bytes | `xon_offset` and `xon` there |
| `sonic` | lossy queues share 80% of the pool | Section 4.1, and `egresslossyFrac` in the script |
| `ROCE`, `DCQCN` | those of `ns3-datacenter-4dd55d8`, without a window | `rdmaWindowCheck`, which is off |
| `TCP` | 1,000 bytes a segment, a first window of 55, SACK, and an RTO of 1 ms | `PACKET_PAYLOAD_SIZE`, `InitialCwnd` and `MinRto`. The 66 bytes of headers are those on the wire. ACKs are in class 0, as `AddSocketTags` in `tcp-socket-base.cc` has it for packets of up to 70 bytes |
