# mixnet-2025

"MixNet: A Runtime Reconfigurable Optical-Electrical Fabric for Distributed Mixture-of-Experts Training", Liao et al., SIGCOMM 2025, <https://arxiv.org/abs/2501.03905>. Read on 2026-12-31. The testbed has a circuit switch by Polatis and NICs by Mellanox, ConnectX-6 at 100 Gb/s.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `RECONFIGURATION` | 41.44 ms | Appendix C, Figure 21: the mean for 1 new circuit, from the command on. 16 take 46.75 ms, and 99% take less than 70 ms |
| `LINK_UP` | 5.67 s | Appendix C, Figure 23: the mean time from the circuit until the NIC is active. 99% take less than 6.33 s |
| `SIMULATED_RECONFIGURATION` | 25 ms | Section 7.1 |

The authors leave the time of the NIC out of their results. They say that a maker of transceivers calls it an engineering problem and no limit of physics.
