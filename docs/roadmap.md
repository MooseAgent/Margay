# Roadmap

Items are in order of work, without dates.

## Versions

0.1.0 is the version whose interfaces are meant to last: a study written against it builds against every 0.1, and means the same there.

1.0 is the version to rely on. The bar is 30 to 50 reproduced papers and standards. [52 are done](../reproductions/README.md).

## Before 0.1.0

Much can change after 0.1.0 without breaking a study: a rule can be relaxed, an error can take the place of a panic, and a field, a method with a default or a faster executor can be added. What cannot change is what margay accepts and [what that means](design.md#what-a-run-means). So only that has to be right before, and the rest can wait.

1. Every input that has no meaning is refused. Flows, queues, routes, the commands of circuit switches and the files that margay reads are done, and in configurations the sizes, rates and fractions. Still to go through, field by field: times and counts in the configurations, and all of those of switch programs. A size that is said twice, such as the MSS of a transport and of its congestion control, is taken even if the 2 differ.
2. Someone who has not worked on margay reads every public name, and writes a small study of their own against the interfaces. What they stumble over is changed.

These can come after it, and are left out on purpose: a pacing rate from the congestion control of Ultra Ethernet, flows that an application cancels, news of a flow that has arrived in part, and errors before the run where a transport now panics in it.

## Reproductions

1. Collectives on the tori of TPU v4, whose circuit switches also twist a torus and go around a failure. Google has published what it measured.
2. Short and bulk flows at the same time on Opera.

## Models

1. Flows that an application cancels, and clocks that hosts and switches synchronize during the run.
2. Demand-aware circuits over several circuit switches, and paths over more than one circuit. Then results for reconfiguration delays from nanoseconds to seconds.
3. CSIG's delay signal, and a sender that reacts to CSIG.
4. One file that describes a whole run: topology, transports, workload and failures. A format for the trace.

## Performance

1. Measurements that others can rely on. Those beside other simulators are from several kinds of CPU. The others in [performance.md](performance.md#method) come from a shared VM with 2 cores and will be repeated in the same way, with several layouts of the code in memory, and then on dedicated cores of a cluster.
2. Plain forwarding on 1 thread takes 1% to 4% more time than in 0.0.18, with 1.2% to 1.5% more instructions, on 4 machines with 3 kinds of CPU. Each version was compared with the one before, and the steps were too small to see: 1% came with 0.0.21, and 1.5% with the credits of 0.0.23. Ultra Ethernet takes as long as then, and 4 threads are 1% to 4% faster.
3. Credit-based flow control takes 3.6x the instructions of plain forwarding, and 5x the time with 256 hosts. Each packet brings a credit update back, and with short cables a pass is so short that plain forwarding takes 1.6x as well. With 2,048 hosts a packet-hop misses the L2 cache 9 times, and 1.6 times without credits: the state of a port with credits is in too many places.
4. The target for plain forwarding is 1.5x the time of the [floor](performance.md#the-floor), a program written by hand for one fabric, at every size. Today it is 1.5x to 1.9x.
5. Hosts that touch less memory. With Ultra Ethernet a packet takes about 1.7x as long with 101,306 hosts as with 1,024, because the state of so many hosts does not fit the cache.
6. Runs on more than 4 cores, which we have not measured.

## Executors

An executor can be replaced without a change to any study, so this has no place before 0.1.0.

1. Fewer meetings of threads. In a leaf-spine network they meet twice in a pass. If a leaf is visited in 2 parts, first the ports to its hosts and after the hosts those to the spines, they need to meet only once, and a pass is as long as before. Today a switch is divided only where that makes the pass longer.
2. Threads that hand over messages only to those that they have some for. Now each looks at the lists of all others, which takes P<sup>2</sup> steps with P threads.
3. Work that is not done per packet. The packets of a first-in first-out queue leave at times that follow from their arrivals by a formula, and whether any of them is marked or dropped can be found out for a whole batch. So a batch could cross a port as one. That pays only if the check costs less than what it saves, which has to be measured for short batches too.
4. Many runs of one network that share its topology, routes and plan.
5. The candidates in [acceleration.md](acceleration.md#open-questions).

## Proofs

1. Every event is delivered once, in the order of `Sequential`.
2. Every packet that a port accepts is transmitted, dropped with a record, or still queued.

## Differences not traced

- Ultra Ethernet: 4% more retransmissions than uet-htsim in the 15:1 incast.
- NDP: 1% to 2% fewer retransmissions than htsim in a permutation at 10 Gb/s.
- EQDS: 21% fewer retransmissions than htsim in a permutation whose first window is shorter than a BDP.
- ABM: at 80% load the median FCT of flows from 1 MB is 5% to 11% shorter than in ns-3, on the same paths too.
- CONGA: at 70% load flows up to 100 kB take 3% to 7% longer than in ns-3, with the same rules for load.
- Hermes: with web search at 70% and 90% load it is 27% and 33% behind CONGA, and at most 17% in the paper.
- Opera: at 10% load flows above 100 kB take 3% less on average than in opera-sim.
- MRC collectives: at 1% loss the all-to-all is up to 4.6x faster than on the testbed over RoCEv2, and up to 1.7x over MRC.
- reTCP: without resizing it gains 27 points at 16 packets, where the testbed gains few. With resizing CUBIC utilizes the circuit up to 18 points more than on the testbed, and Vegas and DCTCP 11 points less.
- LinkGuardian: its buffers hold up to 42% less than on the testbed.
- Reverie: under SONiC 18 of 4,128 answers over TCP take more than 2 ms, and 89 in ns-3.
- pFabric's probe mode: 50 flows of 20 MB to one host lose 2.5% of all bytes, and 6.3% in ns-2.
- Sizing router buffers: 3% fewer drops than in ns-2 with 100 flows and 64 packets, under the same rules for the window.
