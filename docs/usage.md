# Usage

This page shows how to build a network, give it traffic, run it, and add a protocol of your own. The [example in the README](../README.md#example) is a complete program. Every snippet below continues from it. [docs.rs](https://docs.rs/margay) has the reference of every type.

## Networks

A `Network` is a list of switches, hosts and links. `LeafSpine`, `FatTree` and `Torus` describe the common topologies, and their `build` adds one to a network. `LeafSpine` can have several planes, with a port of every host on each. On a torus the program `DimensionOrder` takes a packet around the rings of one dimension after the other, with 2 virtual channels against deadlock. `Topology::read` reads the topology files of HPCC's ns-3 and of ASTRA-sim. For anything else, add the parts one by one:

```rust
let tor = network.switch(Duration::from_ns(250));
let spine = network.switch(Duration::from_ns(250));
network.link(tor, spine, ethernet(800, cable(50)), &queues)?;
let host = network.host(tor, ethernet(800, cable(2)), (&queues, &queues), transport, ())?;
```

A host can have more ports, in the same network or in another, and a fiber to an optical circuit switch:

```rust
let nic = network.unattached_host(transport, ());
network.attach(nic, tor, ethernet(800, cable(2)), (&queues, &queues))?;
let ocs = network.ocs(opus_2026::RECONFIGURATION);
network.fiber(nic, ocs, ethernet(800, cable(50)), &queues, opus_2026::LINK_UP)?;
```

Clocks agree unless you say otherwise. Here each ToR has one that is off by up to 10 ns, and the schedule of the circuits allows for that:

```rust
network.clock_error(Duration::from_ns(10));
let schedule = Arc::new(network.routing_schedule(guard)?);
for tor in tors {
    let clock = Clock::within(Duration::from_ns(10), &mut random);
    network.switch_program(tor, Clocked::new(clock, ScheduledRouting(schedule.clone())))?;
}
```

A `Queue` has a size and optionally ECN marking, trimming, a rank order, a place in a round robin or a token bucket. Class 0 is the first queue of a port and has the highest priority. `Network::buffer` gives every switch a shared buffer with dynamic thresholds, PFC or credit-based flow control. Packets take ECMP paths unless `Network::multipath` says otherwise. `Network::cut_through(0)` turns on cut-through switching.

Every switch can run a program, which picks the port of a packet, and a traffic manager, which says what the queue at that port may hold. Any two go together. These switches balance load by flowlets over a buffer that ABM manages:

```rust
let switches = Managed::new(LetFlow::new(gap), Abm::new(abm_2022::abm()));
let mut network = Network::with_program(seed, switches);
```

`Managed::new((), manager)` only forwards. `Mmu` is the traffic manager of SONiC, or that of Reverie. `Telemetry` adds the metadata of a hop to the headers of HPCC or PowerTCP behind any program.

## Parameters

Take parameters from a preset and change fields as needed. `margay::model::presets` has one module per source, and the notes beside it say where in the source each value stands.

```rust
use margay::model::presets::{dctcp_2010, hpcc_2019, ue_1_1};

let deep = Queue { marking: Some(dctcp_2010::MARKING_10G), ..Queue::new(4 << 20) };
```

Name the presets in a paper, and every field you changed.

A value that has no meaning is refused before the run. Where a model is made, a panic names the field: `gain is 1.5, and has to be in 0.0..=1.0`. What depends on the network is an error of `Network::build`, such as a traffic class that a port has no queue for. A time that something waits is from 1 ps to 1 day. For never there is `None`, or `Duration::MAX` where a time is only compared with another.

### Typical hardware

The table shows what was in production or newly standardized at the end of 2026, as read in the last week of December 2026.

| Component | Value | Source |
| --- | --- | --- |
| Link speed | up to 1.6 Tb/s, with lanes of 200 Gb/s (IEEE 802.3dj-2026) | [IEEE ComSoc](https://techblog.comsoc.org/2026/12/12/what-the-ieee-802-3dj-standard-and-1-6tbe-mean-for-high-speed-lans-and-infiniband/) |
| Passive copper | 2.5 to 3 m with lanes of 100 Gb/s, about 1 m with 200 Gb/s | [Marvell](https://www.marvell.com/content/dam/marvell/en/public-collateral/dsp/marvell-800g-aec-product-brief.pdf), [NVIDIA](https://www.nvidia.com/en-us/networking/ethernet/cable-accessories/) |
| Active copper | up to 9 m with lanes of 100 Gb/s, 2.5 to 6 m with 200 Gb/s | [Marvell](https://www.marvell.com/content/dam/marvell/en/public-collateral/dsp/marvell-1-6t-aec-product-brief.pdf), [NVIDIA](https://www.nvidia.com/en-us/networking/ethernet/direct-attach-copper-cables/) |
| Fiber | 50 to 100 m multimode, 500 m or 2 km single-mode | [NVIDIA](https://docs.nvidia.com/networking/display/cableovdev/dacs,+laccs,+aocs,+and+transceiver+interconnects) |
| Switch capacity | 51.2 Tb/s (Tomahawk 5 and Ultra) to 102.4 Tb/s (Tomahawk 6), as 64 ports of 800 Gb/s or 1.6 Tb/s | [Broadcom](https://www.broadcom.com/company/news/product-releases/63146) |
| Switch latency | 250 ns first bit to first bit (Tomahawk Ultra). Broadcom calls 600 to 1,000 ns typical for cloud switches | [Broadcom](https://www.broadcom.com/blog/tomahawk-ultra-ethernet-to-the-rescue-for-hpc-and-ai-scale-up) |
| Shared buffer | 165.2 MB (Tomahawk 5) | [a third party](https://port-buffers.forwardingplane.net/concepts/broadcom-tomahawk5/) |
| Circuit switch, new circuit | 10 to 20 ms with mirrors (MEMS), and up to 200 ms with its software. Under 300 µs in silicon photonics | [Google](https://arxiv.org/abs/2208.10041), [Opus](https://arxiv.org/html/2602.12521v2), [iPronics](https://manilatimes.net/2025/03/31/tmt-newswire/globenewswire/ipronics-unveils-worlds-first-silicon-photonics-optical-circuit-switch-for-ai-driven-data-centers-optical-network-transformation/2083411) |
| Link-up of a NIC on a new circuit | 3 to 6 s at 100 Gb/s | [Opus](https://arxiv.org/html/2602.12521v2), [MixNet](https://arxiv.org/abs/2501.03905) |

`cable(meters)` is 5 ns per meter, so a cable in a rack has 5 to 45 ns and a fiber between racks 250 ns to 10 µs. The latency of a host is not a property of the link, but it is modeled as part of the delay toward the host. Hosts that respond later also make a run faster, because the lookahead grows.

## Traffic

`Network::start` starts a flow at a host. Generators produce lists of arrivals:

```rust
use margay::model::workload::{connection_matrix, poisson};

// web search flows at 50% load on 100 Gb/s links for 2 ms
let until = Time::ZERO + Duration::from_ms(2);
let flows = poisson(seed, hosts, hpcc_2019::WEB_SEARCH, Rate::gbps(50), until);
// or a connection matrix of htsim
let flows = connection_matrix(&std::fs::read_to_string("perm.cm")?)?;
```

| Flow sizes | Measured at | Mean | Max |
| --- | --- | --- | --- |
| `hpcc_2019::WEB_SEARCH` | a web search cluster, for the DCTCP paper | 1.7 MB | 30 MB |
| `hpcc_2019::HADOOP` | a Hadoop cluster at Facebook | 120 kB | 10 MB |
| `trafficgenerator_8e7c516::DATA_MINING` | a data mining cluster, for the VL2 paper | 12.7 MB | 1 GB |

`FlowSizeCdf::new` takes a distribution of your own. Sizes between 2 points of a CDF are interpolated linearly, as in HPCC's generator.

A flow can name its traffic class, so what an application waits for passes the rest:

```rust
let urgent = Flow { class: Some(1), ..Flow::new(dst, id, 1_000_000) };
```

With Ultra Ethernet the flows between 2 hosts share a connection, and each class has its own.

`Both` runs 2 transports at a host, and a function says which of them sends a flow. Their packets take turns at the port of the host:

```rust
let transport = Both::new(roce, tcp, |flow| flow.id < 1_000_000);
```

A flow that depends on earlier ones needs an `Application`. An application sees its `Host`, which starts flows and sets timers. It hears when a flow for it has arrived, and when a flow it sent is acknowledged, which is one way later. csg-htsim and the ns-3 frontend of ASTRA-sim know only the second time, and start what depends on a flow then.

`RingAllReduce` is an application. A member sends a chunk on as soon as it has arrived, and is done when the last one has. `window` limits how many of its chunks are on their way at once. NCCL has room for 2. With a window of 1, a member waits for the ACK of a chunk before it sends the next, so each step but the last takes one way longer.

`OperationGraph` is an application for anything else that has to wait: what a host computes, sends and receives, and what each of that requires.

```rust
let mut graph = OperationGraph::new();
let computed = graph.compute(Duration::from_us(100));
let sent = graph.send(next, 1_000_000, tag);
graph.requires(sent, computed);
let received = graph.receive(previous, tag);
```

Where several messages from one host have the same tag, the first that is sent goes to the receive that starts first, as in MPI.

`OperationGraph::read_goal` reads such graphs from [GOAL](https://doi.org/10.1109/ICPP.2009.70), the format in which ATLAHS and LogGOPSim have collectives, AI training and MPI programs.

Hosts can run different applications. In a network of `Either<RingAllReduce, ()>`, the members of a ring have `Either::First(ring)`, and hosts with other flows `Either::Second(())`.

## Running

`Parallel::new(inputs, threads)` runs a network on any number of threads with the same result. A small or slow network is faster on 1, and so is any on cores that other programs use, because threads wait for each other in every pass: beside 4 busy programs on 4 cores, 4 threads take 4x to 7x as long as 1. `run(until, &mut trace)` does everything up to and including `until`, and can be called again. With `Time::MAX` it goes on until nothing is left. A sink of `()` keeps no trace.

- The trace has a record for every completed flow, dropped or trimmed packet and window reduction, in order of time.
- `run.nodes()` gives the state of every host and switch, with counters per port: packets, bytes, marks, trims, drops, losses and pauses.
- `HostNode::unfinished_flows` counts flows that did not complete.
- `Parallel::with_checksum` computes a checksum over all inputs and messages, to compare 2 runs. Timers and records are not part of it.

A run can be copied at any time, and given inputs that it did not have before. They have to come later than `until`, and have the same effect as if they had been there from the start. This starts a burst in a copy of a warm network:

```rust
let (inputs, map) = network.build()?;
let mut run = Parallel::new(inputs, 2);
run.run(warm, &mut ())?;

let mut burst = run.clone();
burst.event(later, map.hosts[5], Input::App(flow))?;
run.run(end, &mut without)?;
burst.run(end, &mut with)?;
```

## Failures

```rust
// a link, a whole switch, and a port that sends nothing and holds its packets
network.link_down(at, (tor, 0), until)?;
network.switch_down(at, spine, until)?;
network.tx_down(at, (host, 0), until, WhileDown::Hold)?;
// ports take 1 ms to notice that their link is down
network.detection_time(Duration::from_ms(1));
// a link that goes on at half its speed, as with half of its lanes
network.link_speed(at, (tor, 0), Speed::gbps(400))?;
// bit errors: a link corrupts 1 packet in 1,000
network.link_from((tor, 0))?.loss = LossModel::random(0.001);
// a gray failure: a spine loses 2% of its packets and reports nothing
network.switch_loss(at, spine, until, LossModel::random(0.02))?;
// a black hole: it loses all packets between half of the pairs of hosts of 2 racks
let packets = Match { src: Some(tor), dst: Some(other), pairs: u32::MAX / 2, ..Match::ALL };
network.switch_loss(at, spine, until, PacketLoss { packets, model: LossModel::ALL })?;
```

What a failure does to packets and who is told of it are separate. `link_` is about both directions of a link, `tx_` about what one port sends, and `switch_` about all ports of a switch.

| Failure | Packets | Who is told |
| --- | --- | --- |
| `link_down`, `switch_down` | what is on the link or goes on it is lost. What waits once the port notices is dropped, and so is what comes before the repair | hosts and switch programs at both ends, after `detection_time` |
| `tx_down` | held or dropped at the port, which still receives | the host, or the program of the switch |
| `tx_loss`, `switch_loss` | those that match are lost, at random or every nth | nobody |
| `link_speed` | each takes longer | nobody |
| `Link::loss` | corrupted, and sent again with `Link::retry` | nobody |

Ultra Ethernet and MRC stop using a path on their own. The switches keep their routes until you give them others. Here they all learn of the link after 50 ms:

```rust
let without = LinkState::default().link_down((tor, 0));
for routes in network.routes(&without)? {
    network.reroute(at + Duration::from_ms(50), routes.switch(), routes)?;
}
```

A run can also be given a failure as it goes on, or a copy of it. `NodeMap` has the same functions, which return inputs:

```rust
for (time, node, input) in map.link_down(later, (tor, 0), until)? {
    run.event(time, node, input)?;
}
```

New routes go to such a run as `Input::Reroute`, if `Network::dynamic_routing` has said so before. Otherwise a switch refuses them, because a run may divide it into 2 parts that rely on its routes.

The trace says of every lost packet why and at which port. `PortCounters` has the packets that a port dropped, and those that it sent and its link lost.

## Your own protocol

| To add | Implement | Start from |
| --- | --- | --- |
| a congestion control for TCP | `tcp::CongestionControl` | `src/model/tcp/reno.rs`, or `examples/etalon` for one outside the crate |
| one for RoCEv2 | `roce::CongestionControl` | `src/model/roce/dctcp.rs` |
| one for Ultra Ethernet | `uet::CongestionControl` | `Dctcp` in `examples/ue_1_1.rs`, which has 30 lines |
| a transport | `Transport` | `src/model/open_loop.rs` |
| load balancing by switches, or in-network state | `Program` | `src/model/program/drill.rs` |
| load balancing by hosts, under TCP or Ultra Ethernet | `paths::PathSelection` | `src/model/paths/repath.rs`, or `hermes.rs` for one with probes and messages between hosts |
| buffer management, marking or telemetry | `TrafficManager` | `src/model/program/abm.rs`, or `telemetry.rs` for one with `egress` alone, which costs least |
| an application | `Application` | `src/model/app.rs` |

A flow has a destination, an id and a size. What else a transport has to know of a flow, such as a deadline or a path, it looks up by the id in a table that it is built with.

`Network::with_program` gives every switch a program. Draw random numbers only from the streams that the interface provides, and keep state in types with a fixed order such as `BTreeMap`. Then the result does not depend on the number of threads.

In an optimized build a sum that overflows wraps around without a message. With this profile a run ends at such a sum in your own code and takes 2% to 3% longer. The sums of margay are checked in its tests.

```toml
[profile.release]
overflow-checks = true

[profile.release.package.margay]
overflow-checks = false
```

C, C++ and ASTRA-sim use margay through its [bindings](../bindings/README.md).

## Conventions

Simulators differ in what they count. margay uses these definitions.

| Quantity | Definition |
| --- | --- |
| Packet size | the Ethernet frame from destination address to FCS. On the wire a packet takes 8 bytes of preamble and 12 of inter-frame gap more |
| Flow size | payload bytes |
| FCT | from the start of a flow to the last ACK at its sender. Without ACKs, to the arrival of its last packet |
| Load | offered traffic over the link speed of a host |
| Switch latency | from the last bit of a packet in to its output queue, or from the first bit with cut-through |
| Queue size | bytes, including the packet on the wire until its last bit has left |
| ECN marking | never up to Kmin, always above Kmax, and in between with a probability that rises to Pmax. By the queue at enqueue as in DCTCP, or at dequeue as in Ultra Ethernet |
| Entropy value (EV) | the packet field that ECMP hashes together with the addresses. With source routing it is the number of a path |
| TTL | 64 at the sending host, and 127 with the open-loop transport. Each switch takes 1 off and drops the packet if that leaves 0, so a forwarding loop ends |
| Plane | one of several parallel fabrics that share only the hosts |

## Compatibility

From 0.1.0 on, a study that builds against 0.1.0 builds against every 0.1 if it follows 3 rules.

- Configurations start from a preset or a constructor and name what they change: `Queue { marking, ..Queue::new(size) }`. A new version may add a field.
- A `match` on one of margay's enums has an arm for new variants.
- A pattern for a record ends in `..`.

The promise covers `model`, and of `kernel` what a study of a network uses: times, the executors, the trace and the errors. It does not cover `Handler` and `Node`, with which one writes models of something else, because a faster executor may hand over events in another form.

One version gives the same results on every machine. A later one can differ where a model was wrong, and its release notes name the reproductions that changed. So report the version with a result, and pin it to repeat one: `margay = "=0.1.0"`. The number of events, the checksum, and the passes of a run may differ between any 2 versions.
