//! TCP over two networks that take turns, a packet network and, for 180 us in every 1.4 ms, a
//! circuit (Chen et al., Time-division TCP for Reconfigurable Data Center Networks, SIGCOMM
//! 2022):
//!   cargo run --release --features mimalloc --example tdtcp_2022 [-- congestion networks weeks]
//! 16 hosts of a rack send to 16 of another. `congestion` is cubic, dctcp, retcp, retcpdyn,
//! where the switch of the rack makes room ahead of the circuit, or tdtcp: CUBIC with a
//! window for each network, and a switch that says which is there. `networks` is both,
//! bandwidth, delay-fast or delay-slow: what they differ in. prints the share of the circuit in
//! use, the goodput of all flows, the median and the 99th percentile of the time packets take from
//! switch to switch, and the median, the 90th percentile and the most of the segments sent again
//! during a circuit

mod etalon;
mod options;

use etalon::{Retcp, Testbed, Tor};
use margay::kernel::Duration;
use margay::model::presets::linux_6_18;
use margay::model::presets::tdtcp_2022::{
    BANDWIDTH, BOTH, DAY, DELAY_FAST, DELAY_SLOW, HOST_SPEED, HOSTS_PER_RACK, MARKING_THRESHOLD,
    NIGHT, RESIZE_AHEAD, RESIZED_VOQ_PACKETS, SLOTS, TCP, VOQ_PACKETS,
};
use margay::model::tcp::{Config, EcnMode};
use options::numbers;
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let word = |nth: usize, default| words.get(nth).map_or(default, String::as_str);
    let (congestion, networks) = (word(0, "tdtcp"), word(1, "both"));
    let [weeks] = numbers(words.get(2..).unwrap_or_default(), [3_000])?;
    let [circuit, packet] = match networks {
        "both" => BOTH,
        "bandwidth" => BANDWIDTH,
        "delay-fast" => DELAY_FAST,
        "delay-slow" => DELAY_SLOW,
        other => return Err(format!("no networks '{other}'").into()),
    };
    let testbed = Testbed {
        slots: SLOTS,
        night: NIGHT,
        day: DAY,
        hosts_per_rack: HOSTS_PER_RACK,
        host: HOST_SPEED,
        packet,
        circuit,
    };
    let mut tor = Tor {
        room: [(VOQ_PACKETS, usize::MAX); 2],
        ahead: Duration::ZERO,
        echo: false,
        tells: false,
    };
    let cubic = linux_6_18::CUBIC;
    let outcome = match congestion {
        "cubic" => etalon::run(testbed, (TCP, cubic), tor, weeks),
        "tdtcp" => {
            tor.tells = true;
            etalon::run(testbed, (Config { tdns: 2, ..TCP }, cubic), tor, weeks)
        }
        "dctcp" => {
            let ecn = EcnMode::Dctcp(linux_6_18::DCTCP);
            tor.room = [(VOQ_PACKETS, MARKING_THRESHOLD); 2];
            let tcp = Config { ecn, ..TCP };
            etalon::run(testbed, (tcp, linux_6_18::RENO), tor, weeks)
        }
        "retcp" | "retcpdyn" => {
            tor.echo = true;
            if congestion == "retcpdyn" {
                (tor.room[1].0, tor.ahead) = (RESIZED_VOQ_PACKETS, RESIZE_AHEAD);
            }
            etalon::run(testbed, (TCP, Retcp::default()), tor, weeks)
        }
        other => Err(format!("no congestion control '{other}'").into()),
    }?;
    println!("{outcome}");
    Ok(())
}
