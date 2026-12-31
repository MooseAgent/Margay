//! two nodes pass a ball over 2 m of cable

use margay::kernel::{
    Delivery, Duration, EffectsOf, Handler, HandlerNode, Inputs, OutEdge, Sequential, Time,
};
use std::convert::Infallible;
use std::error::Error;

const CABLE: Duration = Duration::from_ns(10);

struct Player {
    passes_left: u32,
}

#[derive(Clone, Copy, Hash)]
struct Ball;

impl Handler for Player {
    /// from the other player
    type Message = Ball;
    /// all of a ball is in the message
    type Body = Infallible;
    /// sets none
    type Timer = Infallible;
    /// the first serve
    type Input = Ball;
    type Record = u32;

    fn message(&mut self, delivery: &Delivery<Ball>, out: &mut EffectsOf<Player>) {
        self.input(delivery.time, delivery.message, out)
    }

    fn timer(&mut self, _: Time, timer: Infallible, _: &mut EffectsOf<Player>) {
        match timer {}
    }

    fn input(&mut self, _: Time, ball: Ball, out: &mut EffectsOf<Player>) {
        let left = self.passes_left;
        out.record(|| left);
        if left > 0 {
            self.passes_left -= 1;
            out.send(OutEdge(0), CABLE, ball, None);
        }
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut inputs = Inputs::new();
    let a = inputs.node(HandlerNode::new(Player { passes_left: 2 }))?;
    let b = inputs.node(HandlerNode::new(Player { passes_left: 1 }))?;
    inputs.edge(a, b, CABLE)?;
    inputs.edge(b, a, CABLE)?;
    inputs.event(Time::ZERO, a, Ball)?;

    let mut run = Sequential::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace)?;
    for (time, node, left) in trace {
        println!("{time}: node {} has the ball, {left} passes left", node.0);
    }
    println!("checksum {}", run.checksum().expect("the run hashes"));
    Ok(())
}
