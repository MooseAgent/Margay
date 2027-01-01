#![doc = include_str!("mrc-2026.md")]

use super::{Source, ue_1_1};
use crate::kernel::Duration;
use crate::model::paths::Spraying;
use crate::model::port::{Marking, Queue, Speed, Trimming};
use crate::model::uet::{Config, EarlyLoss, nscc};

/// the paper
pub const SOURCE: Source = Source {
    name: "mrc-2026",
    title: "Araujo et al., Resilient AI Supercomputer Networking using MRC and SRv6, 2026",
    link: "https://arxiv.org/abs/2605.04333",
    notes: include_str!("mrc-2026.md"),
};

/// payload of a full packet
pub const MSS: u32 = 4_096;
/// Ethernet, IPv6 in IPv6, UDP and RoCE headers, ICRC and FCS
pub const HEADER_SIZE: u32 = 138;
/// EVs a connection uses, over all planes
pub const EVS: u16 = 128;

/// from the last bit into a switch to its egress queue
pub const LATENCY: Duration = Duration::from_ns(600);
/// a link between a NIC and its T0 switch, with what the NIC takes at that end
pub const HOST_LINK_DELAY: Duration = Duration::from_ns(2_232);
/// a link between a T0 and a T1 switch
pub const FABRIC_LINK_DELAY: Duration = Duration::from_ns(112);

/// a full packet across a T1 and its ACK back, over ports of `port` with nothing queued
pub const fn base_rtt(port: Speed) -> Duration {
    let wire = port.time((8 + MSS + HEADER_SIZE) as u64).as_ps()
        + port.time(8 + HEADER_SIZE as u64).as_ps();
    let links = HOST_LINK_DELAY.as_ps() + FABRIC_LINK_DELAY.as_ps();
    Duration::from_ps(4 * (wire + links) + 6 * LATENCY.as_ps())
}

/// an EV that lost a packet is probed every 120 RTTs, and comes back after 3 answers in a row
pub const fn spraying(base_rtt: Duration) -> Spraying {
    Spraying::Retire {
        probes: 3,
        interval: base_rtt.times(120),
    }
}

/// its congestion control, Ultra Ethernet's, on a NIC with `planes` ports of `port`. switches trim
pub const fn nscc(planes: u16, port: Speed, base_rtt: Duration) -> nscc::Config {
    ue_1_1::nscc(port.times(planes as u64), base_rtt, MSS + HEADER_SIZE, true)
}

/// MRC where a full packet and its ACK take `base_rtt` on the longest path
pub const fn mrc(base_rtt: Duration) -> Config {
    Config {
        mss: MSS,
        header_size: HEADER_SIZE,
        class: 2,
        rtx_class: 1,
        rccc: None,
        start_psn: 0,
        ack_gen_trigger: ue_1_1::ACK_GEN_TRIGGER,
        ack_gen_min_pkt_add: ue_1_1::ACK_GEN_MIN_PKT_ADD,
        rto: base_rtt.times(10),
        rto_doublings: ue_1_1::MAX_RTO_RETX_CNT,
        early_loss: Some(EarlyLoss {
            reordering_window: base_rtt.times(5),
            tail_loss_time: base_rtt.times(10),
        }),
        probe_interval: base_rtt.times(120),
    }
}

/// ECN marking for the classes of data: Ultra Ethernet's, but not at the port that faces
/// the receiver
pub const fn marking(plane_bdp: u64) -> Marking {
    Marking {
        last_hop: false,
        ..ue_1_1::marking(plane_bdp)
    }
}

/// of a port to a T0 or T1 switch or to a NIC: control, data sent again, and data. what is
/// beyond the BDP of the plane is trimmed
pub const fn queues(port: Speed) -> [Queue; 3] {
    let bdp = port.bytes(base_rtt(port));
    let data = Queue {
        marking: Some(marking(bdp)),
        trimming: Some(Trimming {
            size: HEADER_SIZE,
            class: 0,
            newest: false,
            last_hop: true,
        }),
        ..Queue::new(bdp)
    };
    [Queue::new(u64::MAX), data, data]
}

/// RoCEv2 as the paper runs it beside MRC: 400 Gb/s, PFC and DCQCN. it gives no parameters
pub mod roce {
    use super::super::{dcqcn_2015, hpcc_2019};
    use crate::kernel::Duration;
    use crate::model::buffer::{Alpha, Buffer, Pfc, Xoff};
    use crate::model::classes::Classes;
    use crate::model::port::Marking;
    use crate::model::rate::Rate;
    use crate::model::roce::{Config, dcqcn};

    pub const ROCE: Config = Config {
        mss: super::MSS,
        header_size: 98,
        ack_size: 86,
        rto: Some(Duration::from_ms(7)),
        ..dcqcn_2015::ROCE
    };

    /// the timers of the DCQCN paper, and its additive increase at ten times its speed
    pub const DCQCN: dcqcn::Config = dcqcn::Config {
        line_rate: Rate::gbps(400),
        min_rate: Rate::mbps(100),
        additive_increase: Rate::mbps(400),
        hyper_increase: Rate::mbps(4_000),
        ..dcqcn_2015::DCQCN
    };

    /// 1.6 MB, 6.4 MB and 20%
    pub const MARKING: Marking = hpcc_2019::marking(400);

    /// a port pauses when it holds an eighth of what is free
    pub const BUFFER: Buffer = Buffer {
        pfc: Some(Pfc {
            classes: Classes::of(&[1]),
            xoff: Xoff::Free(Alpha::new(1, 8)),
            xon_offset: 2 * 4_194,
        }),
        ..Buffer::new(165_200_000)
    };
}
