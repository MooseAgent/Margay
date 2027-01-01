# rotornet-2017

"RotorNet: A Scalable, Low-Complexity, Optical Datacenter Network", Mellette et al., SIGCOMM 2017, <https://leed.sysnet.ucsd.edu/papers/RotorNet.pdf>. Read on 2026-12-27.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `LINK.speed` | 100 Gb/s | Section 7.3, and the caption of Figure 11 |
| `SLOT` | 200 µs | Section 7.3 |
| `RECONFIGURATION` | 20 µs | the caption of Figure 11, with a duty cycle of 90% |
| `ROTOR_LB.indirect` | on | Section 5.2, Algorithm 1: a rack sends what it has stored, then its own traffic for the rack at the other end, then what that rack accepts for others |

margay's own choices: `LINK.delay`, packets of 1,500 bytes with a header of 64 as in [opera-sim-c098613](opera-sim-c098613.md), a `guard` of 3 µs in which the last packets of a slot cross the queues and fibers, and an `answer_delay` of 2 µs, in which the offers of all hosts of a rack arrive.
