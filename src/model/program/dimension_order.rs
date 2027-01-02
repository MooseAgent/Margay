//! dimension-order routing on a `Torus`: a packet goes the shorter way around a ring of the first
//! dimension, then of the next. with credits or PFC the packets of a ring can fill every buffer on it
//! and wait for each other. so the first switch of a ring is its dateline: a packet that passes it goes
//! on in the class after its own, in which none enters the ring. these 2 classes are the virtual
//! channels of Dally and Seitz (1987)

use super::{Asic, Descriptor, Events, Program};
use crate::model::directory::Directory;
use crate::model::packet::SwitchId;
use std::cmp::Ordering;
use std::convert::Infallible;
use std::sync::Arc;

/// for a network of one `Torus`. hosts send in even classes if there is a dateline
#[derive(Clone, Debug)]
pub struct DimensionOrder {
    shape: Arc<[u32]>,
    /// of one switch after the other
    coordinates: Arc<[u32]>,
    dateline: bool,
}

impl DimensionOrder {
    /// `shape`: `Torus::shape`
    #[track_caller]
    pub fn new(shape: &[u32]) -> DimensionOrder {
        let switches = (shape.iter()).try_fold(1u32, |count, size| count.checked_mul(*size));
        let switches = switches.filter(|count| *count <= u16::MAX.into());
        let switches = switches.filter(|_| shape.iter().all(|size| *size >= 2));
        let switches = switches.unwrap_or_else(|| {
            panic!("shape is {shape:?}: a ring has 2 switches at least, and a torus 65,535 at most")
        });
        let mut coordinates = Vec::new();
        for switch in 0..switches {
            let mut stride = switches;
            coordinates.extend(shape.iter().map(|size| {
                stride /= size;
                switch / stride % size
            }));
        }
        DimensionOrder {
            shape: shape.into(),
            coordinates: coordinates.into(),
            dateline: true,
        }
    }

    /// packets stay in their class, for a network without credits and PFC
    pub fn without_dateline(self) -> DimensionOrder {
        DimensionOrder {
            dateline: false,
            ..self
        }
    }

    fn at(&self, switch: SwitchId) -> &[u32] {
        let first = switch.0 as usize * self.shape.len();
        &self.coordinates[first..first + self.shape.len()]
    }
}

impl<H> Program<H> for DimensionOrder {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();
    const DUPLICATES_PACKETS: bool = false;

    fn check(&self, directory: &Directory) -> Result<(), String> {
        let switches: u32 = self.shape.iter().product();
        let mut stride = switches;
        let is_torus = (0..).zip(self.shape.iter()).all(|(dimension, size)| {
            let above = stride;
            stride /= size;
            (0..switches).all(|at| {
                let first = at - at % above;
                let ahead = first + (at + stride) % above;
                let before = first + (at + above - stride) % above;
                // `TorusIds` has the order of the ports
                let ends = match at % above / stride {
                    0 => [ahead, before],
                    _ => [before, ahead],
                };
                let port = |side: u32| directory.neighbor(SwitchId(at), 2 * dimension + side);
                [port(0), port(1)] == ends.map(|end| Some(SwitchId(end)))
            })
        });
        match is_torus {
            true => Ok(()),
            false => Err(format!("is for a torus of shape {:?}", self.shape)),
        }
    }

    fn ingress<X: Asic<H, Self>>(&mut self, from: u32, mut packet: Descriptor, asic: &mut X) {
        let (own, dst) = (self.at(asic.switch()), self.at(packet.dst().switch()));
        let mut dimension = 0;
        let (at, to, size) = loop {
            match (
                own.get(dimension),
                dst.get(dimension),
                self.shape.get(dimension),
            ) {
                (Some(at), Some(to), Some(size)) if at != to => break (*at, *to, *size),
                (Some(_), ..) => dimension += 1,
                _ => return asic.forward(packet),
            }
        };
        let ahead = if to > at { to - at } else { to + size - at };
        let is_ahead = match (2 * ahead).cmp(&size) {
            Ordering::Less => true,
            Ordering::Equal => packet.entropy().is_multiple_of(2),
            Ordering::Greater => false,
        };
        let dimension = dimension as u32;
        // `TorusIds` has the order of the ports
        let port = 2 * dimension + u32::from(is_ahead == (at > 0));
        if self.dateline {
            let class = match from / 2 == dimension {
                true => packet.class() | u8::from(at == 0),
                false => packet.class() & !1,
            };
            packet.set_class(class);
        }
        asic.send(port, packet);
    }
}
