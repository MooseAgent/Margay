//! a network from a topology and the name of a transport

use crate::caller::{Caller, Desk, Shared, lock};
use margay::kernel::{Duration, Inputs, Node, NodeId, Parallel, Time};
use margay::model::paths::Spray;
use margay::model::presets::hpcc_2019 as hpcc_preset;
use margay::model::presets::ns3_datacenter_4dd55d8::{
    ACK_SIZE, HEADER_SIZE, MSS, TELEMETRY_ACK_SIZE, TELEMETRY_SIZE, TIMESTAMP_SIZE,
};
use margay::model::presets::{ue_1_1, uet_htsim_65ea315 as uet_preset};
use margay::model::program::telemetry::Telemetry;
use margay::model::roce::{Config, dcqcn, dctcp, hpcc, timely};
use margay::model::roce::{CongestionControl, FixedRate};
use margay::model::uet::Nscc;
use margay::model::{
    Cable, HostId, Input, Link, Marking, Network, NodeMap, Queue, Random, Rate, Roce, Speed,
    Topology, Trimming, Uet,
};
use std::collections::BTreeSet;
use std::error::Error;

type Fail = Box<dyn Error>;

/// a run, whatever its transport
pub trait Running {
    /// `asked`: hosts with something to do. they do it at the earliest time an input event can
    /// still have
    fn run(&mut self, asked: Vec<u32>) -> Result<(), Fail>;
    fn now(&self) -> Time;
}

struct Run<N: Node> {
    run: Parallel<N>,
    /// by place
    hosts: Vec<NodeId>,
}

impl<N, S> Running for Run<N>
where
    N: Node<Input = Input<(), S>> + Send,
    N::Message: Send,
    N::Body: Send,
    N::Input: Send,
    N::Record: Send,
{
    fn run(&mut self, asked: Vec<u32>) -> Result<(), Fail> {
        let time = match self.run.events() {
            0 => Time::ZERO,
            _ => self.run.now() + Duration::from_ps(1),
        };
        for host in asked {
            let node = self.hosts[host as usize];
            self.run.event(time, node, Input::App(()))?;
        }
        Ok(self.run.run(Time::MAX, &mut ())?)
    }

    fn now(&self) -> Time {
        self.run.now()
    }
}

/// the run, where the two sides meet, and how many hosts there are
type Made = (Box<dyn Running>, Shared, u32);

/// what `build` has made, with the host of each node of the topology that is one
fn made<N>(inputs: Inputs<N>, nodes: &NodeMap, hosts: Vec<Option<HostId>>, desk: Shared) -> Made
where
    Run<N>: Running,
    N: Node + 'static,
{
    let hosts: Vec<HostId> = hosts.into_iter().flatten().collect();
    let count = hosts.len() as u32;
    let run = Run {
        run: Parallel::new(inputs, 1),
        hosts: hosts
            .iter()
            .map(|host| nodes.hosts[host.0 as usize])
            .collect(),
    };
    lock(&desk).set_hosts(hosts);
    (Box::new(run), desk, count)
}

/// a network that could not be built: whatever is asked of it fails for the same reason
struct Failed(String);

impl Running for Failed {
    fn run(&mut self, _: Vec<u32>) -> Result<(), Fail> {
        Err(self.0.clone().into())
    }

    fn now(&self) -> Time {
        Time::ZERO
    }
}

pub fn none(error: &Fail) -> Made {
    (Box::new(Failed(error.to_string())), Desk::new(), 0)
}

pub fn new(topology: &str, transport: &str, seed: u64) -> Result<Made, Fail> {
    let topology = Topology::read(topology).map_err(|error| format!("topology, {error}"))?;
    let speeds = topology.cables.iter().map(|cable| cable.gbps);
    let nic = speeds.min().ok_or("a topology without cables")?;
    let line = Rate::gbps(nic);
    let acks_first = |header, reschedule| hpcc_preset::roce(header, ACK_SIZE, reschedule, true);
    let marking: fn(u64) -> Marking = hpcc_preset::marking;
    if transport == "ue-1.1" {
        return uet(&topology, nic, seed);
    }
    let rtt = base_rtt(&topology, MSS, 0)?;
    match transport {
        "rocev2" => {
            let transport = (acks_first(HEADER_SIZE, false), FixedRate(line));
            roce(&topology, nic, transport, marking, seed)
        }
        "dcqcn" => {
            let control = dcqcn::Dcqcn::new(hpcc_preset::dcqcn(line));
            let transport = (acks_first(HEADER_SIZE, false), control);
            roce(&topology, nic, transport, marking, seed)
        }
        "timely" => {
            let control = timely::Timely::new(hpcc_preset::timely(line));
            let transport = (acks_first(HEADER_SIZE + TIMESTAMP_SIZE, false), control);
            roce(&topology, nic, transport, marking, seed)
        }
        "hpcc" => {
            let control = hpcc::Hpcc::new(hpcc_preset::hpcc(line, rtt));
            let config = hpcc_preset::roce(
                HEADER_SIZE + TELEMETRY_SIZE,
                TELEMETRY_ACK_SIZE,
                true,
                false,
            );
            roce(&topology, nic, (config, control), marking, seed)
        }
        "dctcp" => {
            let control = dctcp::Dctcp::new(hpcc_preset::dctcp(line, rtt));
            let config = hpcc_preset::roce(HEADER_SIZE, ACK_SIZE, false, false);
            roce(
                &topology,
                nic,
                (config, control),
                hpcc_preset::dctcp_marking,
                seed,
            )
        }
        other => Err(format!("no transport {other}").into()),
    }
}

/// the longest of a packet of `there` bytes and an answer of `back` between two hosts. every
/// host has to reach every other
fn base_rtt(topology: &Topology, there: u32, back: u32) -> Result<Duration, Fail> {
    let mut cables = vec![Vec::new(); topology.switches.len()];
    for cable in &topology.cables {
        let [a, b] = cable.ends;
        cables[a as usize].push((b, cable.gbps, cable.delay));
        cables[b as usize].push((a, cable.gbps, cable.delay));
    }
    let hosts: Vec<u32> = (0..)
        .zip(&topology.switches)
        .filter(|(_, switch)| !**switch)
        .map(|(node, _)| node)
        .collect();
    let mut longest = None;
    // hosts with the same cables have the same paths, so the first of them speaks for all
    let mut seen = BTreeSet::new();
    for from in hosts
        .iter()
        .filter(|host| seen.insert(&cables[**host as usize]))
    {
        let paths = topology.paths(*from);
        for to in &hosts {
            let path = paths[*to as usize];
            let path = path.ok_or_else(|| format!("no path from node {from} to node {to}"))?;
            longest = longest.max(Some(path.time(there.into()) + path.time(back.into())));
        }
    }
    Ok(longest.ok_or("a topology without hosts")?)
}

/// the delays in the file count what a switch and a wire take besides the bytes
fn link(cable: &Cable) -> Link {
    Link::new(Speed::gbps(cable.gbps), cable.delay)
}

fn roce<C: CongestionControl + Send + 'static>(
    topology: &Topology,
    nic: u64,
    (config, control): (Config, C),
    marking: fn(u64) -> Marking,
    seed: u64,
) -> Result<Made, Fail>
where
    C::Telemetry: Send,
{
    let mut network = Network::with_program(seed, Telemetry);
    network.buffer(hpcc_preset::buffer(nic));
    let wire = |cable: &Cable| {
        let data = Queue {
            marking: Some(marking(cable.gbps)),
            ..Queue::new(u64::MAX)
        };
        let queues = vec![Queue::new(u64::MAX), data];
        (link(cable), queues.clone(), queues)
    };
    let desk = Desk::new();
    let hosts = topology.build(&mut network, wire, |_| {
        (Roce::new(config, control.clone()), Caller::new(&desk))
    })?;
    let (inputs, nodes) = network.build()?;
    Ok(made(inputs, &nodes, hosts, desk))
}

/// packets, queues and NSCC as uet-htsim has them. queues trim
fn uet(topology: &Topology, nic: u64, seed: u64) -> Result<Made, Fail> {
    let packet = uet_preset::MSS + uet_preset::HEADER_SIZE;
    let base_rtt = base_rtt(topology, packet, uet_preset::HEADER_SIZE)?;
    let bdp = |gbps| ue_1_1::bdp(Speed::gbps(gbps), base_rtt).next_multiple_of(packet.into());
    let wire = |cable: &Cable| {
        let bdp = bdp(cable.gbps);
        let trimming = Trimming {
            size: uet_preset::HEADER_SIZE,
            class: 0,
            newest: true,
            last_hop: true,
        };
        let data = Queue {
            marking: Some(ue_1_1::marking(bdp)),
            trimming: Some(trimming),
            ..Queue::new(bdp)
        };
        let own = vec![Queue::new(u64::MAX); 2];
        (link(cable), vec![Queue::new(2 * bdp), data], own)
    };
    let speed = Speed::gbps(nic);
    let config = uet_preset::uet(speed, bdp(nic));
    let control = Nscc::new(uet_preset::nscc(speed, base_rtt, true));
    let desk = Desk::new();
    let mut network = Network::new(seed);
    let hosts = topology.build(&mut network, wire, |node| {
        let random = Random::new(seed, node, 0);
        let spray = Spray::new(uet_preset::SPRAYING, uet_preset::EVS, random);
        (Uet::new(config, control.clone(), spray), Caller::new(&desk))
    })?;
    let (inputs, nodes) = network.build()?;
    Ok(made(inputs, &nodes, hosts, desk))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// hosts 0 to 3 at switch 5 and host 4 at switch 6. those with cables of 9 us are alike
    #[test]
    fn the_base_rtt_is_of_the_hosts_farthest_apart() {
        let rtt = |far: [u32; 5]| {
            let host = |(host, us)| format!("{host} {} 100Gbps {us}us 0\n", 5 + host / 4);
            let hosts: String = (0..).zip(far).map(host).collect();
            let text = format!("7 2 6\n5 6\n{hosts}5 6 100Gbps 1us 0\n");
            base_rtt(&Topology::read(&text).unwrap(), 1_000, 0).unwrap()
        };
        // a cable takes 80 ns for 1,000 bytes
        let round =
            |us: u64, cables: u64| Duration::from_us(2 * us) + Duration::from_ns(80 * cables);
        assert_eq!(rtt([9, 1, 1, 9, 1]), round(18, 2));
        assert_eq!(rtt([9, 1, 1, 1, 1]), round(11, 3));
        assert_eq!(rtt([1, 1, 1, 1, 9]), round(11, 3));
    }
}
