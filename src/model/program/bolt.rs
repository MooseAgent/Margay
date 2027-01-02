//! the switches of Bolt (Arslan et al., NSDI 2023), algorithms 1 and 3 of the paper. a packet
//! that finds a queue at its port makes the switch notify the sender at once (sub-RTT control).
//! other packets keep the flag that lets a window grow as long as there is a token for them:
//! one for each packet that ends a flow (proactive ramp-up), and one for each full packet that
//! the link could have sent on top (supply matching)

use super::{Asic, Descriptor, Events, Program};
use crate::kernel::Time;
use crate::model::checks::{check_class, check_control};
use crate::model::packet::Packet;
use crate::model::roce::{self, bolt};
use std::convert::Infallible;

#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// CCTHRESH: a queue of this many bytes is congestion
    pub congestion_threshold: u64,
    /// bytes of a full packet
    pub mtu: u32,
    pub notification_size: u32,
    pub notification_class: u8,
    pub proactive_ramp_up: bool,
    pub supply_matching: bool,
}

#[derive(Clone, Debug)]
pub struct Bolt {
    config: Config,
    ports: Vec<Tokens>,
}

#[derive(Clone, Copy, Default, Debug)]
struct Tokens {
    /// pru_token
    ramp_up: u64,
    /// sm_token as time on the link. negative after a burst
    supply: i64,
    /// last_sm_time
    last: Time,
}

impl Bolt {
    #[track_caller]
    pub fn new(config: Config) -> Bolt {
        check_control("mtu", config.mtu);
        check_control("notification_size", config.notification_size);
        check_class("notification_class", config.notification_class);
        Bolt {
            config,
            ports: Vec::new(),
        }
    }
}

type Header = roce::Header<bolt::Header>;

impl Program<Header> for Bolt {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();
    const SELECTS_NEXT_HOPS: bool = false;
    const READS_ENTROPY: bool = false;
    const DUPLICATES_PACKETS: bool = false;

    fn ingress<X: Asic<Header, Self>>(&mut self, _: u32, mut packet: Descriptor, asic: &mut X) {
        let Some(port) = asic.route(&mut packet) else {
            return asic.unroutable(packet);
        };
        let config = self.config;
        self.ports.resize(asic.ports() as usize, Tokens::default());
        let tokens = &mut self.ports[port as usize];
        let now = asic.now();
        let out = asic.port(port);
        let (speed, queue) = (out.speed(), out.queue_length());
        let (sender, receiver, bytes) = (packet.src(), packet.dst(), packet.bytes());
        let mut notification = None;
        if let Some(header) = asic.header(&packet)
            && header.is_data()
        {
            let token = speed.time(config.mtu.into()).as_ps() as i64;
            let demand = speed.time(bytes.into()).as_ps() as i64;
            let supply = (now - tokens.last).as_ps() as i64 - demand;
            tokens.supply = tokens.supply.saturating_add(supply).min(token);
            tokens.last = now;
            let bolt = &mut header.telemetry;
            if queue >= config.congestion_threshold {
                if !bolt.dec {
                    (bolt.dec, bolt.inc) = (true, false);
                    let queue = u32::try_from(queue).unwrap_or(u32::MAX);
                    notification = Some(header.notification(bolt::Header {
                        congestion: Some((queue, speed)),
                        ..bolt::Header::default()
                    }));
                }
            } else if bolt.last {
                tokens.ramp_up += u64::from(!bolt.first && config.proactive_ramp_up);
            } else if bolt.inc {
                if tokens.ramp_up > 0 {
                    tokens.ramp_up -= 1;
                } else if config.supply_matching && tokens.supply >= token {
                    tokens.supply -= token;
                } else {
                    bolt.inc = false;
                }
            }
        }
        if let Some(header) = notification {
            asic.originate(Packet {
                class: config.notification_class,
                ..Packet::new(sender, receiver, config.notification_size, header)
            });
        }
        asic.send(port, packet);
    }
}
