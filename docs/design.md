# Design

margay is built in layers. A small kernel delivers events in order and knows nothing about networks. Links, switches, hosts and transports are models on top of it, and presets hold their parameters. This page describes each layer and the reasons behind it. [usage.md](usage.md) shows how to write a study, [proof.md](proof.md) says what is proved, and [limits.md](limits.md) says what the models leave out.

## Goals

margay targets the fabrics of AI training clusters as [Ultra Ethernet](https://ultraethernet.org/) 1.1 and [MRC](https://arxiv.org/abs/2605.04333) describe them in 2026. A connection is sprayed over many paths, switches trim packets, and hosts recover from loss. Optical circuit switches, which [Jupiter](https://storage.googleapis.com/gweb-research2023-media/pubtools/6752.pdf) uses in place of a spine, have the same priority. The size to plan for is 100,000 endpoints at 800 Gb/s. This leads to 4 decisions.

1. Every packet is simulated on every link, and nothing below a packet. An approximation has to report its error against that ([acceleration.md](acceleration.md)).
2. A run is a function of its inputs: topology, models, parameters, traffic, failures and one seed. The number of threads does not change the result.
3. Protocols never enter the kernel. A new transport or a new switch feature is a model.
4. The cost that counts is the time per packet-hop, one packet transmitted on one link ([performance.md](performance.md)).

## Kernel

The state of a simulation is divided into nodes: hosts, switches and optical circuit switches. Directed edges connect them. An edge has a minimum delay of at least 1 ps and delivers messages in the order they were sent.

The kernel does not call a node once per event. It visits the node, and hands over all messages and inputs that can still reach it up to some time. The node does everything that is due up to that time, in the order that suits it, and says when it next has something to do. While it does so it can change its own state, send messages and write trace records, and nothing else. One rule keeps the outcome independent of the visits: 2 visits in a row must do what a single one does that goes as far.

A visit is the unit of work because of what a CPU is good at. A switch at 800 Gb/s gets hundreds of packets in the time that light takes to its neighbors. With all of them at hand, it can serve one output port after the other while the state of that port is in a register or in the L1 cache, put 18 packets per port in order where a global queue sorts thousands of events, and skip work that cannot matter. Up to 32 are put in order by a sorting network ([Batcher](https://doi.org/10.1145/1468075.1468121), 1968), which compares the same pairs whatever their times are, so the CPU has no branch to predict. With one event per call it can do none of this.

A node that does not need that freedom can be a `Handler`. This trait has a method for a message, one for a timer and one for an input, each for one event, and the kernel turns a handler into a node. Optical circuit switches are written this way.

Simulated time is a count of picoseconds in 63 bits, enough for 106 days. At every Ethernet speed from 1 Gb/s to 1.6 Tb/s a byte takes a whole number of picoseconds, so serialization delays are exact. At 3.2 Tb/s it takes 2.5 ps, and a packet with an odd number of bytes is sent half a picosecond too fast.

Events of one time at one node have an order that depends only on what was sent, never on which thread was faster. Since every delay is at least 1 ps, 2 runs that agree before time t also agree at t, and so they agree throughout. Inputs come first, then messages, then ends of transmissions, and timers last.

This order matters because such ties are common. Behind a full queue every departure brings an ACK and every ACK a new packet, so the packets of all hosts keep the beat of that port ([Floyd and Jacobson](https://doi.org/10.1145/122419.122421), 1991).

- A packet that arrives in the moment in which another has left still finds that one in the queue. In a switch a packet needs some time from the buffer to the wire, so the other leaves a little after the arrival. With the opposite order a host that sends at line rate would take every place that gets free, and packets that arrive 1 µs later would all be dropped. If nothing waits, the packet is sent at once and needs no room.
- Of 2 packets from different edges, the first is drawn anew for every time, from the time, the edge, the node and the seed. Either order is right for a single tie, since no clock and no cable is exact to the picosecond. A pattern over many ties is not: if the lower edge went first each time, one host would never lose a packet and another nearly all of its own. For example, 2 hosts of a rack each send 60 MB with CUBIC to a third. In ns-3.39 the flows complete after 99.0 and 100.4 ms, and in margay after 99.0 and 100.5 ms. With the lower edge first it would be 64 and 109 ms.

### Messages

A message has 2 parts. What a switch reads of a packet (addresses, size, class, ECN) is 20 bytes. With its time and its edge that is 32 bytes, half a cache line, and it moves from node to node by copying. If the program of the switches adds a shim, that moves with it, because the next switch reads it. The header of the transport stays in one place, and the message carries a number that says where. A header is read twice, by the 2 hosts, unless a program at a switch asks for it. So a hop touches no memory but that of the switch, and a transport can have a header of any size at no cost to the fabric. Only when a packet goes to a node of another thread are its headers copied, together with those of all packets for that node.

### What a run means

The meaning of a run does not depend on the executor. A node has a history: the inputs and messages that it gets, in order of time, and those of one time in the order above. What it has done by time t follows from its history up to t and from nothing else, and what it sends to another node arrives at least 1 ps later. So there is one outcome. `Sequential` computes it event by event, and that is its definition. Any other way to the same states, messages and records is as good.

`run(until)` settles everything up to and including `until`. Every node is then in its state at that time, `now` is `until`, and an input can only come later. This depends on `until` alone and not on the events that a run happens to have, so what a study may do does not change with the seed. After `run(Time::MAX)` nothing is left, and the time is that of the last event.

Between 2 calls of `run`, a run is plain data. `clone` copies it, and `event` adds an input to the copy, with the same effect as if it had been there from the start. To compare how a fabric reacts to different events, warm it up once, copy the run, and give each copy its own event. A copy taken before an interesting interval can also repeat that interval with a full trace.

How many events and passes a run takes is not part of its meaning. So another executor can handle a train of packets as one, compute a queue by a formula, or skip a stretch of time, as long as it can stop at any `until` in the right state.

What may be left out is for the model to say. A switch program names the events that it handles, and a transport says whether a flow can choose its port. These are constants of a trait. The compiler knows them, so what a model does not use costs nothing. What a part does not say is assumed: a program that names no events gets them all.

What has no meaning is refused as soon as it can be known, which is at one of 3 moments. A share above 1 is known where the study makes the model. A lossless class that no port has a queue for, or a program for a torus on other wiring, is known once the network is built. A flow at a port that its host does not have is known once an application asks for it. What has a meaning is simulated, however bad it is: a queue without room, a network in 2 halves, a window that never opens.

## Parallel execution

`Sequential` keeps all that is pending in one binary heap, and visits a node for one time only. It is the reference for tests, short enough to check by reading, and slow. `Parallel` is the executor to use, on 1 thread or more. It is conservative: no node is visited for a time that a message could still arrive at, so nothing is ever rolled back.

`Parallel` has no global event queue. Messages wait with the node they are for, and the executor goes over the nodes in passes. One pass takes every node one step further in time. Nodes do not run level: each is ahead of the hosts by its reach, the minimum delay from a host to it. So most messages are for the pass that sends them, and the step is as long as the shortest loop, which in most networks is the way from a host to its switch and back. Take a host with 2 m of cable to a switch with a latency of 250 ns. The way to the switch takes 260 ns, the way back 10 ns, and the step is 270 ns. The minimum delay of a link, by which other parallel simulators advance, is 10 ns here. A step is at most 4.3 ms, because a waiting message has 32 bits for its time.

Where hosts take microseconds to act on a packet, the way from a leaf to a spine and back is a shorter loop. But no packet takes it: on the shortest paths of a Clos, a packet that has come down does not go up again. So a node can have parts, which are visited at different times, and `Network` divides a switch into its uplinks and its other ports where this makes the step longer. A packet that stays in its rack is passed on from the first part to the second. An input can be for one part or for all of them. In pFabric's network, with 200 ns of cable and 2.5 µs in each host, the step is 5.4 µs this way. With whole switches it would be 0.4 µs. [Dally and Seitz](https://doi.org/10.1109/TC.1987.1676939) (1987) look for loops of channels in the same way, to find deadlocks. A switch stays whole if its ports share a buffer, if its program does more than read and write packets at egress, or if a circuit switch is at the end of a link.

Nodes with nothing to do are not visited, and passes without any visit are skipped. Each node has room for the messages of the next 8 passes, and of up to 64 once it gets many that are further ahead. The rest, such as packets on a very long or slow link, waits in a hierarchical timing wheel ([Varghese and Lauck](https://doi.org/10.1145/37499.37504), 1987). Its cost does not grow with the number of entries.

The bound on each node comes from distances in the graph, as in [Lubachevsky](https://doi.org/10.1145/63238.63247) (1989) and Ayani (1989). [proof.md](proof.md#the-argument) has the argument. Optimistic execution would remove the need for lookahead, but every model would have to save and restore its state.

### The order of a pass

A message costs little if it is read while it is still in the cache. So a pass goes from a node straight to those that it sends to: in a leaf-spine network it visits a leaf, then the hosts of that leaf, and so on for all leaves, and then the spines. It begins with the leaves because then only they have messages to keep for the next pass. With the hosts first, the hosts would have some as well. A visit writes what it sends to the memory that was read last.

### Threads

A thread owns whole racks, or whole pods if there are enough of them, and a share of the spines. Racks next to each other go to different threads, because a job often runs on such, and one thread would have to do most of the work. What a thread sends to a node of another thread it keeps in a list of its own, and hands over the whole list when that node is due. So no thread writes to memory that another one uses, and lists change hands only where threads meet. In a leaf-spine network that is twice in a pass, before the racks and before the spines, or once if the way to a spine and back takes at least 2 steps.

## Models

### Interfaces

Each layer sees the one below it through one interface, so every application runs over every transport.

| Layer | Interface | What it can do | What margay has |
| --- | --- | --- | --- |
| Application | `Host` | start a flow, send a message to any host or switch, command an optical circuit switch, hear when a link goes down or comes up, set a timer | ring all-reduce, any graph of operations, ASTRA-sim, or none: flows start at given times |
| Transport | `Nic` | send a packet on a port, learn when one has left, set a timer, look up addresses and path counts | Ultra Ethernet, RoCEv2, TCP, MPTCP, NDP, Homa, SIRD, ExpressPass, pHost, Fastpass, dcPIM, RotorLB, NegotiaToR, Shoal, open loop, or 2 of them together |
| Switch program | `Asic` | forward, change, copy, hold or drop a packet, set the threshold of its queue, read queue lengths, pause a queue of its own or a class at the far end of a port, change its routes, send a message to any host or switch, command an optical circuit switch, send a host a packet, set a timer | CONGA, LetFlow, DRILL, ConWeave, CSIG, Bolt, BFC, InfiniFlow, LinkGuardian, dimension order on a torus, circuit schedules, demand-aware circuits |
| Traffic manager | `Queues` | set the threshold of the queue that a packet goes into, change the packet, read queue lengths, pause a class at the far end of a port, set a timer | ABM, SONiC's buffer model, Reverie, INT |

Congestion control has an interface of its own in 3 transports. TCP algorithms implement `tcp::CongestionControl`. A loss-based algorithm says how the window grows on an ACK and what ssthresh is after a loss. A model-based one such as BBR gets a delivery rate sample with every ACK and sets the window and the pacing rate. The sender handles loss detection, retransmission, pacing and ECN. MPTCP runs one such sender and receiver per subflow, each behind a `Nic` of its own, and tells the algorithm the windows and RTTs of all subflows. RoCEv2 algorithms implement `roce::CongestionControl`, over go-back-N or over the selective retransmission of IRN.

Algorithms for Ultra Ethernet implement `uet::CongestionControl`, and NSCC is one of them. An algorithm sets the window of a connection for all its paths together. ACKs and NACKs tell it how much has arrived, which packet was marked or trimmed, its path and its RTT, and what switches wrote into it. The transport sprays, finds losses and sends again under any algorithm. RCCC, the credit of receivers, is a part of the transport and limits a sender in addition.

### Hosts

A host is one node with an address for each port. Its ports can be in one network, in the planes of a multi-plane network, or in networks of their own, such as one for storage and one for training. A transport asks for the address of another host in the network of one of its ports, so a port number means nothing at another host. Ultra Ethernet, RoCEv2, MPTCP, NegotiaToR and the open loop use all ports. The other transports know one, and `PerPort` gives each port of a host a transport of its own, as NICs side by side have. A flow can name the port that it leaves at.

The application starts flows, and the transport reports when a flow is acknowledged and when an incoming flow is complete.

The scheduler of a port picks the traffic class at hosts too. A transport whose flows are in several classes keeps 1 packet of each class at the port, so a class that is paused or out of credits holds up no other. An application can name the class of a flow.

The path of a packet follows from its entropy value, and with TCP and Ultra Ethernet a `PathSelection` at the host gives each packet its value. The transport tells it what has become of every packet: acknowledged, marked, trimmed or lost, with the RTT. There is one for all connections of a host, so what one of them finds out can serve the others. It can also send probes and messages to other hosts, which take up their bytes on every link like other packets and can get lost. Spraying, PLB, FlowBender and Hermes are written against this interface, and none of them is known to a transport.

The flow ids of a host always increase. A packet that arrives after its flow has completed can thus never be taken for a packet of a newer flow. A sender has 2^32 ids.

### Switches

A switch goes through a visit in one of 4 ways.

- Port by port. If the output ports cannot affect each other, the switch routes all packets, and then does all of one port before the next. A switch whose queues have a buffer each always can. With a shared buffer most visits can: a bound on what the buffer can hold by the end of the visit shows that no threshold is reached, and then the buffer only counts. A program that reads and writes packets at egress takes part in this, since it sees one port at a time. With credits a packet that needs them waits for the next CF_Update that has come in for its port. A packet that leaves frees credits at the port that it came in at, but no port depends on that before the far end has heard of it. So the switch sends its own CF_Updates at the end of the visit, each with the time at which it leaves. A host takes in every packet at once, so the switch before it knows by itself when the credits are back, and hosts send no CF_Updates.
- Some ports together, and the others each by itself. In a lossless fabric under load the bound on the whole buffer says nothing, but few ports can affect each other: those at which a PFC frame may have to be sent or ended, and those with a queue that may reach its dynamic threshold. A bound for each port finds them. The others come first and note what they change in the buffer, and then these few go in order of time, with the notes. In RoCEv2 with PFC on a fat tree at 70% load they get 18% of the packets.
- The program in order, and each port by itself. A program that picks ports or keeps tables gets its packets, messages and timers in order of time. A packet that it sends waits in the list of its port, or leaves at once if the port is idle and the visit has few packets. When the program reads a port, that port first does everything that is due by then. The others do it at the end of the visit, so a program pays for the ports that it reads.
- Everything in order of time. This is the way if a threshold could be reached and the visit has fewer than 4 messages for each port, the buffer could run full, or a program handles packets at ingress. It also is the way for credits with such a program, and for a program that asks to hear when packets leave their queues.

The outcome is the same, and it is the same for a switch in 2 [parts](#parallel-execution). `Sequential` always takes the last way, so every test that runs on both executors compares them. `tests/port_by_port.rs` does this for 400 ports under load and for 900 random networks. A third of these have a switch program that does at random everything that a program may do, and another third a traffic manager that does the same. It compares every loss, record, counter and queue.

A packet takes no event of its own at a switch, and most never enter a queue. For each output port, the switch computes when every packet of the visit leaves, and sends it from the list in which it came. Only what is still there at the end of the visit goes into a queue, because priorities and marking at dequeue depend on what arrives later.

If each queue of a port has room for all that is there and all that comes in the visit together, no packet can be trimmed or dropped. A packet then begins when it arrives or when the one before it has left, whichever is later, and only the order between classes is left to decide. If the bytes are also no more than the lowest marking threshold, the switch does not compute a queue length at all.

Switch latency is added to the delay of the incoming edge. It costs nothing and increases the step. The queues see a packet only at the end of that latency.

Queues have a traffic class each. Classes are served by strict priority or deficit round robin, and a token bucket can limit the rate of a class. A queue can mark (at enqueue as in DCTCP or at dequeue as in Ultra Ethernet), trim, or order packets by rank as in pFabric. The queues of a switch can share a buffer, with dynamic thresholds or with those that a traffic manager sets for each packet, as ABM does. A class can be lossless with PFC or credit-based flow control. A program can go further: BFC gives each flow a class of its own at every hop and pauses that class alone, and InfiniFlow has thousands of queues per port, which it keeps itself.

Every switch has a table of next hops to each switch with hosts. It starts with the shortest paths, and `Multipath` says how a packet picks among them. `Network::routes` computes the tables for a network that has lost a link or a switch, or has other circuits. `Network::reroute` puts one into effect at a time, so a study decides when each switch learns of a change. Until all have, packets can loop or be lost, as in a real network. A program can hold several tables and change from one to the other at any event. A port that is listed twice among the next hops gets 2 shares of the flows, as in WCMP.

A switch chip has a traffic manager behind its ingress pipeline, and so has a switch in margay. The program picks the port of a packet, and the traffic manager gets the packet on its way into a queue there. All packets go that way, also those that the program kept for a while and those that it made. So a traffic manager works behind any program, and what it counts is complete.

A switch program handles events, as in [event-driven packet processing](https://doi.org/10.1145/3365609.3365848) (Ibanez et al., 2019). What P4 has a word for has that name here too.

| Event | When | What it can do |
| --- | --- | --- |
| `ingress` | a packet has come in | everything in the table [above](#interfaces) |
| `egress` | a packet starts on the wire | read the time, the queue length and the bytes that the port has sent, which INT calls metadata of the hop, keep registers per port, and change the packet and its header |
| `dequeued`, `port_idle` | a packet has left its queue, a port has sent everything | the same as at ingress |
| `link_changed` | a link has gone down or come up | the same as at ingress |

What `egress` makes of a packet goes on the wire. The queue counts the packet as it came in, until its last bit has left. A program names these in `EVENTS`, and a switch does not call the others. Messages, timers and inputs are events too, and every program can handle them. All switches run the same program with a state each, unless `Network::switch_program` gives one of them its own.

A switch program passes on what it knows in 5 ways: in a shim that the next switches read (CONGA), in a signal that the receiver reflects to the sender of any transport (CSIG), in the header of a specific transport (INT for HPCC), in a packet of its own to the sender (Bolt), or in a message to a switch or a host.

A message is a packet with contents that the study defines. It has a size and a class, waits in the same queues as all others, and can be lost. One for a port goes to the device at the far end of the link. One for a device takes a shortest path, and the switches on the way do not see it as theirs. A command to an optical circuit switch travels the same way, up to the switch port that the circuit switch is managed from. So a controller can be the application of a host, and what it knows is as old as the packets that told it.

### Optical circuit switches

An optical circuit switch has no buffer and reads no headers. Its state is a matching of its ports, which lead to switches or to hosts. A packet that enters a port leaves at that port's peer at once, and is lost if any part of it arrives while the circuit is dark. A new circuit is dark for the reconfiguration delay and then until the receivers have locked. Published reconfiguration delays range from 10 µs in Opera to about an hour in Jupiter because they measure different steps, so each step has a parameter of its own.

| Step | Parameter |
| --- | --- |
| Decide on a matching | the controller's decision time in `DemandAware`. 0 for a schedule |
| Send it to the switch | the way of a packet to the link of `Network::management_link` |
| Reconfigure | the reconfiguration delay of the switch |
| Lock the receivers, and bring the link up | the lock time of each fiber. With `Network::detect_loss_of_signal` a port sends nothing until then |
| Drain and reroute | the drain time in `DemandAware`, or the guard time of a schedule |

A host on a circuit switch has a circuit from NIC to NIC, as in [MixNet](https://arxiv.org/abs/2501.03905) and [Opus](https://arxiv.org/abs/2602.12521). No switch looks at its packets, and what comes to the wrong host is lost. It can have several fibers there, each with a NIC of its own, and takes what is for it at any of them. Its application hears in `link_changed` when the circuit goes dark and when it is up, if loss of signal is detected. It can ask a controller for a circuit over another port and start its flow once that is there.

Circuits follow a schedule or demand. With a schedule, `Network::routing_schedule` computes the routes of every time slice, and the program `ScheduledRouting` forwards by them, as in Opera and RotorNet. The program `Ucmp` also plans in time: a packet may wait at a ToR for a later circuit, and the more bytes its flow has sent, the longer it waits to save hops. Bulk flows can instead wait at their hosts for a direct circuit: the transport `RotorLb` knows the schedule from `Network::circuit_schedule`, and fills what is left of a circuit with packets that the rack at its other end stores and delivers later. In Shoal the circuits of a rack change after every cell of 64 bytes. Its nodes know whose turn it is and nothing ever waits between them, so a cut-through switch stands for the circuits. On demand, the program `DemandAware` keeps a virtual output queue per rack at each ToR, and a controller computes the matching from the queue lengths, as in Helios and c-Through. It tells every ToR its new circuit, and tells it again if the next report of that ToR shows that it has missed it. A ToR can also tell its hosts about circuits, with ECN echo as in reTCP or with a message as in TDTCP. In NegotiaToR no controller is needed. Every uplink has a tunable laser, and the ToRs request and grant their uplinks in short slots over the same circuits. There a host stands for a ToR with its servers, and the transport `Negotiator` decides when and to whom each uplink sends.

`tests/circuit.rs`, `tests/demand.rs` and `tests/ucmp.rs` check these models against arithmetic. For example, a circuit that is lit for T and dark for d in turn passes T/(T + d) of the offered packets if both are whole numbers of packet times. In 20 random scenarios with 36 flows between racks each, every flow completes at the same picosecond as in a separate model of an input-queued switch.

### Clocks

Every node reads the time of the run, so all clocks agree. `Clocked::new(clock, program)` gives a switch program, a transport or an application a clock of its own, which is ahead or behind and gains or loses time. What runs there reads that clock, and its timers go by it. The trace keeps the time of the run. Without `Clocked` this costs nothing.

This matters where circuits change by a timetable. A ToR that is ahead sends before there is light, and one that is behind sends after it. `Network::clock_error` says how far the clocks can be off, and the schedules that margay computes then leave that time of every circuit unused at both ends. In `tests/clock.rs` a circuit has light for 90 µs and the clock of a ToR is off by 1 µs. It loses 9 or 10 packets of 899 per slot, and none with a schedule that allows for 1 µs, which has room for 879.

### Failures

Failures are input events with a time. What a failure does to packets and what a port knows of it are different inputs, so that a study can have one without the other.

`Input::LinkCut` cuts a link, in both directions. A packet gets through if the link is whole from the moment its first bit leaves the port until its last bit has left. A port passes a packet on long before its last bit leaves, so the end that receives it decides whether a cut hit it. It looks for a cut only until the last packet that can have been on the link has arrived. At any other time this costs one comparison per visit. What a port puts on a link that is cut is lost at once. Cuts can overlap, as when a switch fails at the end of a link that is already cut.

`Input::LinkDown` tells a port that its link is down. It sends nothing and holds or drops its packets, and the host or the program hears of it. The packet on the wire is not affected. `Network::link_down` gives the ports at both ends both inputs, the second one `detection_time` later.

`Input::TxLoss` and `Input::SwitchLoss` are gray failures, which nobody is told of. The first loses packets that a port has sent, and the second loses packets in a switch before they come to the queues of a port. `Match` says which packets it can hit, by the switches of source and destination, by class, or as a share of all pairs of hosts or of all flows. A share always means the same pairs, as with a broken entry of a forwarding table. Of these `LossModel` picks some or all. A fault draws from a stream of its own, so the rest of a run draws the same numbers with it and without.

PFC pauses and credits get through in all of these cases, because a real port repeats them until they do. A port with a failure goes the slower of its [ways](#switches), and is back on the fast ones once it is over.

`Network::link_speed` lets a link go on at a lower speed, as one does that has lost some of its lanes. A packet on the wire goes on as it began, and the next one leaves at the new speed. The lookahead of a run depends on the speed that a link is made with, so a link cannot become faster than that.

## Randomness and hashing

All randomness comes from SplitMix64 streams, each derived from the seed, the node and a purpose. The probability that 2 of 10,000 streams overlap after 10^8 numbers each is about 0.05%.

ECMP hashes both addresses and the entropy value of a packet with [RapidhashNano](https://github.com/Nicoshev/rapidhash) and a salt per switch. The same hash gives a run its checksum: a chain over the inputs and messages of each node, combined over all nodes. Timers and records are not part of it. Tests use it to compare executors and machines. It detects accidental differences, not deliberate ones. On short keys RapidhashNano is as fast as XXH3-64, and on an event it is 4x faster than SplitMix64 rounds (`benches/mixers.rs`).

## Presets

Parameters come from papers, standards, kernels and other simulators, and each source is one module of `model::presets`. A preset has the name that its authors gave it plus a year, a release or a commit: `dctcp-2010`, `linux-6.18`, `csg-htsim-841d9e7`. A paper without a system name goes by its first author: `mathis-1997`. A file beside the module lists every value and where it was read, and says which values are margay's choice. Examples and reproductions have the same names.

## Languages

The kernel and all models are Rust without `unsafe`. C and C++ appear only in [bindings](../bindings/README.md) that connect existing programs. The first is ASTRA-sim, which turns traces of training jobs into messages and runs on margay as the application of every host. Its hosts share memory, so such a run uses 1 thread.
