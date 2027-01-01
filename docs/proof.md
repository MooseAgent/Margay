# Proofs

[Verus](https://github.com/verus-lang/verus) proves that no message arrives late in the parallel executor, that is, with a timestamp that its receiver has already passed. The proof is of the functions that run (`src/kernel/bounds.rs`), for all 64-bit values. CI repeats it on every change.

```console
$ proofs/verify.sh
39 verified, 0 errors
```

Building or using margay does not need Verus.

## What a result rests on

The table lists what has to hold for a parallel run to be right, and why we believe it.

| Property | Basis |
| --- | --- |
| No message arrives late in `Parallel` | proved, for edges that pass a check before the run |
| A message is put with the pass that covers its arrival, and a visit is told the first and the last time that it is for | proved, also that nothing overflows. The loops that use these functions are tested, and the timing wheel against an ordered map |
| `Parallel` gives the events, trace and checksum of `Sequential` | tested: every test runs on `Sequential` and on `Parallel` with 1, 2 and 3 threads |
| `Sequential` delivers everything once and in order | by reading its 200 lines |
| Every node is visited when it has something to do | tested in the same way, and in debug builds checked where a run stops |
| A switch that serves its ports one after the other behaves like one that does all in order of time | tested: `Sequential` does all in order of time, and the random networks of [design.md](design.md#switches) have all kinds of queues, shared buffers, PFC, losses, outages and circuits. In debug builds a shared buffer is compared with the queues after every visit |
| A node in 2 parts behaves like the whole one | tested on nodes that mix all they get into one number, and on 4 networks of switches |
| A port that does not look at its queues behaves like one that does | it does so only if all bytes that are there and all that come in the visit are together no more than what matters: the room of a queue, or its marking threshold. Tested on the ports under load of [design.md](design.md#switches) |
| A message respects the minimum delay and the order of its edge | checked on every send. One comparison does the work of 2, which is proved for all 64-bit values |
| Nothing a node does happens before its cause | a `Handler` has the time of its event and no other. Messages that a node passes on together are checked one by one. What else a node sends is checked against the start of its visit, so in between it can name a wrong time: `Sequential` refuses that and `Parallel` does not |
| The input is well formed | checked before the first event |
| What a node does depends only on its state and on what comes in, and not on where its visits end | the first is assumed. The second holds for every `Handler`, and is tested for switches: `Sequential` visits a node for one time only, and `Parallel` for many. Lints forbid the wall clock, the environment, thread-local state and hash maps with random order |
| A model follows its specification or its hardware | measured in the [reproductions](../reproductions/README.md) |

## The argument

`Parallel` advances nodes in passes, by a step L each. Not all are equally far. A node has a lag, the time by which it is behind the nodes that run furthest. If a pass goes from the hosts to the leaves to the spines, the spines have none, a leaf has the delay from a leaf to a spine, and a host has that from a host to a spine.

After p passes a node with lag g has done everything before p × L - g. Call this time run(p). A message that a node sends in the next pass leaves at run(p) or later, so over an edge with delay d it arrives at run(p) + d or later. By then its receiver has had p passes, or p + 1 if a pass visits it before the sender. The edge is safe if run(p) + d of the sender is not less than what the receiver has run. Both sides grow by L per pass, so this is one comparison for all passes: the lag of the sender must not exceed that of the receiver plus d, or if the receiver comes first, the lag plus L must not.

A node in parts has a lag for each, and what one part passes on to the next goes over an edge with a delay of 0. `Parallel` makes this comparison for every edge before a run and refuses a plan that fails. The code that makes the plan is long, and it does not have to be trusted: an error in it stops the run or slows it down, but cannot make it wrong.

The number of the pass that covers a time is a quotient. The kernel needs it for every message, and gets it from 2 multiplications and a comparison, because a division takes longer. That this is the quotient for all 64-bit values is part of the proof.

This is conservative synchronization as Chandy and Misra describe it ([Misra's survey](https://doi.org/10.1145/6462.6485), 1986). After 2 literature searches we know of no earlier machine-checked proof of a parallel simulation kernel.

## Trust in Verus

The proofs rely on Verus and the Z3 solver. Verus is young. Three ways to prove `false` with it were reported from October to December 2026 ([3029](https://github.com/verus-lang/verus/issues/3029), [3035](https://github.com/verus-lang/verus/issues/3035), [3766](https://github.com/verus-lang/verus/issues/3766)), and the pinned release has the fixes for all 3. The proof is integer arithmetic without recursion, collections or traits.

There are 2 checks against a prover that accepts too much. The script replaces the claim of the theorem by a false one and requires Verus to reject it. Unit tests check the same statements by enumeration for small numbers, without Verus.
