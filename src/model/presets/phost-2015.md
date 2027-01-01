# phost-2015

Gao et al., "pHost: Distributed Near-Optimal Datacenter Transport Over Commodity Network Fabric", CoNEXT 2015, <https://doi.org/10.1145/2716281.2836086>, and its simulator, YAPS, <https://github.com/NetSys/simulator/tree/179b64e>. Read on 2026-12-27: Sections 3 and 4 of the paper, and `py/run_experiments.py`, `py/CDF_aditya.txt`, `run/params.cpp` and the files of pHost and Fastpass in `ext`. YAPS calls a token a capability.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `phost(..)`, `mss`, `header_size` and `control_size` | 1,460, 40 and 40 bytes | `run/params.cpp`, and Section 4.1 for control packets |
| `packet_time` | the time of 1,500 bytes on the link | `send_capability` in `ext/capabilityhost.cpp` |
| `token_expiry` | the time of 1.5 packets | Section 4.1 |
| `free_tokens` | 8 packets, the BDP | Section 4.1 |
| `token_window` | 8 packets | `capability_window` in `run_experiments.py`. Section 3.2 has the BDP |
| `window_timeout` | the time of 25 packets | `capability_window_timeout` there. Section 4.1 has 24 |
| `resend_timeout` | the time of 9 packets | `capability_resend_timeout` there |
| `short_flow_packets` | 8 packets | margay's choice, the flows that need no token. Section 3.3 has 2 classes of flows and does not say what divides them, and `run_experiments.py` leaves the threshold at 0 |
| `fastpass(..)`, `batch` | 8 packets | Section 4.1, `FASTPASS_EPOCH_PKTS` in `run/params.h` |
| `timeslot` | 17/16 of the time of 1,500 bytes | `run/params.cpp`: an epoch is as long as 8.5 packets |
| `PFABRIC` | that of `pfabric-2013` with a window of 15 packets at most and no probe mode | `max_cwnd` in `run_experiments.py`, and `ext/pfabricflow.cpp` |
| `IMC10` | flows of 1 to 2,107 packets, half of them of 1 | `CDF_aditya.txt` |
