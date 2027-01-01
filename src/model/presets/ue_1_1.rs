#![doc = include_str!("ue-1.1.md")]

use super::{Source, uet_htsim_65ea315};
use crate::kernel::Duration;
use crate::model::cbfc::{Cbfc, CreditLimit};
use crate::model::classes::Classes;
use crate::model::port::{MarkAt, Marking, Speed};
use crate::model::uet::{nscc, rccc};

/// the specification
pub const SOURCE: Source = Source {
    name: "ue-1.1",
    title: "Ultra Ethernet Specification v1.1, Ultra Ethernet Consortium, October 12, 2026",
    link: "https://ultraethernet.org/",
    notes: include_str!("ue-1.1.md"),
};

/// over which a switch takes the rates of its ports for CSIG
pub const CSIG_INTERVAL: Duration = Duration::from_ns(102_400);

/// credit-based flow control. the credits are a matter of the buffer behind the link
pub const fn cbfc(classes: Classes, credit_size: u32, limit: CreditLimit) -> Cbfc {
    Cbfc {
        classes,
        credit_size,
        overhead: 0,
        limit,
        cf_min_timer: 1_600,
        cc_msg_timer: Duration::from_us(10),
        latency: Duration::from_ns(50),
    }
}

/// bytes after which a receiver ACKs
pub const ACK_GEN_TRIGGER: u32 = 16 << 10;
/// the least a packet counts toward that
pub const ACK_GEN_MIN_PKT_ADD: u32 = 1 << 10;
/// times a packet is sent again after an RTO, the RTO doubled each time, before the
/// standard gives the PDC up
pub const MAX_RTO_RETX_CNT: u32 = 5;

/// the BDP of 100 Gb/s and a base RTT of 12 µs, which the constants of NSCC are given for
pub const BASE_BDP: u64 = 150_000;
/// in parts per million
pub const GAMMA: u32 = 800_000;
pub const MAX_MD_JUMP: u32 = 500_000;
pub const QA_GATE: u32 = 3;

/// bytes a link of `speed` carries in `base_rtt`. Plane_BDP, with the speed of one port
/// and the base RTT of the fabric
pub const fn bdp(speed: Speed, base_rtt: Duration) -> u64 {
    speed.bytes(base_rtt)
}

/// NSCC's defaults (Table 3-97) on a network whose slower end has links of `speed`,
/// where a packet of `mtu` bytes and its ACK take `base_rtt` on the longest path.
/// `trimming`: switches trim, so the target delay is lower and quick adapt waits for a
/// loss. what the standard leaves open is uet-htsim's
pub const fn nscc(line_rate: Speed, base_rtt: Duration, mtu: u32, trimming: bool) -> nscc::Config {
    let (packet, bdp) = (mtu as u64, bdp(line_rate, base_rtt));
    let target_qdelay = match trimming {
        true => Duration::from_ps(base_rtt.as_ps() * 3 / 4),
        false => base_rtt,
    };
    nscc::Config {
        base_rtt,
        line_rate,
        max_wnd: bdp * 3 / 2,
        target_qdelay,
        qa_threshold: match trimming {
            true => Duration::from_ps(u64::MAX),
            false => Duration::from_ps(4 * target_qdelay.as_ps()),
        },
        gamma: GAMMA,
        max_md_jump: MAX_MD_JUMP,
        fi: 5 * packet * bdp / BASE_BDP,
        fi_scale: (250_000 * bdp / BASE_BDP) as u32,
        eta: 15 * packet * bdp / (100 * BASE_BDP),
        // 4 scaling_a scaling_b MTU / target_qdelay, per second: scaling_b is the target
        // over 12 µs, so the target cancels
        alpha: 4 * packet * bdp * 1_000_000 / (12 * BASE_BDP),
        adjust_bytes: 8 * packet,
        adjust_period: base_rtt,
        qa_gate: QA_GATE,
        quick_adapt: true,
        fast_increase_below: uet_htsim_65ea315::FAST_INCREASE_BELOW,
        delay_gain: uet_htsim_65ea315::DELAY_GAIN,
        drained_delay: uet_htsim_65ea315::DRAINED_DELAY,
        average_for_invalid: false,
    }
}

/// full packets of credit in one Credit CP
pub const CREDIT_MTUS: u32 = 4;
/// of its links that a receiver gives out as credit, in percent
pub const CREDIT_RATE: u64 = 99;

/// RCCC's defaults (3.6.14) for a receiver whose links have `speed` together. with it the
/// port that faces the receiver is not to mark, and with NSCC as well the standard
/// recommends no quick adapt
pub const fn rccc(speed: Speed, base_rtt: Duration, mtu: u32) -> rccc::Config {
    let grant_size = CREDIT_MTUS * mtu / 256 * 256;
    rccc::Config {
        max_wnd: (bdp(speed, base_rtt) * 3 / 2) as u32,
        grant_size,
        grant_interval: Duration::from_ps(
            speed.time(grant_size as u64).as_ps() * 100 / CREDIT_RATE,
        ),
        splits_demand: false,
        eqds: false,
    }
}

/// ECN marking for the class of data (3.6.17): from 0.2 to 0.8 of Plane_BDP, read as
/// the packet leaves
pub const fn marking(plane_bdp: u64) -> Marking {
    Marking {
        kmin: plane_bdp / 5,
        kmax: plane_bdp * 4 / 5,
        pmax: Marking::ALWAYS,
        at: MarkAt::Dequeue,
        last_hop: true,
    }
}
