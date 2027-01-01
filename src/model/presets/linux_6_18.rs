#![doc = include_str!("linux-6.18.md")]

use super::{Source, rfc_9438};
use crate::kernel::Duration;
use crate::model::paths::Repathing;
use crate::model::tcp::{
    Algorithm, Config, Dctcp, EcnMode, Increase, LinuxCubic, Reduction, Reno, RtoRule,
};

/// the kernel
pub const SOURCE: Source = Source {
    name: "linux-6.18",
    title: "Linux 6.18, net/ipv4 and include/net/tcp.h",
    link: "https://github.com/torvalds/linux/tree/v6.18",
    notes: include_str!("linux-6.18.md"),
};

/// DCTCP as `tcp_dctcp.c` and `tcp_input.c` have it
pub const DCTCP: Dctcp = Dctcp {
    shift_g: 4,
    initial_alpha: 1_024,
    reduction: Reduction::Prr,
    min_cwnd: 2,
    whole_segments: true,
};

/// TCP without DCTCP: a first window of 10 segments, a minimum RTO of 200 ms, a
/// lone segment answered after 40 ms. with `RENO` it is Linux's `reno`
pub const TCP: Config = Config {
    initial_window: 10,
    delayed_ack: Some(Duration::from_ms(40)),
    rto_rule: RtoRule::Linux,
    timer_margin: Duration::from_ms(2),
    protective_reroute: true,
    ..Config::new(Duration::from_ms(200))
};

/// `tcp_reno_cong_avoid`: growth by every segment acknowledged, and in congestion avoidance
/// by one once cwnd is, the count starting again when cwnd is reduced
pub const RENO: Algorithm = Algorithm::Reno(Reno::new(
    Increase::PerWindow {
        restart: true,
        round_up: false,
    },
    u32::MAX,
));

/// `tcp_cubic.c`
pub const CUBIC: Algorithm = Algorithm::LinuxCubic(LinuxCubic::new(rfc_9438::PARAMETERS, true));

/// TCP with DCTCP
pub const TCP_DCTCP: Config = Config {
    ecn: EcnMode::Dctcp(DCTCP),
    ..TCP
};

/// PLB (Qureshi et al., SIGCOMM 2022), for `Tcp::with_paths`. a kernel has it off unless told
pub const PLB: Repathing = Repathing {
    congestion_threshold: 500_000,
    rounds: 12,
    idle_rounds: 3,
    suspend_after_rto: Duration::from_s(60),
};
