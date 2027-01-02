# Limits

This page lists what margay leaves out, within each section by how much we expect it to change a result. The page of each [reproduction](../reproductions/README.md) lists what is missing from that protocol.

## Hosts

- Host latency is constant and part of the delay of the link to the host. CPU, PCIe and NIC queues that grow with load are not modeled.
- Hosts have no jitter. So senders that hardly change their rate can stay in step at a full queue, which then drops what each of them needs every time, and with go-back-N their flows never end. Floyd and Jacobson (1992) call this a phase effect. In all cases that we found, clocks that drift apart by 1 ppm (`Clocked`) and a random loss of 1 packet in 10,000 together end it, and neither alone ends every one.
- No real application, operating system or driver runs in a simulation.
- An application cannot cancel a flow.
- `OperationGraph::read_goal` refuses a receive from any source or of any tag.
- `RingAllReduce` sends a chunk on as a whole, and the next member always has a buffer for it. NCCL cuts large chunks into slices and sends each slice on by itself.
- Homa, SIRD, Shoal and the open-loop transport are done with a flow when its last packet leaves, so `HostNode::unfinished_flows` does not count a flow of theirs that lost packets.
- RotorLB, NegotiaToR and Shoal count what arrives of a flow. So if a program copies packets on the way, copies count as other packets.

## Switches

- No routing protocol runs. After a failure the routes stay as they are until the study changes them, with `Network::reroute` or in a program. Ultra Ethernet and MRC move away from a failed path at the host. A TCP flow that ECMP maps to a failed link stalls until the link returns or the routes change, or with `protective_reroute` until an RTO moves it to a path that works.
- New routes do not change what hosts know: the number of paths to another host. A message to a switch without hosts keeps to the first routes, unless `Routes::set_next_hops` names others.
- A switch cuts through only from links that are as fast as its fastest port. From a slower link it stores and forwards.
- Switch latency is the same for all packets of a switch.
- A marking threshold has no effect on packets that are not ECN-capable. RED drops them.
- Packets that ConWeave or LinkGuardian holds back to keep the order take no room in the shared buffer of the switch, nor do LinkGuardian's copies.
- ABM manages the buffer of classes without PFC only. The buffer model of SONiC and Reverie have both.
- CONGA, LetFlow, DRILL, BFC and CSIG cannot be used in a network whose applications send messages to each other. `Forwarding` can.
- BFC and the buffer model of SONiC and Reverie need FIFO queues.
- Credit-based flow control: a CF_Update goes into the packet on the wire at any place, and in Ultra Ethernet not into its first 256 bytes, so at 800 Gb/s credits can be back 2.6 ns too early. At 100 Gb/s that is 20 ns, and in the fabric of [InfiniFlow](../reproductions/infiniflow-2026/README.md) with 1,024 hosts it changes the mean FCT by less than 0.1%. Its 8 bytes take their time from a packet that the port sends 1 to 4 RTTs of the link later, and not from the packet that they go through. The throughput is right, but a packet can leave up to 2% of an RTT of its link early. If the link is idle in between, they take nothing.
- With credits a program cannot change the class of a packet at egress. If it makes a packet longer there, the port may send it with fewer credits than it takes, and makes up for them before the next one.
- InfiniFlow: hosts take no part, so each needs a NIC, which is a switch with 2 ports. The credits of a packet that a link loses do not come back.
- BFC, InfiniFlow, LetFlow, CONGA and ConWeave tell flows apart by their entropy values, so they are refused together with source routing, which uses these up on the way.

## Links

- A link can go on at a lower speed during a run, and at its first speed again, but not at a higher one. A fiber to a circuit switch keeps its speed. Transports are not told of it and keep the rates that they are configured with, and so does what a link takes to return credits.
- A switch that cuts through waits for the whole packet from a link that has become slower, even where the packet leaves on a link that is slower still.
- A cut hits packets at the port that sends them. A packet whose last bit has left arrives, wherever on the way the link is cut.
- With cut-through, a packet is out of danger once its head has reached the next switch. If the link is cut after that, a real switch passes on a truncated packet, which the receiver discards.
- Random loss hits packets with equal probability, whatever their length. Bit errors hit long packets more often.
- A failure loses whole packets, or makes a link slower. Faults that delay packets, change them or send them to the wrong port are not modeled.
- A switch that fails keeps what its program remembers, such as flowlets, and its routes. A real one starts without them.
- A link works in both directions from the moment of its repair. What it takes to train is part of the time that it is given to be down.
- A packet costs its bytes plus 8 of preamble and 12 of inter-frame gap. Forward error correction and the alignment of packets to 8 bytes are not modeled.

## Optical circuits

- The program `DemandAware` supports one circuit switch with one fiber per rack, and a circuit only carries traffic between its 2 racks.
- A class cannot be lossless (PFC or CBFC) at a switch with a fiber to a circuit switch, and credits cannot be used if a host has one.
- A circuit switch passes a packet on at its last bit, so a cut-through switch behind it sees the packet 1 serialization delay late.
- A circuit joins 2 fibers of the same speed. Ports that agree on a lower speed when a circuit changes are not modeled. A schedule that joins 2 speeds is refused, and a circuit that a command sets up between them never locks.
- Link layer retry across a circuit recovers only what the sender's fiber loses.

## Clocks

- A clock in `Clocked` has an offset and a drift that stay as they are, and nothing synchronizes it. Optical circuit switches always have the time of the run.
- dcPIM needs clocks that agree. A request and a grant have half a round each to arrive, so the clocks of 2 hosts can differ by half a round less what a control packet takes between them. If they differ by more, the 2 may find no match, and a flow may never end.

## Transports

- Only Ultra Ethernet, RoCEv2, TCP, MPTCP and the open-loop transport let a flow name its traffic class, and only RoCEv2, the open-loop transport and `PerPort` its port. The others refuse such a flow.
- With `PerPort` a transport tells the ports of another host apart only by its own port. So where 2 hosts have several ports in one network, the first of one talks to the first of the other, and so on. On an optical circuit switch it talks to the port that the circuit leads to.
- Ultra Ethernet: all flows from one host to another in one traffic class share a connection (PDC) and go one after the other, so a short flow waits for a long one before it. The standard lets an implementation open a second PDC. RCCC has a constant credit rate, and CSIG measures available bandwidth but not delay or queue length.
- TCP: an application does not hear of a connection that was given up because none of its SYNs was answered. MPTCP has no handshake. The receive window is a constant. HyStart++ (RFC 9406) is not implemented. The CUBIC of Linux has HyStart.
- Only TCP and Ultra Ethernet have a `PathSelection`. The other transports spray their packets or keep one path for a flow, as their papers have it.
- Repathing by TCP: PLB pauses for a fixed time after an RTO, where Linux adds a random one.
- MPTCP: a flow has all its subflows from the start, and each stays on its path. A segment is sent on another subflow only after an RTO, and nothing limits what waits for reassembly at the receiver.
- ExpressPass: credits have to return along the path of the data. With several paths that needs `Multipath::SourceRouting` in a Clos network whose switches are wired alike. Other networks are refused.
- pHost, Fastpass and dcPIM: a lost RTS, request, allocation or ACK is not sent again, as in the simulators of their authors. The arbiter of Fastpass takes no time to compute and picks no paths.
- PIAS: each class has the whole buffer of a port, where the classes would share it.
- RotorLB: hosts know the schedule of the rotor switches, and nothing is sent again.
- UCMP needs rotor switches that turn at the same times. Another choice of path at a ToR takes no time there, and nothing limits how often a packet gets one. The paper recirculates a packet at most 5 times at a ToR.
- NegotiaToR: a host stands for a ToR with all its servers, so the way from a server to its ToR is not modeled. All ToRs have one clock, failed links are not noticed, and nothing is sent again.
- Shoal: a node with nothing to say leaves its slot empty, where the paper has an empty cell. All nodes have one clock, a node that fails is not noticed, and nothing is sent again.
- pFabric: a queue tells flows apart by addresses and entropy value, so it is refused together with source routing, which uses up the entropy value on the way.

## Scale

- A network has at most 65,535 switches with 65,535 ports each, or 32,768 ports with credit-based flow control. A packet has at most 65,535 bytes and a TTL of at most 127, and there are 32 classes. A host has at most 16 ports with Ultra Ethernet and 64 with the open-loop transport.
- The largest network we have run is a fat tree with 101,306 hosts and 6,845 switches, with Ultra Ethernet and 1 flow per host. The other transports have run with up to 1,024 hosts.
- Receivers remember completed flows so that they can answer late retransmissions. RoCEv2, TCP and MPTCP keep 34 to 41 bytes for each. The others do so only if something of the flow was sent again, or if a program copies packets.
- If switches share a buffer, use PFC, get new routes or run a program with more than `egress`, a step of the executor is at most as long as the way from one switch to the next and back. A run is slower where that is much shorter than the way from a host to its switch and back.
