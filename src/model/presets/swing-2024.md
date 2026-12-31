# swing-2024

"Swing: Short-cutting Rings for Higher Bandwidth Allreduce" (De Sensi, Bonato, Saam and Hoefler, NSDI 2024), <https://www.usenix.org/conference/nsdi24/presentation/de-sensi>. Read on 2026-12-31 as <https://arxiv.org/abs/2401.09356>, and the code of the authors' simulator, <https://github.com/HLC-Lab/swing-allreduce-sim> at commit 98ad4eb.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `LINK` | 400 Gb/s, 100 ns | section 5 |
| `FABRIC`, `shape` | 64x64 | section 5.1. Others have 2 to 4 dimensions and 64 to 16,384 switches |
| `FABRIC`, `links_per_host` | one for each neighbor of its switch | section 5: a host sends as fast as all links from its switch together. In the simulator it has one link of 3.2 Tb/s |
| `FABRIC`, `latency` | 300 ns | section 5: 300 ns of processing per hop. `defaultParams2D.py` has 150 ns at the input and 150 ns at the output |
| `FABRIC`, `switch_queues` | without a limit | `defaultParams2D.py` has buffers of 64 MB for each port, which these algorithms do not fill |
| `PACKET` | 8,192 bytes | `defaultParams2D.py` |
| `FLIT` | 256 bytes | `defaultParams2D.py`. A switch passes a packet on once the first flit is there |
| `MULTIPATH` | round robin | section 6: a packet takes the less congested of its shortest paths. The simulator does so between the 2 ways around a ring that are as long, and round robin is margay's choice |
