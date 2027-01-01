#![doc = include_str!("ns3-datacenter-4dd55d8.md")]

use super::{Source, abm_2022};
use crate::kernel::Duration;
use crate::model::Rate;
use crate::model::buffer::{Alpha, Buffer, Pfc, Xoff};
use crate::model::classes::Classes;
use crate::model::port::{MarkAt, Marking};
use crate::model::program::abm;
use crate::model::roce::{Config, dcqcn, dctcp, hpcc, powertcp, timely};
use crate::model::tcp::{self, Header, Recovery};
use std::sync::Arc;

/// the simulator
pub const SOURCE: Source = Source {
    name: "ns3-datacenter-4dd55d8",
    title: "ns3-datacenter at commit 4dd55d8, the simulator of PowerTCP and ABM",
    link: "https://github.com/inet-tub/ns3-datacenter/tree/4dd55d8",
    notes: include_str!("ns3-datacenter-4dd55d8.md"),
};

/// payload of a full packet
pub const MSS: u32 = 1_000;
/// PPP, IPv4, UDP and the sequence number
pub const HEADER_SIZE: u32 = 48;
/// telemetry of a path in a data packet and its ACK, for HPCC and PowerTCP
pub const TELEMETRY_SIZE: u32 = 42;
/// a timestamp in a data packet, for TIMELY
pub const TIMESTAMP_SIZE: u32 = 8;
/// an ACK without telemetry, and with it
pub const ACK_SIZE: u32 = 60;
pub const TELEMETRY_ACK_SIZE: u32 = 88;

/// longest round trip of the 256 hosts of `topology-256.txt`, for a packet of `MSS` one way
pub const BASE_RTT: Duration = Duration::from_ns(28_960);
pub const MIN_RATE: Rate = Rate::mbps(100);

/// data and ACKs in one class, an ACK for every packet. `reschedule` for HPCC and
/// PowerTCP
pub const fn roce(header_size: u32, ack_size: u32, reschedule: bool) -> Config {
    Config {
        mss: MSS,
        header_size,
        ack_size,
        class: 1,
        classes: 1,
        ack_class: 1,
        ack_every: 1,
        nack_interval: Duration::from_us(500),
        cnp_with_nack: false,
        rto: None,
        irn: None,
        reschedule,
    }
}

/// `hpcc`
pub const fn hpcc(line_rate: Rate) -> hpcc::Config {
    hpcc::Config {
        line_rate,
        min_rate: MIN_RATE,
        base_rtt: BASE_RTT,
        target_utilization: 0.95,
        max_stage: 5,
        additive_increase: Rate::mbps(50),
    }
}

/// `powerInt`
pub const fn powertcp(line_rate: Rate) -> powertcp::Config {
    powertcp::Config {
        line_rate,
        min_rate: MIN_RATE,
        base_rtt: BASE_RTT,
        variant: powertcp::Variant::Telemetry,
        gain: 0.9,
        additive_increase: Rate::mbps(150),
        target_utilization: 0.95,
        min_current: 0.5,
    }
}

/// `powerDelay`
pub const fn theta_powertcp(line_rate: Rate) -> powertcp::Config {
    powertcp::Config {
        variant: powertcp::Variant::Delay,
        gain: 0.7,
        target_utilization: 1.05,
        ..powertcp(line_rate)
    }
}

/// `timely`
pub const fn timely(line_rate: Rate) -> timely::Config {
    timely::Config {
        line_rate,
        min_rate: MIN_RATE,
        gain: 0.875,
        decrease_factor: 0.8,
        low_rtt: Duration::from_us(50),
        high_rtt: Duration::from_us(500),
        min_rtt: Duration::from_us(20),
        additive_increase: Rate::mbps(50),
        hyper_increase: Rate::mbps(100),
        hyper_after: 5,
        window_rtt: Some(BASE_RTT),
    }
}

/// `dcqcn`
pub const fn dcqcn(line_rate: Rate) -> dcqcn::Config {
    dcqcn::Config {
        line_rate,
        min_rate: MIN_RATE,
        gain: 0.003_906_25,
        alpha_interval: Duration::from_us(1),
        cut: dcqcn::Cut::Every(Duration::from_us(4)),
        clamp_target: false,
        increase_timer: Duration::from_us(900),
        byte_counter: None,
        fast_recovery_steps: 1,
        additive_increase: Rate::mbps(50),
        hyper_increase: Rate::mbps(100),
        window_rtt: Some(BASE_RTT),
    }
}

/// `dctcp`
pub const fn dctcp(line_rate: Rate) -> dctcp::Config {
    dctcp::Config {
        line_rate,
        min_rate: MIN_RATE,
        gain: 0.003_906_25,
        additive_increase: Rate::mbps(1_000),
        window_rtt: Some(BASE_RTT),
    }
}

/// at a port of 25, 50, 100 Gb/s and so on
pub const fn marking(gbps: u64) -> Marking {
    Marking {
        kmin: 4_000 * gbps,
        kmax: 16_000 * gbps,
        pmax: 200_000,
        at: MarkAt::Dequeue,
        last_hop: true,
    }
}

/// 4 MiB and `headroom` bytes for what comes after a pause
pub const fn buffer(headroom: u64) -> Buffer {
    Buffer {
        pfc: Some(Pfc {
            classes: Classes::of(&[1]),
            xoff: Xoff::Free(Alpha::new(1, 8)),
            xon_offset: 0,
        }),
        ..Buffer::new((4 << 20) + headroom)
    }
}

/// `ActiveBufferManagement`, for TCP with ACKs in class 0 and data in class 1
pub fn abm() -> abm::Config<Header> {
    abm::Config {
        alphas: Arc::new([Alpha::new(1, 1), Alpha::new(1, 2)]),
        unscheduled_alpha: Alpha::new(1_024, 1),
        congested: |queued, _| queued.min(28_000) * 1_024 / 28_000,
        ..abm_2022::abm()
    }
}

/// `TcpSocketBase` in `examples/ABM`, for the same classes
pub const TCP: tcp::Config = tcp::Config {
    mss: 1_400,
    header_size: 66,
    initial_window: 46,
    recovery: Recovery::Sack,
    class: 1,
    ..tcp::Config::new(Duration::from_ms(10))
};
