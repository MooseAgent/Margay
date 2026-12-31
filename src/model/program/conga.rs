//! CONGA (Alizadeh et al., SIGCOMM 2014), for two tiers. each port estimates its load. a
//! packet collects the highest load on its way from the first leaf to the last, which keeps
//! it and tells the first one on a packet that goes back. so a leaf knows the load of every
//! path to every other leaf, and a flowlet takes the least loaded

use super::flowlet::FlowletTable;
use super::{Asic, Descriptor, Events, Hop, Program};
use crate::kernel::{Duration, Time};
use crate::model::packet::SwitchId;
use crate::model::port::Speed;
use std::collections::BTreeMap;
use std::convert::Infallible;

/// `presets::conga_2014` has the paper's
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Config {
    /// Tdre: how often a port forgets a share of the bytes it counted
    pub period: Duration,
    /// alpha: that share, in parts per million
    pub share: u32,
    /// Q: bits of a load on the wire
    pub bits: u32,
    /// a load of which nothing was heard for this long counts as 0
    pub age: Duration,
}

/// discounting rate estimator (DRE): a sum of bytes that goes toward rate times `period`
/// over `share`
#[derive(Clone, Copy, Default, Debug)]
pub struct Dre {
    config: Config,
    bytes: u64,
    /// periods from time zero to when `bytes` was right
    periods: u64,
}

impl Dre {
    fn new(config: Config) -> Dre {
        Dre {
            config,
            ..Dre::default()
        }
    }

    fn bytes(&self, now: Time) -> u64 {
        let kept = 1_000_000 - u64::from(self.config.share);
        let passed = now.as_ps() / self.config.period.as_ps() - self.periods;
        let (mut bytes, mut left) = (self.bytes, passed);
        while left > 0 && bytes > 0 {
            bytes = bytes * kept / 1_000_000;
            left -= 1;
        }
        bytes
    }

    fn add(&mut self, now: Time, bytes: u32) {
        self.bytes = self.bytes(now) + u64::from(bytes);
        self.periods = now.as_ps() / self.config.period.as_ps();
    }

    /// of a link of `speed`: from 0 to 2^Q - 1
    fn load(&self, now: Time, speed: Speed) -> u8 {
        let config = self.config;
        // what a busy link has: its bytes in `period`, over `share`
        let busy = u128::from(config.period.as_ps()) * 1_000_000;
        let time = u128::from(speed.time(self.bytes(now)).as_ps()) * u128::from(config.share);
        ((time << config.bits) / busy).min((1 << config.bits) - 1) as u8
    }
}

/// what CONGA adds to a packet between two leaves. ports are named by their number at the
/// leaf that a load is of
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Header {
    /// LBTag: the uplink it took
    uplink: u16,
    /// CE: the highest load on its way, beyond the first leaf
    load: u8,
    /// it has left the first leaf
    left: bool,
    /// FB_LBTag and FB_Metric: the load on the way here from one of the uplinks of the leaf
    /// it goes to
    feedback: Option<(u16, u8)>,
}

#[derive(Clone, Copy, Debug)]
struct Heard {
    load: u8,
    at: Time,
    /// the other leaf was not told yet
    news: bool,
}

/// by uplink
type Loads = Vec<Option<Heard>>;

fn hear(loads: &mut Loads, uplink: u16, load: u8, at: Time) {
    let uplink = usize::from(uplink);
    loads.resize(loads.len().max(uplink + 1), None);
    loads[uplink] = Some(Heard {
        load,
        at,
        news: true,
    });
}

#[derive(Clone, Debug)]
pub struct Conga {
    config: Config,
    flowlets: FlowletTable,
    /// Congestion-To-Leaf: per other leaf, of the paths there by uplink of this one
    to: BTreeMap<SwitchId, Loads>,
    /// Congestion-From-Leaf: per other leaf, of the paths from there by uplink of that one,
    /// and whose turn it is to be told
    from: BTreeMap<SwitchId, (Loads, usize)>,
}

impl Conga {
    pub fn new(config: Config, flowlets: FlowletTable) -> Conga {
        Conga {
            config,
            flowlets,
            to: BTreeMap::new(),
            from: BTreeMap::new(),
        }
    }

    /// the next load to tell `leaf`: in turns, news first
    fn feedback(&mut self, leaf: SwitchId, now: Time) -> Option<(u16, u8)> {
        let age = self.config.age;
        let (loads, turn) = self.from.get_mut(&leaf)?;
        let order = (*turn..loads.len()).chain(0..*turn);
        let mut known =
            order.filter(|uplink| loads[*uplink].is_some_and(|heard| now - heard.at <= age));
        let first = known.next()?;
        let news = |uplink: &usize| loads[*uplink].is_some_and(|heard| heard.news);
        let uplink = std::iter::once(first)
            .chain(known)
            .find(news)
            .unwrap_or(first);
        *turn = (uplink + 1) % loads.len();
        let heard = loads[uplink].as_mut().expect("it is known");
        heard.news = false;
        Some((uplink as u16, heard.load))
    }

    /// sends a packet from a host here to another leaf
    fn depart<H, X: Asic<H, Conga>>(
        &mut self,
        mut packet: Descriptor<Option<Header>>,
        asic: &mut X,
    ) {
        let (now, dst) = (asic.now(), packet.dst());
        let feedback = self.feedback(dst.switch(), now);
        let (age, to) = (self.config.age, self.to.get(&dst.switch()));
        let port = self.flowlets.port(&packet, asic, |asic, before| {
            let hops = asic.next_hops(dst).to_vec();
            let mut load = |port: u32| {
                let speed = asic.port(port).speed();
                let here = asic.registers(port).load(now, speed);
                let beyond = to.and_then(|loads| *loads.get(port as usize)?);
                here.max(beyond.map_or(
                    0,
                    |heard| if now - heard.at <= age { heard.load } else { 0 },
                ))
            };
            let loads: Vec<_> = hops.into_iter().map(|port| (port, load(port))).collect();
            let least = loads.iter().map(|(_, load)| *load).min().unwrap_or(0);
            let best = loads.iter().filter(|(_, load)| *load == least);
            let best: Vec<_> = best.map(|(port, _)| *port).collect();
            match before.filter(|port| best.contains(port)) {
                Some(port) => port,
                None => best[asic.random().below(best.len() as u64) as usize],
            }
        });
        packet.shim = Some(Header {
            uplink: port as u16,
            load: 0,
            left: false,
            feedback,
        });
        asic.send(port, packet);
    }
}

impl<H> Program<H> for Conga {
    /// none before the first leaf, nor between two hosts of one leaf
    type Shim = Option<Header>;
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = Dre;

    const EVENTS: Events = Events::NONE.ingress().egress();

    fn registers(&self, _: SwitchId, _: u32) -> Dre {
        Dre::new(self.config)
    }

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor<Self::Shim>, asic: &mut X) {
        let (src, dst) = (packet.src().switch(), packet.dst().switch());
        match packet.shim {
            None if dst != asic.switch() && !asic.next_hops(packet.dst()).is_empty() => {
                self.depart(packet, asic)
            }
            Some(header) if dst == asic.switch() => {
                let (loads, _) = self.from.entry(src).or_default();
                hear(loads, header.uplink, header.load, asic.now());
                if let Some((uplink, load)) = header.feedback {
                    hear(self.to.entry(src).or_default(), uplink, load, asic.now());
                }
                asic.forward(packet);
            }
            _ => asic.forward(packet),
        }
    }

    fn egress<P: Hop<H, Self::Shim>>(dre: &mut Dre, hop: &mut P) {
        let (now, speed) = (hop.now(), hop.speed());
        let packet = hop.packet();
        dre.add(now, packet.bytes());
        if let Some(header) = &mut packet.shim
            && std::mem::replace(&mut header.left, true)
        {
            header.load = header.load.max(dre.load(now, speed));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAF: SwitchId = SwitchId(7);
    const CONFIG: Config = Config {
        period: Duration::from_us(20),
        share: 200_000,
        bits: 3,
        age: Duration::from_ms(10),
    };

    /// 10 Gb/s carry 25,000 bytes in 20 us, and 125,000 is a load of 1
    #[test]
    fn a_load_builds_up_and_fades() {
        let speed = Speed::gbps(10);
        let us = |us| Time::ZERO + Duration::from_us(us);
        let mut dre = Dre::new(CONFIG);
        dre.add(us(5), 25_000);
        assert_eq!((dre.bytes(us(5)), dre.load(us(5), speed)), (25_000, 1));
        // 0.8 x 25,000, and 25,000 more
        dre.add(us(25), 25_000);
        assert_eq!((dre.bytes(us(39)), dre.load(us(39), speed)), (45_000, 2));
        assert_eq!(dre.bytes(us(40)), 36_000);
        assert_eq!(dre.bytes(us(60)), 28_800);
        for period in 2..100 {
            dre.add(us(20 * period + 5), 25_000);
        }
        // as much as Q bits can say
        assert!(dre.bytes(us(1_999)) > 124_900);
        assert_eq!(dre.load(us(1_999), speed), 7);
        assert_eq!(dre.load(us(3_000), speed), 0);
        assert_eq!(dre.bytes(us(100_000)), 0);
    }

    #[test]
    fn news_goes_first_and_then_in_turns() {
        let mut conga = Conga::new(CONFIG, FlowletTable::new(Duration::from_us(500), 1));
        let ms = |ms| Time::ZERO + Duration::from_ms(ms);
        assert_eq!(conga.feedback(LEAF, ms(1)), None);
        let (loads, _) = conga.from.entry(LEAF).or_default();
        for (uplink, load) in [(0, 1), (2, 5), (3, 3)] {
            hear(loads, uplink, load, ms(1));
        }
        let told: Vec<_> = (0..4).map(|_| conga.feedback(LEAF, ms(2))).collect();
        assert_eq!(
            told,
            [Some((0, 1)), Some((2, 5)), Some((3, 3)), Some((0, 1))]
        );
        hear(&mut conga.from.get_mut(&LEAF).unwrap().0, 0, 2, ms(3));
        assert_eq!(conga.feedback(LEAF, ms(3)), Some((0, 2)));
        // the others are too old to tell
        assert_eq!(conga.feedback(LEAF, ms(12)), Some((0, 2)));
        assert_eq!(conga.feedback(LEAF, ms(14)), None);
    }
}
