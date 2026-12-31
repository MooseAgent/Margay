//! round robin: classes of a port that send by turns

use super::port::{Queue, RoundRobin};

#[derive(Clone)]
pub(super) struct Drr {
    first: usize,
    /// `first` and the classes after it: what each sends in a turn, and its deficit, in bytes
    /// or in packets
    classes: Box<[(RoundRobin, u32)]>,
    /// whose turn it is, counted from `first`
    turn: u32,
    /// all whose deficit may not be 0, one bit each, counted from `first`
    saved: u32,
}

impl RoundRobin {
    /// what a turn adds to the deficit
    fn quantum(self) -> u32 {
        match self {
            RoundRobin::Packet => 1,
            RoundRobin::Deficit(bytes) => bytes,
        }
    }

    /// what a packet takes from it
    fn cost(self, bytes: u32) -> u32 {
        match self {
            RoundRobin::Packet => 1,
            RoundRobin::Deficit(_) => bytes,
        }
    }
}

impl Drr {
    /// `None` if no class takes turns
    pub(super) fn new(queues: &[Queue]) -> Option<Drr> {
        let first = (queues.iter()).position(|queue| queue.round_robin.is_some())?;
        let turns = queues[first..].iter().map_while(|queue| queue.round_robin);
        let mut classes: Box<[_]> = turns.map(|turn| (turn, 0)).collect();
        let mut rest = queues[first + classes.len()..].iter();
        assert!(
            rest.all(|queue| queue.round_robin.is_none()),
            "classes that take turns are next to each other"
        );
        assert!(
            classes.iter().all(|(turn, _)| turn.quantum() > 0),
            "a class with a quantum of 0 never sends"
        );
        classes[0].1 = classes[0].0.quantum();
        Some(Drr {
            first,
            classes,
            turn: 0,
            saved: 1,
        })
    }

    /// the class that sends, of those with a bit in `ready`, one at least. `next`: bytes of the
    /// packet that a class sends next
    pub(super) fn pick(&mut self, ready: u32, next: impl Fn(usize) -> u32) -> usize {
        let highest = ready.trailing_zeros() as usize;
        let count = self.classes.len() as u32;
        if !(self.first..self.first + self.classes.len()).contains(&highest) {
            return highest;
        }
        let ready = ready >> self.first & u32::MAX >> (u32::BITS - count);
        let twice = u64::from(ready) << count | u64::from(ready);
        loop {
            if ready >> self.turn & 1 != 0 {
                let class = self.first + self.turn as usize;
                let (turn, deficit) = &mut self.classes[self.turn as usize];
                let cost = turn.cost(next(class));
                if cost <= *deficit {
                    *deficit -= cost;
                    return class;
                }
            }
            // the turn goes to the next that is ready. those on the way save nothing
            let after = self.turn + 1;
            let to = after + (twice >> after).trailing_zeros();
            let way = (1u64 << to) - (1 << self.turn);
            let mut skipped = self.saved & !ready & (way | way >> count) as u32;
            self.turn = to % count;
            self.saved = self.saved & !skipped | 1 << self.turn;
            while skipped != 0 {
                self.classes[skipped.trailing_zeros() as usize].1 = 0;
                skipped &= skipped - 1;
            }
            let (turn, deficit) = &mut self.classes[self.turn as usize];
            *deficit = deficit.saturating_add(turn.quantum());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Random;

    /// no turns for a class with a quantum of 0
    fn drr(quanta: &[u32]) -> Drr {
        let queue = |quantum: &u32| Queue {
            round_robin: (*quantum > 0).then_some(RoundRobin::Deficit(*quantum)),
            ..Queue::new(1)
        };
        let queues: Vec<Queue> = quanta.iter().map(queue).collect();
        Drr::new(&queues).expect("some have a quantum")
    }

    /// the bound of the paper: while both have packets, what two classes have sent in units of
    /// their quanta differs by one turn and a packet of each
    #[test]
    fn classes_send_by_their_quanta_whatever_their_packets() {
        const MAX: u32 = 9_000;
        let quanta = [0, 20_000, 1_000, 5_000];
        let (mut drr, mut dice) = (drr(&quanta), Random::new(1, 0, 0));
        let mut size = || 64 + dice.below(u64::from(MAX) - 63) as u32;
        let mut next = [(); 4].map(|()| size());
        let mut sent = [0u64; 4];
        for _ in 0..10_000 {
            let class = drr.pick(0b1110, |class| next[class]);
            sent[class] += u64::from(next[class]);
            next[class] = size();
            for (a, b) in [(1, 2), (1, 3), (2, 3)] {
                let of = |class: usize| sent[class] as f64 / f64::from(quanta[class]);
                let packet = |class: usize| f64::from(MAX) / f64::from(quanta[class]);
                let apart = (of(a) - of(b)).abs();
                assert!(apart <= 1.0 + packet(a) + packet(b), "{a} and {b}: {apart}");
            }
        }
    }

    #[test]
    fn a_class_that_cannot_send_saves_nothing() {
        let mut drr = drr(&[1_000, 1_000]);
        for _ in 0..50 {
            assert_eq!(drr.pick(0b10, |_| 1_000), 1);
        }
        let both = [(); 6].map(|()| drr.pick(0b11, |_| 1_000));
        assert_eq!(both, [0, 1, 0, 1, 0, 1]);
    }

    /// whatever its size, and beside a class that counts bytes
    #[test]
    fn a_class_can_send_a_packet_a_turn() {
        let queue = |round_robin| Queue {
            round_robin: Some(round_robin),
            ..Queue::new(1)
        };
        let queues = [
            queue(RoundRobin::Packet),
            queue(RoundRobin::Packet),
            queue(RoundRobin::Deficit(2_000)),
        ];
        let mut drr = Drr::new(&queues).expect("all take turns");
        let sizes = [60, 9_000, 1_000];
        let sent = [(); 8].map(|()| drr.pick(0b111, |class| sizes[class]));
        assert_eq!(sent, [0, 1, 2, 2, 0, 1, 2, 2]);
    }

    /// a turn that goes from class to class, and adds the quantum of each
    fn by_steps(drr: &mut Drr, next: impl Fn(usize) -> Option<u32>) -> usize {
        loop {
            let class = drr.first + drr.turn as usize;
            let (turn, deficit) = &mut drr.classes[drr.turn as usize];
            match next(class).map(|bytes| turn.cost(bytes)) {
                Some(cost) if cost <= *deficit => {
                    *deficit -= cost;
                    return class;
                }
                Some(_) => {}
                None => *deficit = 0,
            }
            drr.turn = (drr.turn + 1) % drr.classes.len() as u32;
            let (turn, deficit) = &mut drr.classes[drr.turn as usize];
            *deficit = deficit.saturating_add(turn.quantum());
        }
    }

    #[test]
    fn a_turn_that_skips_classes_ends_where_one_by_steps_does() {
        let mut dice = Random::new(1, 0, 0);
        for count in [1, 2, 5, 31, 32] {
            let first = dice.below(33 - count) as usize;
            let queues: Vec<Queue> = (0..first + count as usize)
                .map(|class| Queue {
                    round_robin: (class >= first).then(|| match dice.below(3) {
                        0 => RoundRobin::Packet,
                        _ => RoundRobin::Deficit(1 + dice.below(3_000) as u32),
                    }),
                    ..Queue::new(1)
                })
                .collect();
            let mut drr = Drr::new(&queues).expect("all but the first take turns");
            let mut steps = drr.clone();
            for _ in 0..5_000 {
                // few or many are ready
                let few = dice.below(1 << 32) as u32 & dice.below(1 << 32) as u32;
                let ready = if dice.below(2) == 0 { few } else { !few };
                let ready =
                    ready & (u64::from(u32::MAX) >> (32 - first as u32 - count as u32)) as u32;
                let ready = ready >> first << first;
                if ready == 0 {
                    continue;
                }
                let bytes = 1 + dice.below(9_000) as u32;
                let next = |class: usize| bytes / (1 + class as u32) + 1;
                let class = drr.pick(ready, next);
                let is_ready = |class: usize| (ready >> class & 1 != 0).then(|| next(class));
                assert_eq!(class, by_steps(&mut steps, is_ready));
            }
        }
    }

    #[test]
    #[should_panic = "next to each other"]
    fn classes_that_take_turns_are_neighbours() {
        drr(&[1_000, 0, 1_000]);
    }
}
