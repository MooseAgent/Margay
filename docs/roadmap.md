# Roadmap

Items are in order of work, without dates.

## Versions

0.1.0 is the version whose interfaces are meant to last: a study written against it builds against every 0.1. Before it every public trait, type and name is reviewed.

1.0 is the version to rely on. The bar is 30 to 50 reproduced papers and standards. [47 are done](../reproductions/README.md).

## Reproductions

1. Short and bulk flows at the same time on Opera.
2. Collectives on fabrics of packet and circuit switches: MixNet, SIGCOMM 2025, and Opus, SIGCOMM 2026.

## Models

1. How a host chooses paths as a part that a study can replace, for TCP and Ultra Ethernet alike, with probes and with messages between the hosts of a rack. Hermes, SIGCOMM 2017, is the first to use it.
2. Flows that an application cancels, and clocks that hosts and switches synchronize during the run.
3. Demand-aware circuits over several circuit switches, and paths over more than one circuit. Then results for reconfiguration delays from nanoseconds to seconds.
4. CSIG's delay signal, and a sender that reacts to CSIG.
5. One file that describes a whole run: topology, transports, workload and failures. A format for the trace.

## Performance

1. Measurements that others can rely on. The numbers in [performance.md](performance.md#method) come from a shared VM with 2 cores. They will be repeated on GitHub's runners, on several kinds of CPU and with several layouts of the code in memory, for margay and for the other simulators. After that on dedicated cores of a cluster.
2. Credit-based flow control takes 3.6x the instructions of plain forwarding, and 5x the time with 256 hosts. Each packet brings a credit update back, and with short cables a pass is so short that plain forwarding takes 1.6x as well. With 2,048 hosts a packet-hop misses the L2 cache 9 times, and 1.6 times without credits: the state of a port with credits is in too many places.
3. The target for plain forwarding is 1.5x the time of the [floor](performance.md#the-floor), a program written by hand for one fabric, at every size. Today it is 1.5x to 1.9x.
4. Hosts that touch less memory. With Ultra Ethernet a packet takes about 1.7x as long with 101,306 hosts as with 1,024, because the state of so many hosts does not fit the cache.
5. Runs on more than 4 cores, which we have not measured.
6. The candidates in [acceleration.md](acceleration.md#open-questions).

## Proofs

1. Every event is delivered once, in the order of `Sequential`.
2. Every packet that a port accepts is transmitted, dropped with a record, or still queued.

## Differences not traced

- Ultra Ethernet: 4% more retransmissions than uet-htsim in the 15:1 incast.
- NDP: 1% to 2% fewer retransmissions than htsim in a permutation at 10 Gb/s.
- EQDS: 21% fewer retransmissions than htsim in a permutation whose first window is shorter than a BDP.
- ABM: at 80% load the median FCT of flows from 1 MB is 5% to 11% shorter than in ns-3, on the same paths too.
- CONGA: at 70% load flows up to 100 kB take 3% to 7% longer than in ns-3, with the same rules for load.
- Opera: at 10% load flows above 100 kB take 3% less on average than in opera-sim.
- MRC collectives: at 1% loss the all-to-all is up to 4.6x faster than on the testbed over RoCEv2, and up to 1.7x over MRC.
- reTCP: without resizing it gains 27 points at 16 packets, where the testbed gains few. With resizing CUBIC utilizes the circuit up to 18 points more than on the testbed, and Vegas and DCTCP 11 points less.
- LinkGuardian: its buffers hold up to 42% less than on the testbed.
- Reverie: under SONiC 18 of 4,128 answers over TCP take more than 2 ms, and 89 in ns-3.
- pFabric's probe mode: 50 flows of 20 MB to one host lose 2.5% of all bytes, and 6.3% in ns-2.
- Sizing router buffers: 3% fewer drops than in ns-2 with 100 flows and 64 packets, under the same rules for the window.
