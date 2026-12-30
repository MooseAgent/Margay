# ExpressPass

[ExpressPass](https://doi.org/10.1145/3098822.3098840) (Cho, Jang and Han, SIGCOMM 2017) schedules data with credits. A receiver sends credits to the sender of a flow, and each credit lets 1 packet go. Every port limits the rate of credits so that the data they trigger fits the link in the other direction, and drops the excess. Once per RTT a receiver adjusts the credit rate of a flow to the loss of its credits. We compare margay with the authors' ns-2 on the same flows and paths. The data rate on a link shared by 4 to 1,024 flows agrees within 0.1 points, and the mean FCT of web search flows on the paper's fat tree within 0.9%. We also run the workloads of the paper's queue table, where the random credit sizes of the authors' script overload links with long flows in both directions.

## Setup

All links run at 10 Gb/s. A data packet is 1,538 bytes with preamble and inter-frame gap, and a credit 84 bytes on average, so data can use about 94.8% of a link. Flows start at half the maximum credit rate (α = 1/2) with an aggressiveness factor of 1/16 (`w_init`), as in the authors' script for the fat tree. The size and the spacing of credits are random in both simulators. Ranges are over 3 seeds.

The reference is [ns2-xpass](https://github.com/kaist-ina/ns2-xpass) at commit `f4e38bc`, run by [ns-2.sh](ns-2.sh). [ns2-xpass.patch](ns2-xpass.patch) makes it build with current compilers, seeds its random numbers, reports the arrival of the last byte of each flow, and picks a path by the number of the flow. margay is `examples/expresspass_2017.rs` with the preset [`ns2-xpass-f4e38bc`](../../src/model/presets/ns2-xpass-f4e38bc.md).

## Comparison with the authors' ns-2

In the first scenario long flows share 1 link with an RTT of 100 µs. The table shows the data rate as a share of the link, the max queue in samples 1 µs apart and Jain's index of the goodput over 100 ms, after a warm-up of 100 ms.

| Flows | Data rate, ns-2 | margay | Max queue, ns-2 | margay | Jain's index, ns-2 | margay |
| --- | --- | --- | --- | --- | --- | --- |
| 4 | 94.8% to 95.0% | 94.9% to 95.0% | 3.1 KB | 3.1 KB | 0.989 to 0.993 | 0.995 to 0.998 |
| 16 | 91.9% to 92.1% | 91.8% to 92.1% | 3.1 KB | 3.1 KB | 0.992 to 0.995 | 0.987 to 0.994 |
| 64 | 95.4% | 95.4% | 3.1 KB | 3.1 KB | 0.994 to 0.996 | 0.994 to 0.996 |
| 256 | 96.0% | 96.0% | 1.5 KB | 1.5 KB | 0.995 | 0.994 to 0.995 |
| 1,024 | 96.3% | 96.3% | 1.5 KB | 1.5 KB | 0.986 to 0.987 | 0.987 to 0.988 |

The paper reports about 95% and a max queue of 1.34 KB. Many flows exceed 94.8% because credits vary in size and short ones pass the rate limit more often. With credits of one size margay has 94.6% to 94.8%, and 91.4% with 16 flows.

When a flow joins another one, its goodput is 2.5, 3.1 and 3.9 Gb/s after 0.3, 1 and 2 ms in ns-2, and 2.5, 3.2 and 4.2 Gb/s in margay (mean over 20 seeds, in intervals of 100 µs).

The second scenario is the paper's fat tree with 192 hosts, 3:1 oversubscribed at the ToR switches. Web search flows arrive for 100 ms as a Poisson process that loads the ToR uplinks to 60%. The table shows the mean FCT in µs. The last column is the difference on the same flows.

| Flow size | Flows | ns-2 | margay | Difference |
| --- | --- | --- | --- | --- |
| all | 2,580 to 2,721 | 4,875 to 5,905 | 4,832 to 5,876 | -0.9% to -0.4% |
| up to 10 kB | 401 to 424 | 162 to 164 | 160 to 164 | -2.2% to 0.4% |
| 10 to 100 kB | 988 to 1,053 | 271 to 290 | 271 to 282 | -4.9% to 4.2% |
| 100 kB to 1 MB | 390 to 439 | 1,459 to 1,739 | 1,429 to 1,730 | -2.0% to -0.5% |
| over 1 MB | 771 to 836 | 15,345 to 17,890 | 15,214 to 17,787 | -0.9% to -0.3% |

The credits explain differences of this size. On one set of flows another seed changes the mean of a size group by up to 5% within each simulator, and the ranges of the 2 simulators overlap in every group. No data packet is lost in either.

## Comparison with the paper

Table 3 of the paper gives the queue lengths of switches at 10 Gb/s in KB. We run its 4 workloads with the authors' flow size files and the paper's α = `w_init` = 1/16. Each run has 100,000 flows, as in the paper, or 20,000 for data mining.

| Workload | Load | Mean, paper | margay | Max, paper | margay |
| --- | --- | --- | --- | --- | --- |
| Web server | 20% | 0.14 | 0.03 | 30.8 | 26.1 |
| | 40% | 0.32 | 0.14 | 29.3 | 17.2 |
| | 60% | 0.41 | 0.34 | 20.8 | 17.2 |
| Cache follower | 20% | 0.07 | 0.03 | 34.0 | 26.1 |
| | 40% | 0.27 | 0.15 | 41.8 | 27.8 |
| | 60% | 0.50 | 0.36 | 32.3 | 23.2 |
| Web search | 20% | 0.08 | 0.04 | 40.2 | 30.9 |
| | 40% | 0.29 | 0.16 | 49.3 | 28.4 |
| | 60% | 0.54 | 0.36 | 30.9 | 26.1 |
| Data mining | 20% | 0.06 | 0.06 | 38.5 | 305.8 |
| | 40% | 0.12 | 0.11 | 40.7 | 94.2 |
| | 60% | 0.47 | 0.16 | 46.1 | 51.4 |

The means grow with the load as in the paper, and none is higher. The paper does not say how it averages. We sample every port of every switch each 1 µs until the last flow ends. Samples 100 ns apart raise the max by at most 1 packet in the two runs we tried, web server and web search at 60% load with 10,000 flows. The max agrees in scale except for data mining at 20% and 40% load, which has flows of up to 1 GB.

These flows show a weakness of the credit sizes in the authors' script. Credits have 76 to 92 bytes, and the rate limit is set for their mean of 84. A nearly full queue has room for a short credit more often than for a long one, so the credits that get through are shorter than the mean and trigger up to 96% of the link rate in data. A link that also carries 5% of credits for the data of the other direction is then overloaded by about 1%, and its queue grows as long as the flows last. On the first 3,000 flows at 20% load the queue reaches 351 KB in ns-2. In margay it reaches its limit of 384.6 KB, and 54 data packets are dropped. With credits of one size (`spread=0`) the max is 23 KB. The paper gives credits 84 to 92 bytes, which leaves a reserve. With these (`bytes=88 spread=4`) the max is 12 to 20 KB over the 12 rows, and no more than 16 KB for data mining.

In the paper's parking lot 1 flow crosses 1 to 6 links and competes with 1 other flow on each. The table shows the data rate of the least utilized link as a share of the possible 94.8%, with the parameters of the authors' script for it (4 µs per link, a queue of 2 credits, α = `w_init` = 1/32).

| Links | Paper | ns-2 | margay |
| --- | --- | --- | --- |
| 1 | 100% | 99.7% | 98.8% to 99.0% |
| 2 | 98.0% | 97.0% to 97.3% | 95.8% to 96.2% |
| 6 | 97.8% | 95.9% to 96.1% | 96.2% to 96.5% |

Without the feedback from credit loss, the paper reports 83.3% with 2 links and 60% with 6.

## Differences

- margay counts a packet as queued until its last bit has left, and ns-2 until its first. With a queue of only 2 credits margay therefore drops more of them. If we count as ns-2 does, the parking lot has the values of ns-2 within 0.4 points (99.6% to 99.7%, 97.1% to 97.3%, and 96.0% to 96.5%).
- The authors' simulator differs from Algorithm 1 of the paper, and margay follows the simulator. The target loss falls from 12.5% to 0 as a flow approaches the maximum rate, and is 10% in the paper. The aggressiveness factor grows by 0.05 per RTT without loss, and in the paper by half the way to 1/2.
- The paper reports that a new flow converges within 3 RTTs, without a definition. In both simulators its goodput is 60% to 70% of the fair share by then if α = `w_init` = 1/2, and within 5% of it after 20 RTTs.
- In margay the receiver confirms that a flow has arrived, which the paper leaves to TCP above ExpressPass. This adds 1 or 2 packets of 84 bytes to a flow.
- With random loss a flow in the authors' simulator can stall. A sender that has stopped its credits and then has to retransmit requests new ones. If the request is lost, a credit that was still in flight passes for the answer. In margay a credit names the request it answers.

## How to run

```console
$ reproductions/expresspass-2017/ns-2.sh dumbbell 16 ms=200
$ cargo run --release --features mimalloc --example expresspass_2017 -- dumbbell 16 ms=200
$ cargo run --release --features mimalloc --example expresspass_2017 -- convergence
$ cargo run --release --features mimalloc --example expresspass_2017 -- flows us=100000 >flows.txt
$ reproductions/expresspass-2017/ns-2.sh fat-tree flows.txt
$ cargo run --release --features mimalloc --example expresspass_2017 -- fat-tree flows.txt
$ cargo run --release --features mimalloc --example expresspass_2017 -- parking-lot 6 ms=100 delay=4 credits=2 alpha=32 w=32
```

`ns-2.sh` takes the arguments of the example, and its first run builds ns-2 in about 2 minutes. `seed=2` gives other random numbers. For Table 3 run the example's `fat-tree` with `queues=1 alpha=16 w=16`, and give `flows` a file of the authors, such as `sizes=target/ns2-xpass/workloads/workload_search.tcl`, a `load` and a time: `us=3630000` is 100,000 flows at 60% load.
