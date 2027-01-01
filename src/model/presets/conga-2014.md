# conga-2014

"CONGA: Distributed Congestion-Aware Load Balancing for Datacenters" (Alizadeh et al., SIGCOMM 2014), <https://people.csail.mit.edu/alizadeh/papers/conga-sigcomm14.pdf>. Read on 2026-12-26: Section 3.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `CONGA.bits` | 3 | Section 3.6, Q |
| `CONGA.period`, `share` | 32 µs and 0.2 | Section 3.6 gives τ = Tdre / α = 160 µs. How it divides is margay's choice, with the α of `ns3-load-balance-41a1350` |
| `CONGA.aging_time` | 10 ms | Section 3.3: a metric that is not updated for a long time, "e.g., 10ms", decays to zero. In margay it counts as zero from then on |
| `FLOWLET_GAP` | 500 µs | Section 3.6, Tfl. The paper finds a pause with one bit, so between one and two of these |
| `FLOWLETS` | 65,536 | Section 3.4 |

A packet does not carry the load of the first leaf's own uplink, which that leaf knows better itself.
