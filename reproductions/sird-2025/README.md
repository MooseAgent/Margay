# SIRD

In [SIRD](https://www.usenix.org/conference/nsdi25/presentation/prasopoulos) (Prasopoulos et al., NSDI 2025) a receiver gives credit for its own link. All its senders together never hold more than 1.5 BDP of it, which bounds the queue in front of the receiver. For links that it does not own it relies on signals: a sender sets a bit while it holds more credit than it can use, and switches in the core mark packets. The receiver then gives that sender less, by the rule of DCTCP. We run SIRD in margay and in the authors' simulator on the same messages, and then the paper's 9 scenarios with SIRD, Homa, dcPIM and ExpressPass.

## Setup

The network is the paper's: 144 hosts at 100 Gb/s in 9 racks, 4 spine switches with 400 Gb/s links, an RTT of 5 µs in a rack and 7 µs between racks plus serialization, and unlimited queues. Every host sends messages to random hosts as a Poisson process. Their sizes are those of all RPCs of a Google datacenter (a), of Hadoop at Facebook (b) and of web search (c), with means of 3 kB, 125 kB and 2.5 MB. A receiver answers each message with 20 bytes. The paper has 3 configurations:

- balanced, as above
- core, with 200 Gb/s links to the spines, so the core is oversubscribed 2:1
- incast, where 7% of the load are messages of 500 kB that 30 random hosts send to another one at the same time

margay is `examples/sird_2025.rs` with the preset [`sird-2025`](../../src/model/presets/sird-2025.md). The reference is the authors' [simulator](https://github.com/epfl-dcsl/SIRD-Simulator) at commit `c5f80e5`, which is made from ns-2.34. [ns-2.sh](ns-2.sh) builds it and runs it with the parameters of their scripts on a list of messages that margay writes.
