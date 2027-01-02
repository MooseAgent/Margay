//! ExpressPass (Cho, Jang and Han, SIGCOMM 2017), as the authors' ns-2 has it. a sender asks
//! for credits, and sends one packet of data for each that arrives. switches limit the rate of
//! credits on every link, so that the data they bring fits the link the other way, and drop
//! those beyond it. a receiver paces the credits of each flow, and once an RTT sets their rate
//! by how many were dropped.
//! credits take the path of the data backwards: the entropy value of a flow is its id, and
//! routes have to be symmetric. credits go in class 0, which needs a `Shaper` at every port,
//! at those of hosts too, and all else in class 1.
//! simplified: a receiver confirms that a flow has arrived, which the paper leaves to TCP
//! above it

use super::app::ReceivedFlow;
use super::checks::{
    SHARE, check_control, check_less, check_order, check_positive, check_range, check_rate,
    check_sizes, check_wait,
};
use super::directory::HostId;
use super::host::{Flow, Nic, Transport, resolve};
use super::packet::{Address, Packet};
use super::random::Random;
use super::rate::Rate;
use crate::kernel::{Duration, Time};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

/// `presets` has those of the authors' simulator
#[derive(Clone, Copy, Debug)]
pub struct Config {
    /// payload bytes of a full packet
    pub mss: u32,
    /// header bytes of a data packet
    pub header_size: u32,
    /// bytes of the shortest data packet, and of what is neither data nor a credit
    pub control_size: u32,
    /// bytes of a credit on average, and by how many one may be shorter or longer
    pub credit_size: u32,
    pub credit_spread: u32,
    /// the highest rate of a flow's credits: the data they bring fills the link
    pub max_rate: Rate,
    /// first rate of a flow, as a share of `max_rate`. one of fewer than `alpha_packets`
    /// begins as much slower as it is shorter
    pub alpha: f64,
    pub alpha_packets: u32,
    /// aggressiveness factor: the share of the way to `max_rate` that the rate goes in an RTT
    /// without loss. it grows by `w_step` in every further one, and halves in one with loss
    pub w_init: f64,
    pub w_min: f64,
    pub w_max: f64,
    pub w_step: f64,
    /// share of the credits dropped that is no reason to slow down, for a flow of rate 0. at
    /// `max_rate` it is 0, and in between in proportion
    pub target_loss: f64,
    /// the time to the next credit is up to this share of itself shorter or longer
    pub jitter: f64,
    /// until a request without credits, or a NACK without data, is sent again
    pub rto: Duration,
}

/// header of an ExpressPass packet. `flow` is `Flow::id`, and bytes count from 0
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Header {
    /// CREDIT_REQUEST
    Request {
        flow: u32,
        /// `Flow::size`, and the bytes of it not sent yet
        size: u64,
        left: u64,
        /// how often the sender has stopped
        round: u32,
        /// when the flow was started
        start: Time,
        /// `Flow::tag`
        tag: u64,
    },
    Credit {
        flow: u32,
        /// credits of the flow count from 0
        number: u32,
        /// of the request it answers. those of an earlier one may still be on their way when
        /// a sender asks again, and the request can get lost
        round: u32,
        sent: Time,
    },
    Data {
        flow: u32,
        offset: u64,
        payload: u32,
        /// of the credit that let it go
        number: u32,
        sent: Time,
    },
    /// CREDIT_STOP. all bytes before `offset` have been sent. of the `round` that it ends
    Stop { flow: u32, offset: u64, round: u32 },
    /// the byte at `offset` is missing, and none after it is kept
    Nack { flow: u32, offset: u64 },
    /// answers a `Stop` once the flow has arrived
    Arrived { flow: u32 },
}

/// written by a receiver when every byte of a flow has arrived
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Completion {
    pub flow: u32,
    pub src: HostId,
    pub size: u64,
    /// flow completion time: from `Transport::start` at the sender to the last arrival
    pub fct: Duration,
}

#[derive(Clone, Hash)]
#[non_exhaustive]
pub enum Timer {
    /// a receiver sends the credit of this number
    Credit(FlowKey, u32),
    /// a receiver has sent a NACK for this byte
    Nack(FlowKey, u64),
    /// a sender has sent the request or stop of this number, for the flow of this id
    Asked(u32, u32),
}

/// names a flow at its receiver: its sender, and `Flow::id`
type FlowKey = (Address, u32);

/// ExpressPass at one host
#[derive(Clone)]
pub struct ExpressPass {
    config: Config,
    random: Random,
    /// by `Flow::id`, until they have arrived
    sending: BTreeMap<u32, Sending>,
    /// by sender and `Flow::id`, until they have arrived
    receiving: BTreeMap<FlowKey, Receiving>,
    /// flows that have, of which copies can come
    complete: BTreeSet<FlowKey>,
    wasted: u64,
}

#[derive(Clone)]
struct Sending {
    flow: Flow,
    dst: Address,
    next: u64,
    /// each byte has gone at least once
    sent_all: bool,
    state: State,
    /// requests and stops sent, and of these the stops
    asked: u32,
    round: u32,
    /// credits since `since`, for the early stop
    credits: u64,
    /// when the request went, and then when the current RTT began
    since: Time,
    rtt: Duration,
    start: Time,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Requested,
    Credited,
    Stopped,
}

#[derive(Clone)]
struct Receiving {
    size: u64,
    tag: u64,
    /// all before it have arrived
    until: u64,
    start: Time,
    /// credits are sent
    open: bool,
    round: u32,
    /// a NACK is out for `until`
    nacked: bool,
    /// number of the next credit to send, and of the one after the last heard of
    next: u32,
    heard: u32,
    /// from a credit to its data, smoothed
    rtt: Option<Duration>,
    feedback: Feedback,
}

/// the rate of a flow's credits
#[derive(Clone)]
struct Feedback {
    rate: Rate,
    w: f64,
    /// the last RTT had no loss
    grows: bool,
    /// credits of this RTT: those heard of, and dropped
    heard: u32,
    dropped: u32,
    since: Time,
}

impl Feedback {
    /// of a flow with `left` bytes to send
    fn new(config: &Config, left: u64, now: Time) -> Feedback {
        let packets = left.div_ceil(config.mss.into()) as f64;
        let share = (packets / f64::from(config.alpha_packets)).min(1.0);
        Feedback {
            rate: config.max_rate.times(config.alpha * share),
            w: config.w_init,
            grows: false,
            heard: 0,
            dropped: 0,
            since: now,
        }
    }

    /// once an RTT, before a credit is sent
    fn update(&mut self, config: &Config, now: Time, rtt: Duration) {
        let took = now - self.since;
        if took < rtt || self.heard == 0 {
            return;
        }
        let (max, credit) = (config.max_rate, u64::from(config.credit_size));
        let target = config.target_loss * (1.0 - self.rate.0 as f64 / max.0 as f64);
        let all = f64::from(self.heard + self.dropped);
        if f64::from(self.dropped) > target * all {
            let through = Rate::per(credit * u64::from(self.heard), took);
            self.rate = self.rate.min(through.times(1.0 + target));
            self.w = (self.w / 2.0).max(config.w_min);
            self.grows = false;
        } else {
            if self.grows {
                self.w = (self.w + config.w_step).min(config.w_max);
            }
            self.grows = true;
            let more = (max.0 - self.rate.0) as f64 * self.w;
            self.rate = self.rate.plus(Rate(more as u64));
        }
        self.rate = self.rate.min(max).max(Rate::per(credit, rtt));
        (self.heard, self.dropped, self.since) = (0, 0, now);
    }
}

impl ExpressPass {
    /// `random`: the stream this host draws the sizes of credits and their jitter from
    #[track_caller]
    pub fn new(config: Config, random: Random) -> ExpressPass {
        check_sizes(config.mss, config.header_size);
        check_control("control_size", config.control_size);
        check_control("credit_size", config.credit_size);
        let (size, spread) = (config.credit_size, config.credit_spread);
        check_less(("credit_spread", spread), ("credit_size", size));
        check_control("credit_size with credit_spread", size + spread);
        check_rate("max_rate", config.max_rate);
        check_positive("alpha", config.alpha);
        check_range("alpha", config.alpha, ..=1.0);
        check_range("w_min", config.w_min, SHARE);
        check_range("w_max", config.w_max, SHARE);
        check_order(("w_min", config.w_min), ("w_init", config.w_init));
        check_order(("w_init", config.w_init), ("w_max", config.w_max));
        check_range("w_step", config.w_step, SHARE);
        check_range("target_loss", config.target_loss, SHARE);
        check_range("jitter", config.jitter, SHARE);
        check_wait("rto", config.rto);
        ExpressPass {
            config,
            random,
            sending: BTreeMap::new(),
            receiving: BTreeMap::new(),
            complete: BTreeSet::new(),
            wasted: 0,
        }
    }

    /// bytes of a flow from `src` that have arrived, until all have
    pub fn rcv_nxt(&self, src: Address, flow: u32) -> Option<u64> {
        Some(self.receiving.get(&(src, flow))?.until)
    }

    /// credits that came to this host and found nothing to send
    pub fn wasted_credits(&self) -> u64 {
        self.wasted
    }

    fn control<N: Nic<ExpressPass>>(&self, to: Address, flow: u32, header: Header, nic: &mut N) {
        let packet = Packet {
            entropy: flow,
            class: 1,
            ..Packet::new(to, nic.address(0), self.config.control_size, header)
        };
        nic.send(0, packet);
    }

    /// asks for credits
    fn request<N: Nic<ExpressPass>>(&mut self, id: u32, nic: &mut N) {
        let sending = self.sending.get_mut(&id).expect("not arrived");
        sending.state = State::Requested;
        sending.since = nic.now();
        sending.asked += 1;
        let request = Header::Request {
            flow: id,
            size: sending.flow.size,
            left: sending.flow.size - sending.next,
            round: sending.round,
            start: sending.start,
            tag: sending.flow.tag,
        };
        nic.timer(self.config.rto, Timer::Asked(id, sending.asked));
        let dst = sending.dst;
        self.control(dst, id, request, nic);
    }

    /// wants no more credits
    fn stop<N: Nic<ExpressPass>>(&mut self, id: u32, nic: &mut N) {
        let sending = self.sending.get_mut(&id).expect("not arrived");
        let stop = Header::Stop {
            flow: id,
            offset: sending.next,
            round: sending.round,
        };
        sending.state = State::Stopped;
        sending.asked += 1;
        sending.round += 1;
        // credits on their way let the rest go. all but the first stop only ask for `Arrived`
        let wait = match sending.next < sending.flow.size {
            true => sending.rtt.times(2),
            false => self.config.rto,
        };
        nic.timer(wait, Timer::Asked(id, sending.asked));
        let dst = sending.dst;
        self.control(dst, id, stop, nic);
    }

    /// a credit for flow `id` lets one packet go. false if there is no such flow
    fn credited<N: Nic<ExpressPass>>(
        &mut self,
        id: u32,
        (number, round, sent): (u32, u32, Time),
        nic: &mut N,
    ) -> bool {
        let (now, mss) = (nic.now(), u64::from(self.config.mss));
        let Some(sending) = self.sending.get_mut(&id) else {
            return false;
        };
        if sending.state == State::Requested && sending.round == round {
            sending.state = State::Credited;
            sending.rtt = now - sending.since;
            sending.since = now;
        }
        sending.credits += 1;
        let payload = (sending.flow.size - sending.next).min(mss) as u32;
        if payload > 0 {
            let data = Header::Data {
                flow: id,
                offset: sending.next,
                payload,
                number,
                sent,
            };
            let bytes = (payload + self.config.header_size).max(self.config.control_size);
            let packet = Packet {
                entropy: id,
                class: 1,
                ..Packet::new(sending.dst, nic.address(0), bytes, data)
            };
            nic.send(0, packet);
            sending.next += u64::from(payload);
        } else {
            self.wasted += 1;
        }
        let left = (sending.flow.size - sending.next).div_ceil(mss);
        sending.sent_all |= left == 0;
        let mut enough = left == 0;
        if !enough && now - sending.since >= sending.rtt {
            // as many again are on their way
            enough = sending.credits >= left;
            (sending.credits, sending.since) = (0, now);
        }
        if enough && sending.state == State::Credited {
            self.stop(id, nic);
        }
        true
    }

    /// all of flow `id` from `offset` goes again
    fn go_back<N: Nic<ExpressPass>>(&mut self, id: u32, offset: u64, nic: &mut N) {
        if let Some(sending) = self.sending.get_mut(&id) {
            sending.next = sending.next.min(offset);
            if sending.state == State::Stopped {
                self.request(id, nic);
            }
        }
    }

    /// a sender asks for credits, for the first time or once more
    fn requested<N: Nic<ExpressPass>>(
        &mut self,
        key: FlowKey,
        (size, left, tag): (u64, u64, u64),
        (round, start): (u32, Time),
        nic: &mut N,
    ) {
        let feedback = Feedback::new(&self.config, left, nic.now());
        let flow = match self.receiving.entry(key) {
            Entry::Occupied(flow) => flow.into_mut(),
            // one that is not here after a stop has arrived
            Entry::Vacant(_) if round > 0 || self.complete.contains(&key) => {
                return self.control(key.0, key.1, Header::Arrived { flow: key.1 }, nic);
            }
            Entry::Vacant(new) => new.insert(Receiving {
                size,
                tag,
                until: 0,
                start,
                open: false,
                round,
                nacked: false,
                next: 0,
                heard: 0,
                rtt: None,
                feedback: feedback.clone(),
            }),
        };
        // else this request was sent again, since its credits are slow
        if round > flow.round || round == flow.round && !flow.open {
            (flow.open, flow.round, flow.feedback) = (true, round, feedback);
            self.credit(key, nic);
        }
    }

    /// sends the next credit, and sets the timer for the one after it
    fn credit<N: Nic<ExpressPass>>(&mut self, key: FlowKey, nic: &mut N) {
        let (config, now) = (&self.config, nic.now());
        let flow = self.receiving.get_mut(&key).expect("not arrived");
        if let Some(rtt) = flow.rtt {
            flow.feedback.update(config, now, rtt);
        }
        let spread = config.credit_spread;
        let more = self.random.below(u64::from(2 * spread) + 1) as u32;
        let credit = Header::Credit {
            flow: key.1,
            number: flow.next,
            round: flow.round,
            sent: now,
        };
        let packet = Packet {
            entropy: key.1,
            ..Packet::new(
                key.0,
                nic.address(0),
                config.credit_size - spread + more,
                credit,
            )
        };
        nic.send(0, packet);
        flow.next = flow.next.wrapping_add(1);
        let gap = flow.feedback.rate.time(config.credit_size.into()).as_ps() as f64;
        // from -1 to 1
        let jitter = self.random.below(1 << 32) as f64 / (1u64 << 31) as f64 - 1.0;
        let gap = (gap * (1.0 + config.jitter * jitter)) as u64;
        nic.timer(Duration::from_ps(gap.max(1)), Timer::Credit(key, flow.next));
    }

    /// data has come, by the credit `number` of the time `sent`
    fn arrive<N: Nic<ExpressPass>>(
        &mut self,
        key: FlowKey,
        (offset, payload): (u64, u32),
        (number, sent): (u32, Time),
        nic: &mut N,
    ) {
        let Some(flow) = self.receiving.get_mut(&key) else {
            return;
        };
        let dropped = number.wrapping_sub(flow.heard);
        // not if it was overtaken
        if dropped < 1 << 31 {
            flow.heard = number.wrapping_add(1);
            flow.feedback.heard += 1;
            flow.feedback.dropped += dropped;
        }
        let rtt = nic.now() - sent;
        flow.rtt = Some(flow.rtt.map_or(rtt, |smoothed| {
            Duration::from_ps((smoothed.as_ps() * 4 + rtt.as_ps()) / 5)
        }));
        if offset > flow.until {
            return self.missing(key, nic);
        }
        flow.until = flow.until.max(offset + u64::from(payload));
        flow.nacked = false;
        if flow.until == flow.size {
            let src = (nic.directory().host(key.0)).expect("a flow is from a host");
            let done = Completion {
                src,
                flow: key.1,
                size: flow.size,
                fct: nic.now().since(flow.start),
            };
            let tag = flow.tag;
            self.receiving.remove(&key);
            if N::HAS_DUPLICATES {
                self.complete.insert(key);
            }
            nic.record(|| done);
            nic.received(ReceivedFlow::new(src, key.1, tag));
        }
    }

    /// a NACK for what did not come, one at a time
    fn missing<N: Nic<ExpressPass>>(&mut self, key: FlowKey, nic: &mut N) {
        let flow = self.receiving.get_mut(&key).expect("not arrived");
        if std::mem::replace(&mut flow.nacked, true) {
            return;
        }
        let (to, flow, offset) = (key.0, key.1, flow.until);
        nic.timer(self.config.rto, Timer::Nack(key, offset));
        self.control(to, flow, Header::Nack { flow, offset }, nic);
    }
}

impl Transport for ExpressPass {
    type Header = Header;
    type Timer = Timer;
    type Record = Completion;

    const NEEDS_SYMMETRIC_ROUTES: bool = true;
    const HANDLES_INIT: bool = false;

    fn start<N: Nic<ExpressPass>>(&mut self, flow: Flow, nic: &mut N) {
        let dst = resolve(nic, 0, flow.dst);
        let sending = Sending {
            flow,
            dst,
            next: 0,
            sent_all: false,
            state: State::Requested,
            asked: 0,
            round: 0,
            credits: 0,
            since: nic.now(),
            rtt: self.config.rto,
            start: nic.now(),
        };
        self.sending.insert(flow.id, sending);
        self.request(flow.id, nic);
    }

    fn receive<N: Nic<ExpressPass>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        let from = packet.src;
        match packet.header {
            Header::Request {
                flow,
                size,
                left,
                round,
                start,
                tag,
            } => self.requested((from, flow), (size, left, tag), (round, start), nic),
            Header::Credit {
                flow,
                number,
                round,
                sent,
            } => {
                if !self.credited(flow, (number, round, sent), nic) {
                    // an old request went a long way, and began a flow that has arrived
                    self.wasted += 1;
                    let stop = Header::Stop {
                        flow,
                        offset: 0,
                        round,
                    };
                    self.control(from, flow, stop, nic);
                }
            }
            Header::Data {
                flow,
                offset,
                payload,
                number,
                sent,
            } => self.arrive((from, flow), (offset, payload), (number, sent), nic),
            Header::Stop {
                flow,
                offset,
                round,
            } => {
                let key = (from, flow);
                match self.receiving.get_mut(&key) {
                    None => self.control(from, flow, Header::Arrived { flow }, nic),
                    Some(_) if offset == 0 => _ = self.receiving.remove(&key),
                    Some(receiving) => {
                        // an old one can come after the next request
                        receiving.open &= round < receiving.round;
                        if receiving.until < offset {
                            self.missing(key, nic);
                        }
                    }
                }
            }
            Header::Nack { flow, offset } => self.go_back(flow, offset, nic),
            Header::Arrived { flow } => {
                if let Some(sending) = self.sending.remove(&flow) {
                    nic.sent(sending.flow);
                }
            }
        }
    }

    fn timer<N: Nic<ExpressPass>>(&mut self, timer: Timer, nic: &mut N) {
        match timer {
            Timer::Credit(key, number) => {
                if (self.receiving.get(&key)).is_some_and(|flow| flow.open && flow.next == number) {
                    self.credit(key, nic);
                }
            }
            Timer::Nack(key, offset) => {
                if let Some(flow) = self.receiving.get_mut(&key)
                    && flow.nacked
                    && flow.until == offset
                {
                    flow.nacked = false;
                    self.missing(key, nic);
                }
            }
            Timer::Asked(id, asked) => {
                let sending = self.sending.get(&id);
                let Some(sending) = sending.filter(|sending| sending.asked == asked) else {
                    return;
                };
                let rto = self.config.rto;
                let silent = nic.now() - sending.since >= sending.rtt + rto;
                match sending.state {
                    State::Credited if !sending.sent_all => {}
                    State::Credited if !silent => nic.timer(rto, Timer::Asked(id, asked)),
                    _ if sending.next == sending.flow.size => self.stop(id, nic),
                    // after a credit too: a flow that has arrived gets no more
                    _ => self.request(id, nic),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Speed;
    use crate::model::presets::ns2_xpass_f4e38bc::expresspass;

    /// RTTs of 100 us, by hand
    #[test]
    fn a_rate_follows_the_loss_of_credits() {
        let max = Rate(1_000_000_000);
        let config = Config {
            max_rate: max,
            ..expresspass(Speed::gbps(10))
        };
        let us = |us| Time::ZERO + Duration::from_us(us);
        let rtt = Duration::from_us(100);
        // 40 packets begin at half of the highest rate, and 4 at a tenth of that
        let begin = |bytes| Feedback::new(&config, bytes, us(0));
        assert_eq!(begin(4 * 1_460).rate, Rate(50_000_000));
        let mut flow = begin(40 * 1_460);
        assert_eq!(flow.rate, Rate(500_000_000));
        let mut after = |us, (heard, dropped)| {
            (flow.heard, flow.dropped) = (heard, dropped);
            flow.update(&config, us, rtt);
            (flow.rate.0 as f64 / 1e9, flow.w)
        };
        let near = |(rate, w): (f64, f64), want: (f64, f64)| {
            let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
            assert!(
                close(rate, want.0) && close(w, want.1),
                "{rate} {w}, {want:?}"
            );
        };
        // not before an RTT is over, nor without news
        near(after(us(99), (10, 0)), (0.5, 0.0625));
        near(after(us(100), (0, 0)), (0.5, 0.0625));
        // a sixteenth of the way up. in the RTT after, more
        near(after(us(100), (10, 0)), (0.53125, 0.0625));
        near(
            after(us(200), (10, 0)),
            (0.53125 + 0.46875 * 0.1125, 0.1125),
        );
        // 2 of 60 are fewer than the target allows: an eighth of 1 - 0.584
        near(
            after(us(300), (58, 2)),
            (0.583984375 + 0.416015625 * 0.1625, 0.1625),
        );
        // 20 of 60 are not. the rate of the 40 that came, and an eighth of 1 - 0.652 more
        let target = 0.125 * (1.0 - 0.6515869140625);
        near(
            after(us(400), (40, 20)),
            (40.0 * 672.0 / 1e5 * (1.0 + target), 0.08125),
        );
        // the first RTT without loss leaves `w` as it is
        let rate = 40.0 * 672.0 / 1e5 * (1.0 + target);
        near(
            after(us(500), (10, 0)),
            (rate + (1.0 - rate) * 0.08125, 0.08125),
        );
        // one credit an RTT at least
        near(after(us(1_600), (1, 90)), (0.00672, 0.040625));
    }
}
