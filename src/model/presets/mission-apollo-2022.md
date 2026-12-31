# mission-apollo-2022

"Mission Apollo: Landing Optical Circuit Switching at Datacenter Scale", Urata et al., Google, 2022, <https://arxiv.org/abs/2208.10041>. Read on 2026-12-31. It describes Palomar, the optical circuit switch in Google's data centers, which has 136 ports, 8 of them spares.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `RECONFIGURATION` | 20 ms | Section 3: commercial circuit switches take 10 to 20 ms, limited by their software and by the time to set a mirror. This is the longer one |

For Palomar itself the paper only says that it takes milliseconds. It names the time until the receiver works again as another limit, without a number: see [mixnet-2025](mixnet-2025.md) and [opus-2026](opus-2026.md).
