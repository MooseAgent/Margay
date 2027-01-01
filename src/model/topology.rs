//! a topology as data: which nodes are switches, and the cables. read from the topology files
//! of the HPCC authors' simulator, which others have taken over: ASTRA-sim's ns-3 reads them

use super::FormatError;
use super::app::Application;
use super::directory::HostId;
use super::host::{MessageHandler, Transport};
use super::network::{Network, NetworkError};
use super::packet::SwitchId;
use super::port::{Link, Queue, Speed};
use super::program::Program;
use crate::kernel::{Duration, Time};

#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct Topology {
    /// by node: it is a switch, and not a host
    pub switches: Vec<bool>,
    pub cables: Vec<Cable>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cable {
    /// two nodes
    pub ends: [u32; 2],
    pub gbps: u64,
    /// one way. these files have the latency of a switch in it
    pub delay: Duration,
}

/// of a path with the fewest cables
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Path {
    pub cables: u32,
    /// one way, for the first bit
    pub delay: Duration,
    /// what each 8 bytes of a packet add, store-and-forward
    pub eight_bytes: Duration,
    /// of its slowest cable
    pub gbps: u64,
}

impl Path {
    /// from the first bit of a packet sent to the last one there
    pub fn time(&self, bytes: u64) -> Duration {
        self.delay + Duration::from_ps(self.eight_bytes.times(bytes).as_ps() / 8)
    }
}

impl Topology {
    /// the first line counts nodes, switches and cables, in some versions with one number more
    /// before the cables. the second lists the switches. then a cable a line: two nodes, the
    /// speed as `100Gbps` or in bits per second, in whole Gb/s, the delay as `1000ns` or
    /// `0.001ms`, and an error rate, which has to be 0
    pub fn read(text: &str) -> Result<Topology, FormatError> {
        let short = || FormatError::whole("fewer lines than the first one says");
        let mut lines = text.lines().enumerate();
        let (at, first) = lines.next().ok_or_else(short)?;
        let counts = numbers(at, first)?;
        let ([nodes, counted, cables] | [nodes, counted, _, cables]) = counts[..] else {
            return Err(FormatError::at(at, first));
        };
        let mut switches = vec![false; nodes as usize];
        let (at, second) = lines.next().ok_or_else(short)?;
        for node in numbers(at, second)? {
            let switch = switches.get_mut(node as usize);
            *switch.ok_or_else(|| FormatError::at(at, &node.to_string()))? = true;
        }
        if switches.iter().filter(|is| **is).count() != counted as usize {
            return Err(FormatError::at(at, second));
        }
        let cables: Vec<Cable> = (lines.by_ref().take(cables as usize))
            .map(|(at, line)| cable(at, line, nodes))
            .collect::<Result<_, _>>()?;
        if counts.last() != Some(&(cables.len() as u32)) {
            return Err(short());
        }
        match lines.find(|(_, line)| !line.trim().is_empty()) {
            Some((at, line)) => Err(FormatError::at(at, line)),
            None => Ok(Topology { switches, cables }),
        }
    }

    /// from one node to each. a host is on the way to no other
    pub fn paths(&self, from: u32) -> Vec<Option<Path>> {
        let mut cables = vec![Vec::new(); self.switches.len()];
        for cable in &self.cables {
            let [a, b] = cable.ends;
            cables[a as usize].push((b, cable));
            cables[b as usize].push((a, cable));
        }
        let mut paths = vec![None; self.switches.len()];
        paths[from as usize] = Some(Path {
            cables: 0,
            delay: Duration::ZERO,
            eight_bytes: Duration::ZERO,
            gbps: u64::MAX,
        });
        let mut next = std::collections::VecDeque::from([from]);
        while let Some(node) = next.pop_front() {
            let path = paths[node as usize].expect("reached");
            for (far, cable) in &cables[node as usize] {
                if paths[*far as usize].is_some() {
                    continue;
                }
                paths[*far as usize] = Some(Path {
                    cables: path.cables + 1,
                    delay: path.delay + cable.delay,
                    eight_bytes: path.eight_bytes + Speed::gbps(cable.gbps).time(8),
                    gbps: path.gbps.min(cable.gbps),
                });
                if self.switches[*far as usize] {
                    next.push_back(*far);
                }
            }
        }
        paths
    }

    /// puts it into a network: a switch for each, with no latency of its own, and a host for
    /// every other node, with a port for each of its cables. `wire` gives the link of a cable,
    /// the queues of its ports at switches, and those at a host. returns the host of each node
    /// that is one
    pub fn build<T, A, S>(
        &self,
        network: &mut Network<T, A, S>,
        wire: impl Fn(&Cable) -> (Link, Vec<Queue>, Vec<Queue>),
        mut host: impl FnMut(u32) -> (T, A),
    ) -> Result<Vec<Option<HostId>>, NetworkError>
    where
        T: MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
        A: Application<S::Message>,
        S: Program<<T as Transport>::Header>,
    {
        let switches: Vec<Option<SwitchId>> = (self.switches.iter())
            .map(|is| is.then(|| network.switch(Duration::ZERO)))
            .collect();
        let mut hosts: Vec<Option<HostId>> = vec![None; switches.len()];
        for cable in &self.cables {
            let (link, queues, own) = wire(cable);
            let [a, b] = cable.ends;
            let (switch, node) = match (switches[a as usize], switches[b as usize]) {
                (Some(a), Some(b)) => {
                    network.link(a, b, link, &queues)?;
                    continue;
                }
                (Some(switch), None) => (switch, b),
                (None, Some(switch)) => (switch, a),
                (None, None) => return Err(NetworkError::Cable(a, b)),
            };
            let queues = (&queues[..], &own[..]);
            match hosts[node as usize] {
                Some(host) => _ = network.attach(host, switch, link, queues)?,
                None => {
                    let (transport, app) = host(node);
                    let host = network.host(switch, link, queues, transport, app)?;
                    hosts[node as usize] = Some(host);
                }
            }
        }
        Ok(hosts)
    }
}

fn numbers(at: usize, line: &str) -> Result<Vec<u32>, FormatError> {
    let number = |word: &str| word.parse().map_err(|_| FormatError::at(at, word));
    line.split_whitespace().map(number).collect()
}

fn cable(at: usize, line: &str, nodes: u32) -> Result<Cable, FormatError> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let [a, b, speed, delay, errors] = words[..] else {
        return Err(FormatError::at(at, line));
    };
    let node = |word: &str| {
        let node = word.parse().ok().filter(|node| *node < nodes);
        node.ok_or_else(|| FormatError::at(at, word))
    };
    // a number and its unit: the unit in the smallest there is
    let with_unit = |word: &str, units: &[(&str, f64)]| {
        let (number, scale) = (units.iter())
            .find_map(|(unit, scale)| Some((word.strip_suffix(unit)?, *scale)))
            .unwrap_or((word, 1.0));
        let number = number
            .parse::<f64>()
            .ok()
            .map(|number| (number * scale).round());
        // infinity parses too
        let number = number.filter(|number| (1.0..Time::MAX.as_ps() as f64).contains(number));
        number
            .map(|number| number as u64)
            .ok_or_else(|| FormatError::at(at, word))
    };
    let bits = with_unit(speed, &[("Gbps", 1e9), ("Mbps", 1e6), ("bps", 1.0)])?;
    // what `Cable` holds, and `Speed`: a byte takes whole picoseconds
    let gbps = bits / 1_000_000_000;
    if gbps == 0 || bits % 1_000_000_000 != 0 || 8_000 % gbps != 0 {
        return Err(FormatError::at(at, speed));
    }
    let ps = with_unit(delay, &[("ns", 1e3), ("us", 1e6), ("ms", 1e9), ("s", 1e12)])?;
    if errors.parse() != Ok(0.0) {
        return Err(FormatError::at(at, errors));
    }
    Ok(Cable {
        ends: [node(a)?, node(b)?],
        gbps,
        delay: Duration::from_ps(ps),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// two hosts at one switch, one more behind a second, and a cable of its own for the first
    const FILE: &str = "5 2 5\n3 4\n0 3 100Gbps 1000ns 0\n1 3 100Gbps 1us 0.000000\n\
                        2 4 400000000000.0 0.0005ms 0\n3 4 200Gbps 2us 0\n0 4 100Gbps 9us 0\n";

    #[test]
    fn a_topology_is_read() {
        let topology = Topology::read(FILE).unwrap();
        assert_eq!(topology.switches, [false, false, false, true, true]);
        let us = Duration::from_us;
        let cable = |a, b, gbps, delay| Cable {
            ends: [a, b],
            gbps,
            delay,
        };
        let cables = [
            cable(0, 3, 100, us(1)),
            cable(1, 3, 100, us(1)),
            cable(2, 4, 400, Duration::from_ns(500)),
            cable(3, 4, 200, us(2)),
            cable(0, 4, 100, us(9)),
        ];
        assert_eq!(topology.cables, cables);
        // with one number more in the first line, as ASTRA-sim has it
        let other = FILE.replacen("5 2 5", "5 2 1 5", 1);
        assert_eq!(Topology::read(&other), Ok(topology));
    }

    #[test]
    fn a_path_has_the_fewest_cables() {
        let paths = Topology::read(FILE).unwrap().paths(0);
        let path = |cables, delay, eight_bytes, gbps| {
            Some(Path {
                cables,
                delay: Duration::from_ns(delay),
                eight_bytes: Duration::from_ps(eight_bytes),
                gbps,
            })
        };
        assert_eq!(paths[1], path(2, 2_000, 1_280, 100));
        // by its own cable to the second switch, though that takes longer
        assert_eq!(paths[2], path(2, 9_500, 800, 100));
        assert_eq!(paths[2].unwrap().time(1_000), Duration::from_ns(9_600));
    }

    #[test]
    fn a_topology_is_read_in_full_or_not_at_all() {
        let stops = |from: &str, to: &str, line, word: &str| {
            let text = FILE.replacen(from, to, 1);
            assert_ne!(text, FILE);
            let error = Topology::read(&text).unwrap_err();
            assert_eq!((error.line, &error.word[..]), (line, word));
        };
        stops(
            "5 2 5",
            "5 2 6",
            None,
            "fewer lines than the first one says",
        );
        stops("5 2 5", "5 2", Some(1), "5 2");
        stops("3 4\n", "3 5\n", Some(2), "5");
        stops("5 2 5", "5 3 5", Some(2), "3 4");
        stops("5 2 5", "5 2 4", Some(7), "0 4 100Gbps 9us 0");
        stops("0 3", "0 7", Some(3), "7");
        stops("100Gbps 1000ns", "300Gbps 1000ns", Some(3), "300Gbps");
        stops("100Gbps 1000ns", "2.5Gbps 1000ns", Some(3), "2.5Gbps");
        stops(
            "400000000000.0",
            "400500000000.0",
            Some(5),
            "400500000000.0",
        );
        for delay in ["-1ns", "0ns", "infns", "NaNs", "9223373s"] {
            stops("1000ns", delay, Some(3), delay);
        }
        stops("1000ns 0", "1000ns 0.1", Some(3), "0.1");
        stops("1000ns 0", "1000ns", Some(3), "0 3 100Gbps 1000ns");
    }
}
