# Design

margay is a packet-level network simulator written in Rust. A small kernel orders and delivers events and knows no network protocol. Links, switches, hosts and transports are models written on top of it. This document gives the principles, the kernel, what a model is, how each guarantee is established, and the interfaces to other programs.

The kernel, the sequential executor and the first models are implemented: port, switch, host, fat tree, and NDP, which is compared with htsim in [reproductions.md](reproductions.md). The UET transport, optical circuit switches, the C binding and the proofs are not. Every number below is arithmetic or comes from the source named beside it. Measurements are in [performance.md](performance.md).

## Scope

margay is designed first for the networks that connect accelerators in AI training clusters. Two public documents describe how those networks work in late 2026: the [Ultra Ethernet](https://ultraethernet.org/) Specification v1.1 of October 2026 (UE 1.1 below), and the paper [Resilient AI Supercomputer Networking using MRC and SRv6](https://arxiv.org/abs/2605.04333) (the MRC paper below). Both send the packets of one flow over many paths and recover from loss at the endpoints. The MRC paper describes a training job on 75,000 GPUs.

A third document describes a datacenter network in production whose blocks are joined by optical circuit switches. In [Jupiter Evolving](https://storage.googleapis.com/gweb-research2023-media/pubtools/6752.pdf) (SIGCOMM 2022) Google's datacenter network has no spine of packet switches: optical circuit switches of 136 ports join its blocks directly, and software changes which block is joined to which. margay gives such switches the same priority as the Ultra Ethernet transport. [Optical circuit switches](#optical-circuit-switches) says how they will be modelled.

The design assumes the following.

- The unit is a packet on a link. Bits and symbols are not simulated, and the physical layer appears as a frame loss ratio.
- Links are wired. Each has fixed ends and a delay above zero, and delivers frames in the order they were sent. An optical circuit switch is an end like any other: what it joins changes, and its fibers do not.
- Hosts are models. No operating system, driver or application binary runs inside a simulation.
- The size to plan for is 100,000 endpoints at 800 Gb/s.

## Principles

1. A run is a function of its inputs. The inputs are the topology, the models and their parameters, the traffic, the faults and one seed. The same inputs give the same output bit for bit, on any number of threads.
2. One executor defines the result. An executor is the program that delivers events to models. The sequential executor is the definition, and a faster one is correct when every node receives the same events in the same order. A method that changes the result is an approximation: it is written as a model and reports its error.
3. Delay is the only source of independence. Two events at different nodes can run in either order, or at once, when the delay between the nodes is longer than the gap between the events. Nothing else permits parallel execution, and nothing is rolled back.
4. The kernel knows no protocol. It has nodes, edges, messages and timers. Frames, queues, headers and flow control are models.
5. A model is a pure program. What a handler does depends on the node's state and the event it was given, and on nothing else. Models are the part a user reads and changes, so each is written to be compared with its specification.
6. Every guarantee has a stated basis: proved, checked, measured or assumed. The output of a run says which applies to it.
7. Faults are inputs. A failed link, a loss rate or a switch that stops forwarding is given with a time, as traffic is.
8. Cost is counted per packet-hop. An event exists only where the outcome is not already determined.
9. The trace is the result. Every statistic is computed from the trace, and the choice of what to record cannot change what happens.

A new feature is a model, or a program that reads the trace. A feature that needs a change to the kernel shows a fault in the kernel's design, and that is settled before the feature is added.

## The kernel

The kernel is the core that the README refers to. It consists of the following.

- Time is an unsigned 64-bit count of picoseconds, which covers 213 days. One byte takes a whole number of picoseconds at every Ethernet rate from 1 Gb/s (8,000 ps) to 1.6 Tb/s (5 ps), so serialization times add up without rounding.
- A node has private state and a handler.
- An edge goes from one node to another and has a minimum delay of at least 1 ps.
- A message is sent on an edge with a delay no shorter than the edge's minimum. Messages on one edge arrive in the order they were sent, so a medium that reorders is modelled at the receiving node.
- A timer is an event a node sets for itself, at least 1 ps ahead.

A run starts from input events, each for one node at one time. The handler receives one event at a time. It may change the node's state, send messages on the node's outgoing edges, set timers and emit trace records, and it can do nothing else. The kernel does not read what a message contains.

A node receives its events in order of time. Events at the same time are ordered by where they came from: input events first, then the node's own timers, then its incoming edges by number. Events from one place keep the order in which they were sent. This order is fixed by what was sent, whichever thread ran first.

Principle 1 follows by induction on time. Every delay is at least 1 ps, so the events any node receives at time t were all sent before t. Two runs that agree on everything before t agree on the events at t and on their order, and pure handlers then produce the same sends.

For example, hosts A and B are each joined to switch S by 2 m of cable, and each sends a frame that reaches S at the same picosecond. S receives A's frame first on every run, because A's edge has the lower number. A simulator that breaks ties by the order in which events were scheduled gives whichever event a thread scheduled first. The fixed order is repeatable and biased: the lower-numbered edge wins every tie. Inputs that would put many events on one picosecond, such as every host starting at time zero, should spread the start times with the seed.

### Executors

There are two executors, written apart from each other. They deliver the same events to each node in the same order, and they give the sink the same trace.

`Sequential` keeps all pending events in one queue and delivers the least. It is the definition in principle 2. A run only adds events later than the one it is delivering, so the queue files each event by the digits of its time and puts events in order among themselves only when they share a picosecond: a few by sorting, 64 or more by counting ([performance.md](performance.md#many-events-at-one-time)).

`Parallel` divides the nodes into parts and runs the parts on one or more threads. A node is a unit of state, chosen by whoever writes a model. A part is a set of nodes that advance together, chosen by the executor. A result can depend on how a model is divided into nodes and cannot depend on parts or threads.

The rule is the conservative one of Chandy and Misra, with its proof on paper in [Misra's 1986 survey](https://doi.org/10.1145/6462.6485): a node may receive an event once no earlier event can still reach it. `Parallel` applies the rule to all parts at once. The window is the least minimum delay of an edge between two parts. If the earliest pending event is at time t, no event sent from t on reaches another part before t plus the window. Each part therefore delivers its own events before t plus the window, in the order `Sequential` would, without hearing from the others. When every part has finished, the events sent between parts are handed over and the next window starts at the earliest event then pending.

Inside a part no queue orders the events. What comes on an edge comes in the order it was sent, which is the order it arrives in, so each incoming edge of a node is a line of messages, and a node's timers and input events are a heap of its own. The rule is applied again between the nodes of the part. A node runs up to the earliest moment a neighbour in the part may still send, plus the least delay of the edge between them. Below that bound it has every event it will get, and it handles them in a row, taking from its lines in order of time. In a rack with 2 m of cable to each host and 250 ns inside the switch, the switch runs up to 260 ns past its hosts and each host then up to 10 ns past the switch, so one pass over the rack moves it 270 ns, where a queue goes from node to node with nearly every event. A part passes over its nodes until all have reached the end of the window. Each pass delivers the earliest pending event at least, so none is empty. A pass costs the nodes of the part and the edges between them, whatever they have to do: a part of many nodes with little traffic and a short edge inside pays that for each small step.

Two rules say which nodes share a part. A node with a single neighbour joins that neighbour, because every event of the node comes from it or goes to it. A host is therefore in the part of its switch. The two ends of an edge shorter than half the median edge delay share a part, because an edge between parts that is much shorter than most would shorten the window of every part. In a network with 2 m of cable to each host, 50 m between switches and 250 ns inside a switch, every edge between two switches has a minimum delay of 500 ns. The parts are the racks and the spine switches, and the window is 500 ns.

Parts are dealt to threads by weight. A part weighs its nodes plus the edges into them, the heaviest part is dealt first, and each goes to the thread that has the least so far. Which parts exchange the most events is not considered. [Unison](https://doi.org/10.1145/3627703.3629574), a conservative parallel kernel for ns-3, also cuts the topology where link delays are long and balances the load between threads.

Each part keeps the records of a window. The calling thread sorts them by time and node and gives them to the sink, so a sink runs on one thread and sees the order of `Sequential`. A send that breaks a rule of the kernel stops the run at the end of its window. The run returns the violation `Sequential` would meet first, and the sink has received the records up to it and none after. A handler that panics on any thread ends the run with that panic.

The executor has no unsafe code. Threads share one lock that starts and ends a window, and a mailbox for each pair of threads. Threads start with each call of `run` and end with it, so a caller that stops often pays for starting them each time.

Optimistic execution, which runs ahead and rolls back when a message arrives late, is left out. It needs every model to save and restore its state, and it adds the rollback to what has to be proved.

How much there is to gain depends on delay. A signal takes about 5 ns per metre of cable, so 2 m in a rack gives 10 ns. In 10 ns a 64-port switch at 800 Gb/s under full load receives about 16 frames of 4 KiB. Across 100 m, which gives 500 ns, it receives about 780. A part gains when its window holds many of its events: its state is read into the cache once for all of them. A window that holds about one event per part costs more than it saves ([performance.md](performance.md)).

## Models

Everything a network engineer would name is a model: a port, a queue, a switch, a NIC, a transport, a workload. A node holds the state that has to change together with no delay. At first that makes a host one node and a switch one node.

A link is two edges. It has no node and no events of its own, and the port model at the receiving end applies its loss and its failures.

The time a switch takes inside, from the last bit of a frame to its place in a queue, is added to the delay of every edge into the switch. It then costs no event. It also lengthens the minimum delay of those edges, from the 10 ns of a rack cable to 260 ns for a switch that takes 250 ns ([Tomahawk Ultra](https://www.broadcom.com/products/ethernet-connectivity/switching/strataxgs/bcm78920-series), by Broadcom's figure), and that delay is what lets a parallel executor run a switch ahead of its neighbours. What this simplifies: a switch's queues see a frame only at the end of that time.

The table lists mechanisms from the two documents and the model each belongs to. None needs anything from the kernel beyond messages and timers.

| Mechanism | Source | Model |
| --- | --- | --- |
| A path chosen for each packet by an entropy value | MRC paper; UE 1.1 §3.6.16 | transport, switch |
| Static source routes with SRv6 | MRC paper | switch |
| ECN marked when a packet leaves the queue | UE 1.1 §3.6.4.1 | port |
| A packet cut to its headers where it would be dropped | UE 1.1 §4.1 | port |
| Link layer retry and credit-based flow control | UE 1.1 §5.1, §5.2 | port |
| Frames on 8-byte boundaries, with fewer idle bytes | UE 1.1 §5.5 | port |
| Congestion signals in a link-layer tag | UE 1.1 §4.2 | port, transport |
| NSCC and RCCC congestion control | UE 1.1 §3.6.13, §3.6.14 | transport |
| Collectives computed in switches | UE 1.1 §2.4 | switch |

Link layer retry shows why the kernel has no notion of a frame. Its acknowledgements and the credits of flow control are 8-byte control ordered sets sent between frames (UE 1.1 §6.2). They are not frames. The bytes a frame takes on the wire depend on where the frame before it ended, so a minimum frame takes 80 or 88 bytes (§5.5). A kernel that counted frames or wire bytes would have needed a change for each. Here a frame and an ordered set are both messages on an edge, and the port models at the two ends give them meaning.

### Events per hop

A frame that finds its output port idle costs one event per hop, its arrival. The handler works out when the frame will have left and sends it. A frame that has to wait costs a second event, a timer at the moment the port is free. The second event is needed because ECN is marked from the state of the queue when the packet leaves, and that state is not known when the packet arrives.

### Purity

Rust's types cannot enforce principle 5, so rules on model code support it. Model code uses integers for time and bytes, and a message has to be hashable, which a float is not. Randomness comes only from streams derived from the seed, the node and a stated purpose. Lints forbid the wall clock, the environment, hash maps with random iteration order, and thread-local state.

The programmable congestion management of UE 1.1 has the same shape as a handler (§3.6.18). An algorithm runs on signal values that stay fixed while it runs. An implementation must offer integer types, and floating point is optional.

### Hashes and random numbers

margay hashes for three purposes and has one algorithm for each. `benches/mixers.rs` is the measurement behind each choice, and it checks the two published hashes it compares against outputs of their C code.

- A path among equals. A switch hashes both addresses of a frame and its entropy with [RapidhashNano](https://github.com/Nicoshev/rapidhash), seeded with a salt of the switch, and the high bits of the hash name the path. On keys as a switch sees them it takes 2.9 ns where two rounds of the SplitMix64 mixer take 6.6 and XXH3-64 takes 4.5. The three spread frames over 2 to 128 paths, keep two switches in a row independent, and change output bits for input bits equally well. A single multiplication fails the last two. In a run the difference in time does not show.
- The checksum of a run, [below](#the-checksum), with the same hash: 9 ns for an event of ten words where a SplitMix64 step for each word takes 37.
- Random numbers. A stream is SplitMix64 from a start that is a function of seed, node and purpose. A counter folded by one multiplication, as wyrand does, takes 0.9 ns a number where SplitMix64 takes 1.1. No run draws often enough for that to show, and SplitMix64 gives each value once in its period, so it stays. All streams walk one cycle of 2^64 numbers from different starts. Two of s streams that draw n numbers each overlap with a chance of about s²n/2^64, which is 5 in 10,000 for 10,000 streams of 10^8 numbers. A study far beyond that needs streams of different strides.

Nothing in margay today needs a hash that holds against someone who chooses its input. What does will use BLAKE3 with all 256 bits. The first such use is the identity of a run that a result publishes for others to check: the BLAKE3 of the files that describe the run, taken once, and not the checksum.

Maps in model code are B-trees. A hash map of the standard library is fast enough, but its order differs from run to run, and a lint keeps it out.

### Approximation

A model may approximate: a fluid queue, a host that works in flows, a region whose steady state is skipped as in Wormhole (NSDI '26). The kernel runs such a model exactly as it runs any other. Its error is measured against the packet-level model on the same inputs and reported with every result that used it.

### Faults

A fault schedule is a list of input events: which node, at what time, what happens. The faults reported in the MRC paper are of this kind: 20% loss on one path, 0.1% and 1% random loss at every NIC, a switch that stops forwarding during a job. Random loss draws from the seed, so a run with faults repeats like any other.

A link that goes down is such an event at the port that sends on it. The event says until when, and whether the port holds the frames it is given meanwhile or drops them. The frame on the wire goes on. A later event may lengthen the time, shorten it or end it at once. The port keeps one time, the moment it may next send, and that time covers both the frame on the wire and the link, so a port whose link never goes down does the work it did before on the path of a frame that is sent at once. `tests/port.rs` gives a port 200 random schedules of frames and of such events and compares every departure and every drop with arithmetic that reads the whole schedule ahead.

### Optical circuit switches

An optical circuit switch steers light and does nothing else. It reads no header and stores nothing, and it joins each of its ports to at most one other at a time.

The model rests on three statements that follow from what the device is.

- The state of the switch is a matching of its ports. A frame that comes in on a port goes out on that port's partner at once, and the far end hears it after both fibers. The switch has no queue, so every queue is at an end.
- A circuit that changes is dark for a time. A frame is lost if any part of it crosses the switch while its circuit is dark, and the time that counts is the frame's time at the switch, which is not its time at the sender.
- Nothing knows the demand elsewhere without a message, and a message takes the time of its cable. A controller is a node with cables of its own.

In the kernel such a switch is a node and its fibers are edges. The matching is state of the node, and a change of circuits is an event the node handles. The kernel is as it was. Edges stay as they were made, so the parts and the windows of the parallel executor stay too, and a run in which circuits change has one checksum on every executor.

A frame reaches the switch as one event, at its last bit. The switch knows the frame's length and the rate of the line it came on, so it knows when its first bit came. The frame passes if its circuit was lit from the first bit to the last, and is lost otherwise, with a record in the trace. A new circuit is lit once the switch has moved the light and the receiver at the far end has locked. A command to join two ports that are joined changes nothing.

What a change costs is not one number. Three intervals go by the name of reconfiguration time: the gap at one endpoint between the last valid payload on the old circuit and the first on the new, the time from the decision to that first payload, and the time until an operator has full capacity back. Published values differ by many orders of magnitude, because they measure different intervals on different hardware: about 10 µs for the switches [Opera](https://www.usenix.org/conference/nsdi20/presentation/mellette) assumes, and on the order of an hour for a change of Jupiter's topology, which is made in stages with links drained and tested. In the model each step is a parameter of the thing that spends the time, steps may overlap, and the three intervals are outputs of a run.

The table lists the steps of a change, what spends the time of each, and what the model has for it.

| Step | What spends the time | In the model |
| --- | --- | --- |
| Deciding | a controller | nothing: changes are a schedule given before the run |
| The command | the cable from the controller | nothing, for the same reason |
| Moving the light | the switch | a time of the switch for which a new circuit is dark |
| Locking | the receiver at each end | a time of each fiber, added to the dark time of a circuit that ends there |
| Bringing the link up | the interface at each end | a port told that its link is down until a time, which holds or drops what it is given meanwhile |
| Draining, and putting routes back | switches and the controller | nothing: routes are those of the circuits joined before the run |

Most of these values are what today's products do and not what physics requires, so each is a preset named for its source, as every such number is.

The limits, the one that rules out most first:

1. Routes do not change during a run. After a change a switch still sends a frame to the port its first route named, and the light takes the frame wherever that port now leads. This rules out every design in which paths follow the circuits, Opera and RotorNet among them. It is a limit of what is written. Switches will take routes by message, which failures and the paths of MRC need as well.
2. No node is a controller, so a schedule cannot depend on what the run does. A controller is the part of a network a study of circuits changes, as a transport is the part a study of congestion changes, and it gets a trait of its own.
3. A port does not see its light go. Whoever writes the schedule of the circuits writes the schedule of the links.
4. A host cannot hang off a circuit switch.
5. A frame through a circuit switch is heard at its last bit, so a switch behind it that cuts through hears the frame one frame time late.
6. A circuit switch is one node. That adds an event to every frame through it, and the switch cannot be divided between threads. If measurement shows this to matter, each port becomes a node on its own fiber.

The model is done when six tests hold, each against arithmetic. Five hold, in `tests/circuit.rs`, on every executor:

- A circuit that is asked for more than it carries, lit for T and dark for d in turn, passes T/(T + d) of the frames sent into it. That holds when T and d are whole numbers of frame times and frames begin as the circuit is lit: 9,000 of 10,000 frames pass a circuit that is dark for 100 frame times in every 1,000. In general a lit time passes the frames that fit in it whole, which is fewer: a lit time of one and a half frames in every two passes one frame in two.
- A transfer of S bytes at rate R is k times as slow on the fixed network. With one change whose gap is (k - 1)S/R, its last frame reaches the receiver when the last frame of the transfer without the change does, once the fixed delays of the two paths are taken off. The test holds the frames at the port during the gap, and a gap one frame time longer ends one frame time later.
- With changes off, a run gives the trace of the same network with fixed cables.
- Once the change of a circuit whose gap outlasts the run has begun, no frame crosses the switch on it. Frames that crossed before still arrive.
- At the end of a run the frames hosts sent are those delivered, dropped at a port and lost at the circuit switch. Every test of the file checks this but the comparison with cables, whose two traces are equal.

The sixth does not hold yet: with no gap and no control delay, a run gives what a switch with queues at its inputs gives under the same matchings. It needs hosts that keep a queue for each destination.

A study of circuits reports its result over the gap, from nanoseconds to seconds, at two line rates or more, because a design that is worth having at one gap is often worth nothing a hundred times away.

### Presets

A number in a model comes from somewhere: a paper, a kernel, a standard, the page of a chip. `model::presets` has one module for each such source, and a result names the presets it ran with.

A source has one name everywhere. It is the name its authors gave it, with its year for a paper and its release for software or a standard, in lower case with hyphens: `dctcp-2010` is the DCTCP paper, `linux-6.18` a kernel, `ns-3.49` a simulator, `csg-htsim-841d9e7` a simulator at a commit. A paper whose subject has no name goes by its first author: `mathis-1997`. Its module is that name with underscores, `presets::linux_6_18`. An example that reproduces a paper has the name too, `examples/dctcp_2010.rs`, and so does the directory of programs for other simulators, `reproductions/dctcp-2010`.

Beside each module is a file of the same name, `linux-6.18.md`. It lists every number the module holds and where in the source it stands. A number the source does not give is margay's choice, and the file says so. The file is the module's documentation, so a module does not build without it. A test checks that each file starts with its name and links to its source, and that no name comes twice.

What differs between sources is a field and not a mode. DCTCP has four: its gain, the share of marks a sender starts from, how a window shrinks, and the least window it keeps. `dctcp-2010` and `linux-6.18` differ in three of them. TCP below it has two more that sources differ in: how a window grows above its threshold, and how many segments one acknowledgement counts for. Linux and ns-3.49 agree on these but for one bit, whether the count toward the next segment starts again at a cut. A preset with one field changed is a configuration without a name, and a result that uses one says which field.

A configuration of a user's own takes the same form: a module, a `Source` with a link, and a file beside it.

## How each guarantee is established

Proved means a machine-checked proof about the Rust code that runs. Checked means the program tests the property during the run and stops if it fails. Measured means compared with something outside margay, with the difference reported. Assumed means taken on trust and listed. Tests are evidence for an assumption and leave its basis unchanged.

The table gives the basis of each property the design relies on.

| Property | Basis |
| --- | --- |
| A send respects its edge's minimum delay and order, and time does not overflow | checked on every send |
| Input is well formed | checked before the first event |
| The sequential executor delivers each node's events once, in order | assumed until proved |
| The parallel executor delivers the same sequences as the sequential one, and the same trace | assumed until proved; the tests compare the checksums and the traces of both executors on every scenario they run |
| Handlers are pure | assumed; the lints and the checksum are evidence |
| A model follows its specification | measured against the specification's text and a second implementation |
| A model matches hardware | measured against published testbed results |
| Code behind the C binding repeats and keeps to the binding's contract | assumed |

### Proofs

Proofs are written in [Verus](https://github.com/verus-lang/verus), at a pinned version, on the Rust code that runs. Nothing is proved today. Proofs start when the first models and the C binding have stopped changing the kernel's interface, because proof is the expensive part: the case studies in the [Verus paper](https://doi.org/10.1145/3694715.3695952) have 31,000 lines of proof for 6,100 lines of code. Principle 4 bounds that cost. The kernel's proof mentions no protocol, so it is written once and no model can break it.

The proofs planned, in order:

1. The event queue returns the least event and loses none.
2. The sequential executor delivers each node's events once, in order, and no message arrives before it was sent.
3. The parallel executor delivers the same sequences.
4. Every frame a port accepts is sent, dropped with a reason, or still held. This is a property of the port model.

We found no machine-checked proof of a parallel simulation kernel in two searches, so the third may not succeed. If it does not, its basis stays checked.

### The checksum

A run can compute a checksum over the events each node receives: their times, their sources and their messages. Each node has a chain of 64 bits. An event makes the chain the hash of the event's words with the chain as seed, and the checksum of the run is the hash of the chains in order of node. Equal checksums from two executors mean equal sequences, unless 64 bits collide by chance.

That is what the checksum is for: it catches an executor, a build or a machine that delivers something else. It is not an identity of a run. Whoever chooses the events can make two runs agree, and the words hashed are those Rust writes for a message, which another compiler may write differently. The checksum costs time on every event, so a run may leave it out, and its output then says so.

### Measurement

A proof shows that code follows its model. It cannot show that the model matches a network, so models are measured.

For UET the first reference is the text of UE 1.1. The second is [uet-htsim](https://github.com/ultraethernet/uet-htsim), the consortium's fork of htsim, whose README says it may differ from the specification. The consortium's [reference provider](https://github.com/ultraethernet/uet-ref-prov) also has NSCC code. Its README calls that code partial and based on version 0.6 of the specification, so it is not used.

For hardware, the MRC paper gives testbed results for the loss experiments above. We have not yet checked that it gives every parameter a reproduction needs.

## Interfaces

### Input

A program gives the nodes, the edges and the input events, and each is checked when it is given. The check establishes what the kernel requires: every edge joins two nodes that exist, every minimum delay is at least 1 ps, every input event names a node. Once the kernel is proved, these are the preconditions of its proof, so no input reaches the kernel on trust. A file format for inputs is not decided.

### C binding

The kernel and the models are Rust only. C and C++ are allowed in bindings that let an existing program use margay, and nowhere else.

The first such program is [ASTRA-sim](https://github.com/astra-sim/astra-sim). It turns a [Chakra](https://github.com/mlcommons/chakra) trace of a training workload into messages between hosts and leaves their delivery to a network backend. Its backend interface has four main operations: send a number of bytes from one host to another and call back on delivery, expect a message, call back after a delay, and read the clock. Nothing in it names a packet or a protocol. At commit `4ce9ecf` of September 2026, ASTRA-sim has an analytical backend, an ns-3 backend and an htsim backend, and the htsim backend offers TCP only.

The binding exports those operations from Rust with a C ABI. A C++ class in ASTRA-sim's tree forwards to them, as its htsim frontend does in about 800 lines.

The binding has costs. The foreign code runs as one node on the sequential executor: it can answer a delivery with a new message at once, so by principle 3 no other node can run ahead of it. The kernel also cannot see whether foreign code is pure, so the output of such a run lists repeatability as assumed.

### Trace

Models emit records, and the trace is those records in order of time and node. A run chooses which records to keep. The choice is an input that no handler can read, so it changes what is written and nothing else. The file format is not decided.

## Cost

The table shows the core time for two workloads on 100,000 endpoints at 800 Gb/s, with 4 KiB packets and four links per path, at three costs per packet-hop. Acknowledgements are not counted.

| Cost per packet-hop | One simulated second at full rate, 9.8 × 10¹² packet-hops | One transfer of 1 GB per endpoint, 9.8 × 10¹⁰ packet-hops |
| --- | --- | --- |
| 10 ns | 27 core-hours | 16 core-minutes |
| 100 ns | 270 core-hours | 2.7 core-hours |
| 1 µs | 2,700 core-hours | 27 core-hours |

Each factor of ten moves a study between minutes, hours and days, which is why cost per packet-hop is the number margay reports. On a small cloud machine with two cores a frame through the first models costs 110 to 341 ns per packet-hop on the sequential executor, more as the network grows, and 64 to 110 ns on the parallel one with two threads ([performance.md](performance.md)). Three comparisons with other simulators are made, each on one scenario and one machine, and [reproductions.md](reproductions.md) has the scenarios with the results. On NDP in a fat tree of 432 hosts margay takes a seventh to a quarter of htsim's time. On DCTCP through one link it takes a 56th to a 45th of ns-3's. On hundreds of TCP flows through one buffer it takes a fifth to a third of ns-2's. htsim is a baseline because the Ultra Ethernet Consortium develops its congestion control on it.

## Not decided

- How a buffer shared between the ports of a switch is modelled. Each queue has its own limit today.
- Whether parts should be coarser than racks when a window holds few events of each, and whether threads should get the parts that exchange the most events.
- The formats of the input files and the trace.
- Whether margay reads Chakra traces itself. That would remove the costs of the binding and repeat work ASTRA-sim has done. It waits until a run through the binding is too slow to be useful.
