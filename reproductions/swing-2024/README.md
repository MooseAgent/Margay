# Swing

[Swing](https://www.usenix.org/conference/nsdi24/presentation/de-sensi) (De Sensi, Bonato, Saam and Hoefler, NSDI 2024) is an all-reduce for tori. As in recursive doubling 2 hosts exchange in each step, but they are closer to each other, so fewer messages share a link. We compare margay with the goodput that the authors published from their simulator, a version of SST, for 4 algorithms on 7 tori of 64 to 4,096 hosts. The goodput of Swing differs by 2% to 3% on average. On 128x8 its largest gain over the best other algorithm is 3.2x, and 3.1x in SST. On a square torus Swing is the best up to the same size of the vector in both.

## Setup

The reference is the plots in [the authors' repository](https://github.com/HLC-Lab/swing-allreduce-sim) at commit `98ad4eb`, which are Figures 6, 10 and 11 of the paper. [published.py](published.py) reads the points of the lines from the PDFs. We have not run their simulator. margay is `examples/swing_2024.rs` with the preset [`swing-2024`](../../src/model/presets/swing-2024.md).

Each host has a switch, which has a link of 400 Gb/s and 100 ns to each of its neighbors. A packet has 8,192 bytes, and a switch passes it on 300 ns after its first 256 bytes have come. Packets go by dimension order with 2 virtual channels. A host divides the vector among as many lanes as it has ports, and starts a step once every message of the step before has left and has come. Swing and recursive doubling have a variant for latency and one for bandwidth, and the better of the 2 counts, as in the paper. Goodput is the size of the vector over the time until the last host has the result.

## 64x64

The table has the goodput on a torus of 64x64 in Gb/s, SST / margay.

| Vector | Swing | Recursive doubling | Bucket |
| --- | --- | --- | --- |
| 32 B | 0.00636 / 0.00638 | 0.00447 / 0.00447 | 0.00111 / 0.00111 |
| 2 KiB | 0.407 / 0.407 | 0.286 / 0.285 | 0.071 / 0.071 |
| 32 KiB | 6.11 / 6.23 | 3.35 / 3.54 | 1.14 / 1.14 |
| 512 KiB | 48.3 / 49.1 | 30.3 / 30.5 | 18.2 / 17.8 |
| 2 MiB | 162 / 166 | 73.2 / 68.7 | 66.8 / 66.9 |
| 8 MiB | 387 / 396 | 101 / 102 | 214 / 214 |
| 32 MiB | 584 / 587 | 94.8 / 114 | 477 / 475 |
| 128 MiB | 628 / 657 | 104 / 113 | 680 / 683 |
| 512 MiB | 621 / 553 | 116 / not run | 763 / 767 |

In both Swing is the best up to 32 MiB, and bucket from 128 MiB on. The packets of recursive doubling wait in the network, and for 512 MiB they take more than the 8 GB of our machine.

## All tori

The gain is the largest one of Swing over the best other algorithm at any size. The next columns have the largest vector for which Swing is the best, up to 512 MiB. The last 4 have the mean difference in goodput between SST and margay over 13 sizes from 32 B on. Rings are 2 Hamiltonian ones, which need 2 dimensions.

| Torus | Gain, SST | margay | Best up to, SST | margay | Swing | Recursive doubling | Bucket | Rings |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 8x8 | 1.6x | 1.9x | 8 MiB | 8 MiB | 2.8% | 5.3% | 2.4% | 0.6% |
| 64x64 | 2.2x | 2.4x | 32 MiB | 32 MiB | 2.2% | 3.6% | 0.3% | 0.9% |
| 64x16 | 2.5x | 2.7x | 32 MiB | 32 MiB | 2.7% | 2.4% | 1.3% | 0.9% |
| 128x8 | 3.1x | 3.2x | 128 MiB | 32 MiB | 2.0% | 2.7% | 2.6% | 0.9% |
| 256x4 | 2.8x | not run | 32 MiB | not run | 1.6% | not run | 2.4% | 0.9% |
| 8x8x8 | 2.0x | 2.1x | 512 MiB | 32 MiB | 2.0% | 3.7% | 1.8% | |
| 8x8x8x8 | 1.9x | 2.2x | 512 MiB | 512 MiB | 3.1% | 2.3% | 1.7% | |

On 256x4 some peers in recursive doubling are 128 hops apart, and margay carries a packet over 127 at most. On 8x8x8 Swing has 104% of the goodput of bucket for 128 MiB in SST and 99.6% in margay, so a small difference decides which is the best.

## Delays that double

If each step took what its busiest link needs, Swing would have a goodput of 675 Gb/s on 64x64 and 655 on 64x16 for large vectors. With 1 virtual channel (`channels=1`) margay has 673 and 654 for 512 MiB. With 2, as in the authors' simulator, it has 553 and 649, and SST 621 and 616.

A packet changes to the second channel at the first switch of a ring. On the links behind that switch the 2 channels take turns, though one has more messages to send than the other. So a few hosts end a step some µs later than the rest. Their messages then share links with those of the next step. In the second half of the algorithm each step has twice the bytes of the one before, and the delay doubles with them. On 64x16 with 128 MiB it grows from 8 to 320 µs in 10 steps, and the goodput is 536 Gb/s in place of 648.

The first delay depends on how many packets a message has in the middle of the algorithm, and on how a switch takes turns. In SST it comes at other sizes than in margay. So from 32 MiB on Swing's goodput in margay is between 12% lower and 5% higher. This is also why bucket is the best for 128 MiB on 128x8 in margay. With 1 channel Swing is, as in SST.

## Other differences

- Bucket and rings take up to 5% longer in SST on 8x8. For each stage the difference is 3/8 of the time of a message, which is what a host needs to hand 3 messages to its switch over a link of 3.2 Tb/s. With this added margay has 5,593.4 and 5,415.2 µs for 512 MiB, and SST 5,593.6 and 5,415.6.
- For the steps where both ways around a ring are as long, a packet takes the one with more credits in SST. In margay the number of the flow picks one. The goodput of recursive doubling is so up to 20% higher in margay, and up to 9% lower.
- Not traced: from 32 KiB to 2 MiB Swing has up to 14% more goodput in margay. Where the sides of a torus differ, bucket has up to 13% more for 128 and 512 MiB.

## How to run

```console
$ git clone https://github.com/HLC-Lab/swing-allreduce-sim target/swing
$ git -C target/swing checkout 98ad4eb
$ python3 reproductions/swing-2024/published.py target/swing 64x64
$ cargo run --release --features mimalloc --example swing_2024 -- 64x64 swing variant=latency bytes=32,2048,131072
$ cargo run --release --features mimalloc --example swing_2024 -- 64x64 swing variant=bandwidth bytes=131072,2097152,536870912
$ cargo run --release --features mimalloc --example swing_2024 -- 64x16 swing bytes=134217728 channels=1
```
