# margay

A deterministic packet-level network simulator in Rust, for research on datacenter transports and fabrics.

margay simulates today's AI fabrics, from Ultra Ethernet and MRC to optical circuit switches, and the RoCEv2, TCP and receiver-driven transports that new designs are compared with. On the same flows its mean flow completion times are within 3% of the authors' own simulators for HPCC, NDP, Homa and Opera. It is 1.3x to 46x faster than htsim and 19x to 224x faster than ns-3.

## Features

- The same seed gives the same events on 1 thread or many, on x86-64 and on arm64. CI checks this on every commit.
- Every packet is simulated on every link. There is no global event queue: a switch gets all packets of the next stretch of time at once and serves one port after the other, which makes a run faster on 1 thread as well.
- A run can be copied at any time. Warm up a network once, then fail a link, add a flow or reconfigure a circuit in each copy.
- Transports, congestion control, applications and switch programs are Rust traits. A switch program can read queues, stamp packets, keep state, and send messages to other switches and to hosts.
- Presets hold the parameters of papers, standards, kernels and other simulators, with a note that says where each value was read.
- [Verus](https://github.com/verus-lang/verus) proves, for the code that runs, that no message arrives late in a parallel run. [proof.md](https://github.com/BTreeMap/Margay/blob/main/docs/proof.md) says what else a result rests on.

The table lists what margay models.

| Area | Included |
| --- | --- |
| Transports | Ultra Ethernet 1.1 (NSCC, RCCC), MRC, RoCEv2 (go-back-N, IRN; HPCC, DCQCN, TIMELY, DCTCP, PowerTCP, Swift, Bolt), NDP, EQDS, Homa, SIRD, ExpressPass, pHost, Fastpass, dcPIM, pFabric, RotorLB, NegotiaToR, Shoal, and any two of them at one host |
| TCP | Reno, CUBIC, DCTCP, Vegas, BBRv1, BBRv3, SACK, RACK-TLP, pacing, MPTCP, TDTCP, PIAS |
| Load balancing by hosts | packet spraying, FlowBender, PLB, Protective ReRoute, Hermes |
| Switches | ECMP, WCMP, source routing, dimension order, packet spraying, routes that change during a run, cut-through, priorities, round robin, token buckets, ECN, trimming, shared buffers, PFC, credit-based flow control, link layer retry |
| Switch programs | CONGA, LetFlow, DRILL, ConWeave, BFC, InfiniFlow, LinkGuardian, Bolt, CSIG, and with any of them ABM, the buffer model of SONiC, Reverie or in-band telemetry |
| Optical circuit switches | rotor schedules, multi-hop paths in time (UCMP), demand-aware circuits, circuits between NICs, tunable lasers (AWGR), reconfiguration and lock time |
| Topologies | leaf-spine, fat tree, torus, multi-plane, topology files of ASTRA-sim and of HPCC's ns-3 |
| Workloads | published flow sizes, htsim's connection matrices, ring all-reduce, GOAL schedules as ATLAHS and LogGOPSim replay them, [ASTRA-sim](https://github.com/BTreeMap/Margay/tree/main/bindings#astra-sim) |

margay is early: interfaces can change until 0.1.0. [limits.md](https://github.com/BTreeMap/Margay/blob/main/docs/limits.md) lists what is not modeled.

## Validation

We have reproduced results of [52 papers and standards](https://github.com/BTreeMap/Margay/tree/main/reproductions). The tables show the core of them, one for each mechanism that a study of a modern fabric relies on.

The first compares margay with the simulators that the papers used or their authors published, on the same flows and with 1 thread each. Speedups are those of the largest scenarios, as a range over 8 kinds of CPU.

| Mechanism | Scenario | Simulator | Agreement | Speedup |
| --- | --- | --- | --- | --- |
| Packet spraying, trimming | Ultra Ethernet with NSCC, up to 1,024 hosts | uet-htsim, of the Ultra Ethernet Consortium | FCT ranges over 4 seeds overlap in all 12 scenarios | 4.4x to 38x |
| PFC, shared buffers, telemetry | HPCC, DCQCN, TIMELY and DCTCP, 320 hosts | ns-3 of the HPCC authors | mean FCT slowdown within 3% | 39x to 53x |
| Credit-based flow control | CBFC, PFC and InfiniFlow, 1,024 hosts | ns-3 of the InfiniFlow authors | mean FCT slowdown within 2% | 30x to 42x |
| Receiver-driven pacing | NDP, 432 hosts | htsim | FCT within 0.5% | 8.4x to 12x |
| Switch priorities | Homa, 5 workloads, 144 hosts | the authors' own, on OMNeT++ | mean completion time within 1.2% | 77x to 111x |
| State in switches | ConWeave beside ECMP, over IRN, 128 hosts | ns-3 of the ConWeave authors | mean FCT slowdown within 1.4% | 39x to 67x |
| Optical circuits | Opera, 648 hosts, 6 rotor switches | the authors' own | mean FCT within 3% | 2.5x to 3.5x |

Two simulators can share an error, so the second compares margay with hardware and with analysis.

| Mechanism | Scenario | Reference | Agreement |
| --- | --- | --- | --- |
| Failures | MRC at 800 Gb/s with failed ports, paths and switches | hardware in the MRC paper | a failed port or ToR switch costs 12.5% of the throughput, a failure in the core nothing |
| Retransmission by a link | LinkGuardian at 4 loss rates, 100 Gb/s | testbed with Tofino switches in the LinkGuardian paper | the speed that is left of the link within 2% |
| TCP over circuits | TDTCP and CUBIC on a hybrid network | testbed in the TDTCP paper | TDTCP has 22% more throughput, and 24% on the testbed |
| Queue dynamics | DCTCP with 2, 10 and 40 flows | analysis in the DCTCP paper | max queue within 1 packet |
| Model-based TCP | BBRv3 beside CUBIC, 7 buffer sizes | Linux on a testbed | Jain's index within 0.04 for 5 sizes, 0.12 for the other 2 |

Each reproduction has a page with the setup, the results, the differences and their causes, and the commands.

## Performance

On a leaf-spine fabric with 256 hosts at 800 Gb/s a packet takes 22 ns per link on 1 core of an Intel Xeon 6975P-C and 26 ns on an Arm Neoverse N2, and with 100,000 hosts 35 ns on both. 4 cores are 2.4x to 3.1x as fast as 1. A permutation of 1,024 hosts that send 2 MB each with Ultra Ethernet takes 0.26 s on 1 core of the N2, and 6.4 s in uet-htsim. With 101,306 hosts that send 500 kB each it takes 8.6 s, and 3.7 s on 4 cores. [performance.md](https://github.com/BTreeMap/Margay/blob/main/docs/performance.md) has the method and all measurements.

## Installation

```console
$ cargo add margay --features mimalloc
```

```toml
# Cargo.toml
[profile.release]
lto = "fat"
codegen-units = 1
```

In our benchmarks runs take 7% to 41% longer without mimalloc, and in the median 4% longer without the profile. Leave mimalloc out if your program sets its own allocator.

## Example

In this example 4 DCTCP flows cross a leaf-spine fabric at 10 Gb/s. [usage.md](https://github.com/BTreeMap/Margay/blob/main/docs/usage.md) goes on from here.

```rust
use margay::kernel::{Parallel, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::presets::{dctcp_2010, tomahawk_ultra_bcm78920};
use margay::model::tcp::{self, Algorithm, Config, EcnMode, Tcp};
use margay::model::{Flow, LeafSpine, Network, Queue, Record, cable};
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let queue = [Queue { marking: Some(dctcp_2010::MARKING_10G), ..Queue::new(1 << 20) }];
    let ecn = EcnMode::Dctcp(dctcp_2010::DCTCP);
    let dctcp = Config { ecn, ..Config::new(dctcp_2010::MIN_RTO) };
    let mut network = Network::new(1);
    let fabric = LeafSpine {
        leaves: 2,
        spines: 2,
        hosts_per_leaf: 4,
        planes: 1,
        latency: tomahawk_ultra_bcm78920::LATENCY,
        host_link: ethernet(10, cable(2)),
        fabric_link: ethernet(10, cable(50)),
        switch_queues: &queue,
        host_queues: &queue,
    }
    .build(&mut network, |_| (Tcp::new(dctcp, Algorithm::RENO), ()))?;
    // every host of the first leaf sends 10 MB to a host of the second
    for host in 0..4 {
        let flow = Flow::new(fabric.hosts[4 + host], host as u32, 10_000_000);
        network.start(Time::ZERO, fabric.hosts[host], flow)?;
    }

    // on 1 thread
    let (inputs, _) = network.build()?;
    let mut trace = Vec::new();
    Parallel::new(inputs, 1).run(Time::MAX, &mut trace)?;
    for (_, _, record) in trace {
        if let Record::Transport(tcp::Record::Completion { dst, fct, .. }) = record {
            let ms = fct.as_ps() as f64 / 1e9;
            println!("flow to host {}: FCT {ms:.3} ms", dst.0);
        }
    }
    Ok(())
}
```

```console
$ cargo run --release --features mimalloc --example dctcp_leaf_spine
flow to host 4: FCT 16.389 ms
flow to host 5: FCT 16.448 ms
flow to host 7: FCT 16.667 ms
flow to host 6: FCT 16.667 ms
```

ECMP maps 2 flows to each uplink, so each gets 5 Gb/s.

## Documentation

- [usage.md](https://github.com/BTreeMap/Margay/blob/main/docs/usage.md): networks, traffic, failures, your own protocol, definitions
- [design.md](https://github.com/BTreeMap/Margay/blob/main/docs/design.md): the kernel, the parallel executor and the models
- [proof.md](https://github.com/BTreeMap/Margay/blob/main/docs/proof.md): what is proved, tested and assumed
- [performance.md](https://github.com/BTreeMap/Margay/blob/main/docs/performance.md): cost per packet and link, other simulators
- [acceleration.md](https://github.com/BTreeMap/Margay/blob/main/docs/acceleration.md): approximate simulators, and what spraying means for them
- [limits.md](https://github.com/BTreeMap/Margay/blob/main/docs/limits.md): what is not modeled
- [roadmap.md](https://github.com/BTreeMap/Margay/blob/main/docs/roadmap.md): what comes next

## License

MIT
