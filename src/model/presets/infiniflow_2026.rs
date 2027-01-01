#![doc = include_str!("infiniflow-2026.md")]

use super::{Source, hpcc_2019};
use crate::kernel::Duration;
use crate::model::buffer::{Buffer, Pfc, Xoff};
use crate::model::cbfc::{Cbfc, CreditLimit};
use crate::model::classes::Classes;
use crate::model::port::{Queue, RoundRobin};
use crate::model::program::infiniflow;
use crate::model::roce;

/// the authors' ns-3
pub const SOURCE: Source = Source {
    name: "infiniflow-2026",
    title: "Tian et al., InfiniFlow: Decoupling Virtual Channel Scalability from Buffer \
            Requirements in Lossless Datacenter Networks, SIGCOMM 2026",
    link: "https://doi.org/10.1145/3789240.3829135",
    notes: include_str!("infiniflow-2026.md"),
};

/// of ACKs
const ACK_LANE: u8 = 1;

/// a queue for each virtual lane. lane 1 goes first, those for data take turns packet by packet
pub fn queues(lanes: u8) -> Vec<Queue> {
    let queue = |lane| Queue {
        round_robin: (lane > ACK_LANE).then_some(RoundRobin::Packet),
        ..Queue::new(u64::MAX)
    };
    (0..lanes).map(queue).collect()
}

/// lane 0 is for flow control
const fn lossless(lanes: u8) -> Classes {
    Classes::range(1..=lanes - 1)
}

/// `each`: bytes for a lane of a port. an update for every packet that leaves
pub const fn cbfc(lanes: u8, each: u32) -> Buffer {
    Buffer {
        cbfc: Some(Cbfc {
            classes: lossless(lanes),
            credit_size: 1,
            overhead: 0,
            limit: CreditLimit::PerClass(each),
            cf_min_timer: 0,
            // no packet is corrupted
            cc_msg_timer: Duration::from_us(10),
            latency: Duration::ZERO,
        }),
        ..Buffer::new(u64::MAX)
    }
}

/// `each`: bytes for a lane of a port. it pauses the far end from 2/3 of them, until 1/3 is left
pub const fn pfc(lanes: u8, each: u32) -> Buffer {
    let xoff = each as u64 * 2 / 3;
    Buffer {
        pfc: Some(Pfc {
            classes: lossless(lanes),
            xoff: Xoff::Bytes(xoff),
            xon_offset: xoff - each as u64 / 3,
        }),
        ..Buffer::new(u64::MAX)
    }
}

/// `buffer`: bytes for a port. in units of packets Qmin is 3 and Qmax 6
pub const fn infiniflow(channels: u32, buffer: u32) -> infiniflow::Config {
    let roce::Config {
        mss, header_size, ..
    } = roce();
    infiniflow::Config {
        channels,
        buffer_size: buffer,
        qmin: 3 * (mss + header_size),
        qmax: 6 * (mss + header_size),
        priority_class: ACK_LANE,
        update_size: 30,
    }
}

/// an ACK for every packet. with credits or PFC a flow names its lane, 2 or higher
pub const fn roce() -> roce::Config {
    roce::Config {
        class: ACK_LANE + 1,
        ..hpcc_2019::roce(48, 60, false, false)
    }
}
