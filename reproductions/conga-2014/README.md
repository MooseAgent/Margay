# CONGA, LetFlow and DRILL

This page compares 3 load balancing schemes for leaf-spine fabrics with ECMP. [CONGA](https://people.csail.mit.edu/alizadeh/papers/conga-sigcomm14.pdf) (Alizadeh et al., SIGCOMM 2014) sends each flowlet over the least congested path, as measured by the switches and fed back between leaves. [LetFlow](https://www.usenix.org/conference/nsdi17/technical-sessions/presentation/vanini) (Vanini et al., NSDI 2017) sends each flowlet over a random path. [DRILL](https://doi.org/10.1145/3098822.3098839) (Ghorbani et al., SIGCOMM 2017) picks a path for every packet from local queue lengths. We run them in margay and in the ns-3 of the Hermes authors on the same flows. The mean flow completion time (FCT) of ns-3 is in margay's range over 10 seeds in 8 of 14 cases, and up to 4% below it in 4 more. Under DRILL it is 6% and 9% above the range, which we [trace](#differences) to the TCP of that ns-3.

## Setup

The fabric connects 32 hosts through 4 leaf and 4 spine switches. All links are 10 Gb/s with 10 µs of delay, so the fabric is 2:1 oversubscribed. Hosts run DCTCP. Flow sizes follow the web search workload, and flows arrive as a Poisson process for 0.3 s at 40% or 70% of the capacity between leaves. The flowlet timeout is 500 µs. In the asymmetric case one leaf-spine link has 20% of the speed.

The reference is [ns3-load-balance](https://github.com/snowzjx/ns3-load-balance), the ns-3 of the authors of Hermes (SIGCOMM 2017), at commit `41a13506`. [ns-3.sh](ns-3.sh) applies [ns3-load-balance.patch](ns3-load-balance.patch) and runs it. margay is `examples/conga_2014.rs` with the preset [`ns3-load-balance-41a1350`](../../src/model/presets/ns3-load-balance-41a1350.md). The schemes are switch programs written from the papers (`src/model/program/`).

## Results

FCT is in ms, from the start of a flow until its receiver has all of it, over the flows that completed in all runs of a case. ns-3 has 1 run, and margay shows the range over 10 seeds.

| Links | Load | Scheme | Mean, ns-3 | margay | Mean up to 100 kB, ns-3 | margay | 99th percentile, ns-3 | margay |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Symmetric | 40% | ECMP | 4.42 | 4.24 to 4.74 | 0.61 | 0.57 to 0.61 | 50.7 | 44.8 to 54.3 |
| | | LetFlow | 4.37 | 4.18 to 4.87 | 0.59 | 0.59 to 0.62 | 45.3 | 44.5 to 58.8 |
| | | CONGA | 3.38 | 3.50 to 3.66 | 0.47 | 0.47 to 0.48 | 36.5 | 35.8 to 40.9 |
| | | DRILL | 5.87 | 5.41 to 5.54 | 0.43 | 0.40 to 0.41 | 80.8 | 62.9 to 70.4 |
| | 70% | ECMP | 9.44 | 8.35 to 10.06 | 0.92 | 0.89 to 0.92 | 98.0 | 91.6 to 114.0 |
| | | LetFlow | 9.00 | 8.85 to 9.93 | 0.90 | 0.91 to 0.95 | 97.8 | 93.9 to 135.4 |
| | | CONGA | 6.66 | 6.58 to 6.84 | 0.66 | 0.71 to 0.75 | 72.1 | 66.9 to 76.5 |
| | | DRILL | 10.89 | 9.80 to 9.96 | 0.54 | 0.48 to 0.49 | 136.1 | 121.8 to 126.7 |
| Asymmetric | 40% | ECMP | 11.24 | 11.75 to 19.11 | 1.16 | 1.01 to 1.20 | 240.8 | 267.3 to 464.4 |
| | | LetFlow | 5.98 | 5.62 to 6.29 | 0.80 | 0.76 to 0.84 | 61.6 | 59.9 to 71.4 |
| | | CONGA | 3.97 | 4.08 to 4.37 | 0.52 | 0.52 to 0.55 | 40.1 | 38.7 to 50.5 |
| | 70% | ECMP | 11.51 | 10.91 to 13.91 | 1.66 | 1.56 to 1.94 | 211.5 | 165.0 to 334.8 |
| | | LetFlow | 12.01 | 12.15 to 13.15 | 1.11 | 1.11 to 1.18 | 143.3 | 138.4 to 163.8 |
| | | CONGA | 10.02 | 9.83 to 10.39 | 0.89 | 0.93 to 1.00 | 122.1 | 112.2 to 128.8 |

Both simulators rank the schemes the same way. CONGA has the lowest mean in every case. On symmetric links it is 24% and 29% below ECMP in ns-3, and 21% and 27% in margay. LetFlow gains nothing there, and on asymmetric links at 40% load it is 47% below ECMP in ns-3 and 59% in margay. DRILL has the lowest FCT for flows up to 100 kB and the highest mean, because TCP takes reordering for loss. Its paper adds a reordering buffer below TCP at the receiver, which neither simulator has here.

## Behavior of the reference

margay follows 2 choices of ns3-load-balance in this comparison.

- Its receiver does not ACK a segment that arrives again: the call is commented out with "TODO Check". RFC 9293 asks for that ACK. With reordering this matters, because such an ACK counts as a duplicate and triggers further retransmissions. With it (`ack_duplicates: true`) the mean of DRILL at 40% load is 6.0 ms instead of 5.5.
- Its sender leaves the send loop after 2 segments, so an initial window of 10 acts like 2 (`max_burst: 2`).

The patch fixes a crash: CONGA erases map entries while it iterates over them, and reads one that may be missing.

## Differences

- Under DRILL margay is faster. Its mean is 6% and 9% lower at 40% and 70% load, and that of flows up to 100 kB 7% and 10%. DRILL reorders packets, which gives many duplicate ACKs, and the reference has rules of its own for them. A duplicate ACK lets out 1 segment even if the window has room for more. When the sender halves the data in flight, it does not count the 3 segments that the duplicate ACKs stand for, where RFC 5681 counts them. After a recovery it does not limit the window to the data in flight as RFC 6582 does. DRILL also remembers the best queue of its last decision, for each destination host in the reference and for each destination leaf in margay, as the paper does per set of next hops. A copy of margay with these 4 rules has a mean 2% and 3% above the reference's, and for flows up to 100 kB one 0.3% above and 2% below it.
- In the reference a last segment must not overtake the end of the handshake. It is dropped, and the flow waits 5 ms for its RTO, or if it is the only segment, the receiving application is never told of the connection. Under DRILL at 70% load the first happens to 4 flows and the second to 9, of the 345 up to 10 kB. We leave the 9 out.
- For flows up to 100 kB the mean under CONGA is 8% and 10% higher in margay at 70% load. The reference counts a packet as load when it is queued, and the load it reports has no upper limit. margay counts a packet when it is sent and reports the load in 3 bits, as the CONGA paper has it. In a copy of margay that does what the reference does, the mean is 5% to 7% higher. The rest is not traced.
- ECMP on asymmetric links depends most on the seed, because a few long flows that hash to the slow link dominate the mean. Up to 11 of 1,384 flows had not completed after 0.8 s at 40% load in margay, and 14 to 60 of 2,462 at 70% load, where ns-3 has 43.
- The testbed results of the CONGA paper use CUBIC and are not compared. Its finding that a failed link hurts ECMP far more than CONGA holds here.

## How to run

```console
$ reproductions/conga-2014/ns-3.sh Conga 0.4 >flows.txt
$ cargo run --release --features mimalloc --example conga_2014 -- flows.txt lb=conga until=800 seed=1
$ reproductions/conga-2014/ns-3.sh Conga 0.4 --asymCapacity2=true >flows-slow.txt
$ cargo run --release --features mimalloc --example conga_2014 -- flows-slow.txt lb=conga until=800 seed=1
```
