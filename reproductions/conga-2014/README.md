# CONGA, LetFlow and DRILL

This page compares 3 load balancing schemes for leaf-spine fabrics with ECMP. [CONGA](https://people.csail.mit.edu/alizadeh/papers/conga-sigcomm14.pdf) (Alizadeh et al., SIGCOMM 2014) sends each flowlet over the least congested path, as measured by the switches and fed back between leaves. [LetFlow](https://www.usenix.org/conference/nsdi17/technical-sessions/presentation/vanini) (Vanini et al., NSDI 2017) sends each flowlet over a random path. [DRILL](https://doi.org/10.1145/3098822.3098839) (Ghorbani et al., SIGCOMM 2017) picks a path for every packet from local queue lengths. We run them in margay and in the ns-3 of the Hermes authors on the same flows. The mean flow completion time (FCT) of ns-3 is in margay's range over 10 seeds in 9 of 14 cases, and up to 4% below it in 3 more. Under DRILL it is 5% and 9% above the range, which we [trace](#differences) to the TCP of that ns-3.

## Setup

The fabric connects 32 hosts through 4 leaf and 4 spine switches. All links are 10 Gb/s with 10 µs of delay, so the fabric is 2:1 oversubscribed. Hosts run DCTCP. Flow sizes follow the web search workload, and flows arrive as a Poisson process for 0.3 s at 40% or 70% of the capacity between leaves. The flowlet timeout is 500 µs. In the asymmetric case one leaf-spine link has 20% of the speed.

The reference is [ns3-load-balance](https://github.com/snowzjx/ns3-load-balance), the ns-3 of the authors of Hermes (SIGCOMM 2017), at commit `41a13506`. [ns-3.sh](ns-3.sh) applies [ns3-load-balance.patch](ns3-load-balance.patch) and runs it. margay is `examples/conga_2014.rs` with the preset [`ns3-load-balance-41a1350`](../../src/model/presets/ns3-load-balance-41a1350.md). The schemes are switch programs written from the papers (`src/model/program/`).

## Results

FCT is in ms, over the flows that completed in all runs. ns-3 has 1 run, and margay shows the range over 10 seeds.

| Links | Load | Scheme | Mean, ns-3 | margay | Mean up to 100 kB, ns-3 | margay | 99th percentile, ns-3 | margay |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Symmetric | 40% | ECMP | 4.29 | 4.19 to 4.59 | 0.48 | 0.45 to 0.49 | 50.6 | 45.3 to 57.5 |
| | | LetFlow | 4.24 | 4.21 to 4.62 | 0.46 | 0.46 to 0.50 | 45.2 | 44.0 to 54.9 |
| | | CONGA | 3.27 | 3.41 to 3.52 | 0.37 | 0.36 to 0.39 | 36.3 | 35.0 to 38.8 |
| | | DRILL | 5.77 | 5.35 to 5.47 | 0.34 | 0.31 to 0.32 | 80.7 | 64.5 to 70.3 |
| | 70% | ECMP | 9.25 | 8.54 to 10.20 | 0.73 | 0.73 to 0.77 | 97.8 | 95.2 to 127.2 |
| | | LetFlow | 8.82 | 8.69 to 9.82 | 0.72 | 0.72 to 0.77 | 97.6 | 91.7 to 120.3 |
| | | CONGA | 6.53 | 6.41 to 6.91 | 0.53 | 0.56 to 0.60 | 71.9 | 68.9 to 77.8 |
| | | DRILL | 10.79 | 9.75 to 9.86 | 0.44 | 0.38 to 0.39 | 136.0 | 121.5 to 125.5 |
| Asymmetric | 40% | ECMP | 10.30 | 9.22 to 18.19 | 0.94 | 0.84 to 1.03 | 233.9 | 208.2 to 508.6 |
| | | LetFlow | 5.78 | 5.41 to 6.07 | 0.60 | 0.63 to 0.69 | 61.2 | 55.8 to 76.5 |
| | | CONGA | 3.85 | 3.94 to 4.13 | 0.40 | 0.40 to 0.45 | 39.5 | 41.7 to 46.6 |
| | 70% | ECMP | 11.46 | 11.47 to 13.48 | 1.39 | 1.43 to 1.63 | 210.9 | 209.5 to 334.4 |
| | | LetFlow | 11.76 | 11.73 to 12.94 | 0.86 | 0.92 to 0.99 | 142.9 | 120.7 to 155.4 |
| | | CONGA | 9.83 | 9.39 to 9.89 | 0.70 | 0.75 to 0.80 | 121.8 | 110.9 to 126.0 |

Both simulators rank the schemes the same way. CONGA has the lowest mean in every case. On symmetric links it is 24% and 29% below ECMP in ns-3, and 21% and 28% in margay. LetFlow gains nothing there, and on asymmetric links at 40% load it is 44% below ECMP in ns-3 and 58% in margay. DRILL has the lowest FCT for flows up to 100 kB and the highest mean, because TCP takes reordering for loss. Its paper adds a reordering buffer below TCP at the receiver, which neither simulator has here.

## Behavior of the reference

margay follows 2 choices of ns3-load-balance in this comparison.

- Its receiver does not ACK a segment that arrives again: the call is commented out with "TODO Check". RFC 9293 asks for that ACK. With reordering this matters, because such an ACK counts as a duplicate and triggers further retransmissions. With it (`ack_duplicates: true`) the mean of DRILL at 40% load is 5.9 ms instead of 5.4.
- Its sender leaves the send loop after 2 segments, so an initial window of 10 acts like 2 (`max_burst: 2`).

The patch fixes a crash: CONGA erases map entries while it iterates over them, and reads one that may be missing.

## Differences

- Under DRILL margay is faster. On 4 sets of flows its mean is 5% to 10% lower, and that of flows up to 100 kB 7% to 14%. DRILL reorders packets, which gives many duplicate ACKs, and the reference has rules of its own for them. A duplicate ACK lets out 1 segment even if the window has room for more. When the sender halves the data in flight, it does not count the 3 segments that the duplicate ACKs stand for, where RFC 5681 counts them. After a recovery it does not limit the window to the data in flight as RFC 6582 does. DRILL also remembers the best queue of its last decision, for each destination host in the reference and for each destination leaf in margay, as the paper does per set of next hops. A copy of margay with these 4 rules has a mean 2% to 4% above the reference's, and for flows up to 100 kB one from 6% below to 1% above it.
- The reference drops the last segment of a flow if it overtakes both the end of the handshake and the first segment. The flow then waits 5 ms for its RTO. Under DRILL at 70% load that happens to 4 of the 345 flows up to 10 kB.
- For flows up to 100 kB the mean under CONGA is 6% to 15% higher in margay at 70% load. The reference counts a packet as load when it is queued, and the load it reports has no upper limit. margay counts a packet when it is sent and reports the load in 3 bits, as the CONGA paper has it. In a copy of margay that does what the reference does, the mean is 2% to 11% higher. The rest is not traced.
- ECMP on asymmetric links depends most on the seed, because a few long flows that hash to the slow link dominate the mean. Up to 13 of 1,384 flows had not completed after 0.8 s at 40% load in margay, and 27 to 65 of 2,462 at 70% load, where ns-3 has 43.
- The testbed results of the CONGA paper use CUBIC and are not compared. Its finding that a failed link hurts ECMP far more than CONGA holds here.

## How to run

```console
$ reproductions/conga-2014/ns-3.sh Conga 0.4 >flows.txt
$ cargo run --release --features mimalloc --example conga_2014 -- flows.txt lb=conga until=800 seed=1
$ reproductions/conga-2014/ns-3.sh Conga 0.4 true >flows-slow.txt
$ cargo run --release --features mimalloc --example conga_2014 -- flows-slow.txt lb=conga until=800 seed=1
```
