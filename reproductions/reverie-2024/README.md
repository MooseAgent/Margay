# Reverie

[Reverie](https://www.usenix.org/conference/nsdi24/presentation/addanki-reverie) (Addanki, Bai, Schmid and Apostolaki, NSDI 2024) shares the buffer of a switch between RDMA and TCP. SONiC, the usual switch software, gives lossless and lossy traffic pools and thresholds of their own, so a burst of one takes the buffer of the other. Reverie admits both by a single threshold on the free buffer, and holds against it not the length of a queue but its moving average, so that a queue may exceed the threshold for the length of a burst. On the same flows margay and the authors' ns-3 agree, once the ns-3 no longer [counts queues as congested](#a-count-that-went-stale) that have drained. At the paper's rate of queries margay has, on average over 4 loads, 57% fewer PFC pauses than SONiC under bursts of RDMA and a 16% lower FCT of the bursts. The paper reports 60% and 18.5%. Bursts of TCP have an FCT 33% lower than under SONiC on average up to 60% load, and the paper reports 33.7%.

## Setup

There are 16 leaves with 16 hosts each and 4 spines, with 25 Gb/s and 2 µs on every link. A switch has 2.56 MB. RoCEv2 with DCQCN uses a class with PFC, and CUBIC with a minimum RTO of 1 ms another class without. The two classes take turns packet by packet at every port.

We run 2 cases of the paper for 50 ms each:

- TCP carries web search flows, and hosts query 16 others that answer at the same time with 2 MB in total over RDMA.
- RDMA carries the web search flows, and the answers have 1.5 MB in total and use TCP.

Each host has 20 queries a second, 10 times as many as in the paper, so that 50 ms have 258 to 267 of them. The [last table](#the-rate-of-the-paper) has margay at the paper's rate for the 2 s of the authors' scripts.

margay is `examples/reverie_2024.rs` with the preset [`reverie-2024`](../../src/model/presets/reverie-2024.md). It writes its flows to a file, which gives each of them its spine as well. [ns-3.sh](ns-3.sh) runs the same file on the authors' [ns3-datacenter](https://github.com/inet-tub/ns3-datacenter) at commit `4dd55d8` with [ns3-datacenter.patch](../ns3-datacenter.patch) and the settings of their script. An FCT slowdown is the FCT over 1 base RTT (17.28 µs) plus the transmission time of the flow at 25 Gb/s.

The paper holds every packet against the same threshold, and so do the tables. In the authors' program the first 100 packets of a TCP flow have a threshold 1,024 times as high under Reverie, a rule that ABM has for the first RTT of a flow. `sharing=reverie-ns3` has it too.

## Bursts of RDMA

The load is that of the TCP flows on the uplinks. "Answers" is the mean FCT slowdown of the RDMA answers, and "short flows" the 99th percentile of TCP flows up to 100 kB.

| Load | Buffer | Pauses, ns-3 | margay | Answers, ns-3 | margay | Short flows, ns-3 | margay |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 20% | SONiC | 5,004 | 5,156 | 12.1 | 12.2 | 11.8 | 12.4 |
| | Reverie | 2,808 | 2,834 | 11.9 | 11.9 | 8.7 | 9.6 |
| 40% | SONiC | 6,388 | 6,366 | 13.5 | 13.5 | 16.5 | 19.4 |
| | Reverie | 3,172 | 3,345 | 12.7 | 12.6 | 11.4 | 31.4 |
| 60% | SONiC | 8,579 | 9,078 | 15.1 | 15.1 | 16.9 | 33.1 |
| | Reverie | 3,991 | 3,902 | 13.2 | 13.3 | 44.9 | 40.9 |

Reverie has 44% to 53% fewer pauses than SONiC in ns-3 and 45% to 57% in margay. The short flows of TCP depend on the few that wait for an RTO. Under Reverie at 40% load these are 4 of 1,244 in ns-3 and 13 in margay, so the 99th percentile falls on either side of them. At 60% load they are 34 and 35 of 1,846. The rule of the program saves them: the 99th percentile is then 10.3 in both.

## Bursts of TCP

The load is that of the RDMA flows. "Answers" is the mean FCT slowdown of the TCP answers, and "short flows" the 99th percentile of RDMA flows up to 100 kB.

| Load | Buffer | Answers, ns-3 | margay | Short flows, ns-3 | margay |
| --- | --- | --- | --- | --- | --- |
| 20% | SONiC | 17.4 | 17.2 | 9.0 | 10.2 |
| | Reverie | 12.1 | 12.5 | 10.3 | 10.2 |
| 40% | SONiC | 17.4 | 17.5 | 13.2 | 12.2 |
| | Reverie | 12.4 | 12.8 | 14.3 | 13.9 |
| 60% | SONiC | 17.9 | 17.7 | 22.8 | 21.0 |
| | Reverie | 14.6 | 14.5 | 21.6 | 20.4 |

The answers have a slowdown 19% to 30% lower than under SONiC in ns-3 and 18% to 27% lower in margay. With the rule of the program they have a slowdown of 11.1, 11.3 and 12.0 in ns-3 and 11.1, 11.4 and 12.3 in margay, which is 31% to 36% lower.

The median over flows of the FCT in margay over that in ns-3 is between 0.99 and 1.01 in every row of both tables.

## The rate of the paper

Here each host has the paper's 2 queries a second, and flows start for 2 s. The table has the mean slowdown of the answers in margay, and the pauses under bursts of RDMA.

| Load | TCP answers, SONiC | Reverie | Pauses, SONiC | Reverie | RDMA answers, SONiC | Reverie |
| --- | --- | --- | --- | --- | --- | --- |
| 20% | 16.8 | 10.0 | 9,769 | 4,583 | 11.1 | 10.9 |
| 40% | 16.9 | 10.8 | 19,733 | 9,017 | 12.7 | 11.5 |
| 60% | 16.8 | 13.3 | 33,043 | 14,032 | 15.9 | 12.6 |
| 80% | 15.8 | 20.9 | 50,229 | 18,725 | 20.3 | 13.8 |

Over the 4 loads Reverie has 57% fewer pauses on average and a slowdown of the RDMA answers that is 16% lower. The paper reports 60% and 18.5%. The TCP answers have a slowdown 40%, 36% and 21% lower at the first 3 loads, and the paper reports 33.7% on average. At 80% load they are slower than under SONiC. The authors' scripts have PowerTCP for the RDMA flows in this case. We have DCQCN, which keeps the buffers full at that load: there are 602,044 pauses under SONiC and 256,581 under Reverie.

## A count that went stale

A threshold is α times the free buffer over the number of congested queues of the class. How far a queue counts as congested follows from its moving average. The authors' program works that out for a queue when a packet comes to it. After a burst no packet comes, and the queue stays in the count until the next burst for the same port, which at the paper's rate comes half a second later on average. So each port that has had a burst lowers the thresholds of all others.

The patch counts a queue anew when a packet leaves it too, as margay does. `STALE_COUNT=1` runs the program as published. Then the mean slowdown of the TCP answers is 18.9, 18.9 and 20.2 at 20%, 40% and 60% load, which is 9% to 13% above SONiC. The program has a second rule that hides this. The first 100 packets of a TCP flow, which are all 94 of an answer, have a threshold 1,024 times as high and get in as long as the pool has room.

## Differences

- The slowest answers over TCP take longer in ns-3. Under SONiC at 20% load 89 of the 4,128 need more than 2 ms there and 18 in margay. That is not traced.
- The program sets headroom aside for a class of control packets as well, whose bytes it does not count. The preset does the same with a class that has no traffic.
- Not run: ABM, which the authors extend to lossless classes, PowerTCP for RDMA, which the paper has under bursts of TCP, and other sizes of bursts.

## How to run

```console
$ cargo run --release --features mimalloc --example reverie_2024 -- tcp=40 write=flows.txt
$ cargo run --release --features mimalloc --example reverie_2024 -- flows=flows.txt sharing=sonic
$ reproductions/reverie-2024/ns-3.sh flows.txt sonic
$ cargo run --release --features mimalloc --example reverie_2024 -- rdma=40 tcp=0 rdma-burst=0 tcp-burst=1500000
$ cargo run --release --features mimalloc --example reverie_2024 -- tcp=40 queries=2 ms=2000 sharing=sonic
```

`sharing` is `reverie`, `reverie-ns3` for the rule of the program, or `sonic`, in the example and in the script. The first run of the script fetches ns3-datacenter and builds it in `target/`.
