//! RCCC, receiver-credit congestion control (UE 1.1, 3.6.14), which follows EQDS (Olteanu
//! et al., NSDI 2022). a receiver gives out credit at the speed of its links, in turns to
//! all that want to send to it, and a sender spends what it was given. counts on the wire
//! are totals in units of 256 bytes that wrap: a later one makes up for one that is lost.
//! not written: a credit rate that changes (3.6.14.7)

use super::since;
use crate::kernel::Duration;
use crate::model::checks::{check_range, check_wait};
use crate::model::directory::HostId;
use crate::model::packet::Address;
use std::collections::{BTreeMap, VecDeque};

/// bytes that a count on the wire stands for
const UNIT: u32 = 256;

/// `presets::ue_1_1::rccc` gives the standard's defaults for a network
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Config {
    /// MaxWnd, in bytes: what a sender starts with before any was given, the most it asks
    /// for ahead, and the most it is given while it asks for none
    pub max_wnd: u32,
    /// bytes that one Credit CP gives, a multiple of 256
    pub grant_size: u32,
    /// from a Credit CP that gives `grant` to the next. one that gives less takes less
    pub grant_interval: Duration,
    /// a sender with something for `n` receivers asks each for an `n`th of what it could
    /// use, so that less credit is given to it than it has time to spend
    pub splits_demand: bool,
    /// EQDS, as htsim has it. it differs in 3 rules:
    /// - a sender whose packets were trimmed gets the credit to send them again before any other
    ///   gets some
    /// - what a sender had not spent of its first window when the receiver answered counts as
    ///   credit it has, so it asks for less. it cannot send with it, and loses a packet of it
    ///   each time it has no other
    /// - a sender that asks for more has a turn, even if it was given that much before
    pub eqds: bool,
}

impl Config {
    #[track_caller]
    pub(super) fn check(&self) {
        check_range("rccc.max_wnd", self.max_wnd, 1..);
        let (size, interval) = (self.grant_size, self.grant_interval);
        assert!(
            size > 0 && size.is_multiple_of(UNIT),
            "rccc.grant_size is {size}, and has to be a multiple of {UNIT}"
        );
        check_wait("rccc.grant_interval", interval);
        assert!(
            (interval.as_ps())
                .checked_mul(u64::from(size / UNIT))
                .is_some(),
            "rccc.grant_interval is {interval} with a grant_size of {size}, and the time of a part \
             of it has to fit in 64 bits"
        );
    }
}

/// Table 3-100: the credit of a PDC at its sender
#[derive(Clone, Debug)]
pub(super) struct Credit {
    /// bytes of a full packet
    mtu: u32,
    /// bytes left. below zero by less than the last packet
    left: i64,
    /// cumulative_credit
    given: u32,
    /// credit_target, as the receiver was last told
    target: u32,
    /// `left` was not given: the receiver has not answered yet
    speculating: bool,
    /// for `Config::eqds`
    unspent: i64,
}

impl Credit {
    pub fn new(config: &Config, mtu: u32) -> Credit {
        Credit {
            mtu,
            left: config.max_wnd.into(),
            given: 0,
            target: 0,
            speculating: true,
            unspent: 0,
        }
    }

    pub fn has_some(&self) -> bool {
        self.left > 0
    }

    pub fn spend(&mut self, bytes: u64) {
        self.left -= bytes as i64;
    }

    /// what was not given ends with the first answer
    pub fn answered(&mut self) {
        if std::mem::replace(&mut self.speculating, false) {
            self.unspent = self.left.max(0);
            self.left = self.left.min(0);
        }
    }

    pub fn receive(&mut self, given: u32) {
        self.answered();
        if let Some(more) = since(given, self.given) {
            self.left += i64::from(more) * i64::from(UNIT);
            self.given = given;
        }
    }

    /// computeCreditTarget, for a header that tells the receiver. `backlog`: bytes to send.
    /// `busy`: receivers its host has something for
    pub fn tell(&mut self, config: &Config, backlog: u64, busy: usize) -> u32 {
        let mut more = backlog.min(config.max_wnd.into()) as i64 - self.left;
        if config.eqds {
            more -= self.unspent;
        }
        if self.speculating || more > 0 {
            more = more.max(self.mtu.into());
        }
        if config.splits_demand {
            more /= busy as i64;
        }
        let more = more.div_euclid(UNIT.into());
        self.target = self.given.wrapping_add_signed(more as i32);
        self.target
    }

    /// what to ask for in a packet of its own: more than the receiver was told
    pub fn ask(&mut self, config: &Config, backlog: u64, busy: usize) -> Option<u32> {
        self.unspent = (self.unspent - i64::from(self.mtu)).max(0);
        let told = self.target;
        let target = self.tell(config, backlog, busy);
        since(target, told)
            .is_some_and(|more| more > 0)
            .then_some(target)
    }
}

/// Tables 3-101 and 3-102: the credit a receiver gives out
#[derive(Clone, Debug, Default)]
pub(super) struct Pacer {
    accounts: BTreeMap<HostId, Account>,
    /// with `Config::eqds`: senders with `Account::repairs`, in turn
    repairs: VecDeque<HostId>,
    /// senders that want more than they were given, in the order of their turns
    active: VecDeque<HostId>,
    /// senders that want none. some of `active` may still be here
    idle: VecDeque<HostId>,
}

#[derive(Clone, Debug)]
struct Account {
    /// credit_target, the highest
    target: u32,
    /// cumulative_credit
    given: u32,
    /// units for packets that were trimmed, not given yet
    repairs: u32,
    /// how its last packet came: port, address and entropy value
    back: (u32, Address, u32),
    /// it is in `Pacer::active`, and in `Pacer::idle`
    active: bool,
    idle: bool,
}

/// one Credit CP
pub(super) struct Grant {
    pub to: HostId,
    pub back: (u32, Address, u32),
    /// all that was given to the sender so far
    pub given: u32,
    /// until the next
    pub pause: Duration,
}

impl Pacer {
    /// `src` wants credit up to `target`. what it was given, if that is no news
    pub fn want(
        &mut self,
        src: HostId,
        target: u32,
        back: (u32, Address, u32),
        config: &Config,
    ) -> Option<u32> {
        let account = self.accounts.entry(src).or_insert(Account {
            target: 0,
            given: 0,
            repairs: 0,
            back,
            active: false,
            idle: false,
        });
        account.back = back;
        if since(target, account.target).unwrap_or(0) == 0 {
            return Some(account.given);
        }
        account.target = target;
        if !account.active && (config.eqds || since(target, account.given).unwrap_or(0) > 0) {
            account.active = true;
            self.active.push_back(src);
        }
        None
    }

    /// a packet of `src` was trimmed, after `want`. `mtu`: bytes of a full one
    pub fn trimmed(&mut self, src: HostId, mtu: u32, config: &Config) {
        if config.eqds {
            let account = self.accounts.get_mut(&src).expect("made by `want`");
            if account.repairs == 0 {
                self.repairs.push_back(src);
            }
            account.repairs += mtu.div_ceil(UNIT);
        }
    }

    /// to the sender whose turn it is. if none wants credit an idle one is given some, so
    /// that it can start at once
    pub fn grant(&mut self, config: &Config) -> Option<Grant> {
        let full = config.grant_size / UNIT;
        if let Some(to) = self.repairs.pop_front() {
            let account = self.accounts.get_mut(&to).expect("made by `want`");
            account.repairs = account.repairs.saturating_sub(full);
            if account.repairs > 0 {
                self.repairs.push_back(to);
            }
            account.given = account.given.wrapping_add(full);
            return Some(Grant {
                to,
                back: account.back,
                given: account.given,
                pause: config.grant_interval,
            });
        }
        let wants = self.active.pop_front();
        let to = wants.or_else(|| self.idle.pop_front())?;
        let account = self.accounts.get_mut(&to).expect("made by `want`");
        let mut more = full;
        if wants.is_some() {
            // none if what it got for repairs has covered it
            let wanted = since(account.target, account.given).unwrap_or(0);
            more = match wanted {
                0 => full,
                _ => wanted.min(full),
            };
            account.active = wanted > full;
            if account.active {
                self.active.push_back(to);
            } else if !std::mem::replace(&mut account.idle, true) {
                self.idle.push_back(to);
            }
        }
        account.given = account.given.wrapping_add(more);
        if wants.is_none() {
            let ahead = since(account.given, account.target).unwrap_or(0);
            account.idle = ahead < config.max_wnd / UNIT;
            if account.idle {
                self.idle.push_back(to);
            }
        }
        let pause = config.grant_interval.as_ps() * u64::from(more) / u64::from(full);
        Some(Grant {
            to,
            back: account.back,
            given: account.given,
            pause: Duration::from_ps(pause.max(1)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::SwitchId;

    const MTU: u32 = 4_096;
    const CONFIG: Config = Config {
        max_wnd: 32_768,
        grant_size: 16_384,
        grant_interval: Duration::from_us(1),
        splits_demand: false,
        eqds: false,
    };
    /// 16 units a turn, and a first window of 128
    const EQDS: Config = Config {
        eqds: true,
        grant_size: 4_096,
        ..CONFIG
    };
    const BACK: (u32, Address, u32) = (0, Address::new(SwitchId(0), 0), 0);

    /// who, all it was given, and nanoseconds until the next
    fn grants(pacer: &mut Pacer, count: usize) -> Vec<(u32, u32, u64)> {
        let grants = (0..count).map_while(|_| pacer.grant(&CONFIG));
        let row = |grant: Grant| (grant.to.0, grant.given, grant.pause.as_ps() / 1_000);
        grants.map(row).collect()
    }

    /// 64 units a turn. a sender that wants less gets less, and the next comes sooner. then
    /// each idle one gets 32,768 bytes, 128 units, more than it asked for
    #[test]
    fn credit_goes_round() {
        let mut pacer = Pacer::default();
        for (sender, target) in [(1, 16), (2, 64), (3, 144)] {
            assert_eq!(pacer.want(HostId(sender), target, BACK, &CONFIG), None);
        }
        assert_eq!(pacer.want(HostId(2), 64, BACK, &CONFIG), Some(0));
        assert_eq!(
            grants(&mut pacer, 5),
            [
                (1, 16, 250),
                (2, 64, 1_000),
                (3, 64, 1_000),
                (3, 128, 1_000),
                (3, 144, 250)
            ]
        );
        assert_eq!(
            grants(&mut pacer, 3),
            [(1, 80, 1_000), (2, 128, 1_000), (3, 208, 1_000)]
        );
        // it was given 80 already
        pacer.want(HostId(1), 80, BACK, &CONFIG);
        assert_eq!(
            grants(&mut pacer, 9),
            [
                (1, 144, 1_000),
                (2, 192, 1_000),
                (3, 272, 1_000),
                (1, 208, 1_000)
            ]
        );
        pacer.want(HostId(2), 200, BACK, &CONFIG);
        assert_eq!(grants(&mut pacer, 1), [(2, 200, 125)]);
    }

    /// a sender with a trimmed packet is given a full packet before the others, and more turns
    /// if it lost more
    #[test]
    fn repairs_go_first() {
        let mut pacer = Pacer::default();
        for sender in 1..=2 {
            pacer.want(HostId(sender), 32, BACK, &EQDS);
        }
        for _ in 0..2 {
            pacer.trimmed(HostId(2), MTU, &EQDS);
        }
        let to = std::iter::from_fn(|| pacer.grant(&EQDS)).take(5);
        let to: Vec<_> = to.map(|grant| (grant.to.0, grant.given)).collect();
        assert_eq!(to, [(2, 16), (2, 32), (1, 16), (2, 48), (1, 32)]);
    }

    /// 8 turns ahead of what it asked for an idle sender gets no more. with EQDS it has 2 more
    /// each time it asks, one of them as an idle one
    #[test]
    fn asking_earns_a_turn() {
        for (config, turns) in [(CONFIG, 0), (EQDS, 2)] {
            let config = Config {
                grant_size: 4_096,
                ..config
            };
            let mut pacer = Pacer::default();
            pacer.want(HostId(1), 16, BACK, &config);
            let mut given = || std::iter::from_fn(|| pacer.grant(&config)).count();
            assert_eq!(given(), 1 + 8);
            pacer.want(HostId(1), 17, BACK, &config);
            assert_eq!(std::iter::from_fn(|| pacer.grant(&config)).count(), turns);
        }
    }

    /// with EQDS the rest of the first window counts, and goes packet by packet
    #[test]
    fn the_first_window_counts() {
        let mut credit = Credit::new(&EQDS, MTU);
        let backlog = 1 << 20;
        credit.spend(4_096);
        assert_eq!(credit.tell(&EQDS, backlog, 1), 16);
        credit.receive(16);
        assert_eq!((credit.left, credit.unspent), (4_096, 7 * 4_096));
        assert_eq!(credit.tell(&EQDS, backlog, 1), 16);
        credit.spend(4_096);
        assert_eq!(credit.tell(&EQDS, backlog, 1), 32);
        assert_eq!(credit.ask(&EQDS, backlog, 1), Some(48));
        assert_eq!(credit.unspent, 6 * 4_096);
    }

    /// a sender spends its first window, and what is left of it goes with the first answer
    #[test]
    fn a_sender_asks_for_what_it_spends() {
        let mut credit = Credit::new(&CONFIG, MTU);
        let backlog = 1 << 20;
        for sent in 1..=3 {
            credit.spend(4_096);
            assert_eq!(credit.tell(&CONFIG, backlog, 1), 16 * sent);
        }
        assert!(credit.has_some());
        credit.receive(16);
        assert_eq!(credit.left, 4_096);
        // the window ahead of what it was given
        assert_eq!(credit.tell(&CONFIG, backlog, 1), 16 + 112);
        // an older one, that was overtaken
        credit.receive(8);
        assert_eq!(credit.left, 4_096);
        assert_eq!(credit.ask(&CONFIG, backlog, 1), None);
        // the last bytes are asked for as a full packet
        credit.spend(4_096);
        assert_eq!(credit.tell(&CONFIG, 100, 1), 16 + 16);
        assert_eq!(credit.tell(&CONFIG, 0, 1), 16);
    }

    #[test]
    fn counts_wrap() {
        let mut credit = Credit::new(&CONFIG, MTU);
        credit.answered();
        credit.given = u32::MAX - 7;
        assert_eq!(credit.tell(&CONFIG, 1 << 20, 1), 120);
        credit.receive(8);
        assert_eq!(credit.left, 16 * 256);
        let mut pacer = Pacer::default();
        pacer.want(HostId(1), 1, BACK, &CONFIG);
        pacer.accounts.get_mut(&HostId(1)).unwrap().given = u32::MAX - 7;
        assert_eq!(grants(&mut pacer, 1), [(1, 1, 140)]);
    }
}
