//! the program and the hardware of a switch: what each event does

use super::asic::{AsicContext, Execution};
use super::hardware::Hardware;
use super::{FrameOf, Timer, undeliverable};
use crate::kernel::{Delivery, Time};
use crate::model::cbfc::{CreditCounts, CreditUpdate};
use crate::model::directory::Source;
use crate::model::packet::{Control, Descriptor, Frame, Headers};
use crate::model::port::{HeldBy, Outage};
use crate::model::program::{Asic, Program};

#[derive(Clone)]
pub(super) struct DataPlane<H, S: Program<H>> {
    pub program: S,
    pub hardware: Hardware<H, S>,
}

impl<H, S: Program<H>> DataPlane<H, S> {
    #[inline(always)]
    pub fn receive(&mut self, delivery: &Delivery<FrameOf<H, S>>, out: &mut impl Execution<H, S>) {
        let (now, from) = (delivery.time, delivery.from.0);
        let (Frame::Packet(packet), Some(headers)) = (&delivery.message, delivery.body) else {
            return self.receive_control(delivery, out);
        };
        let has_credits = self.hardware.credits.is_some();
        if has_credits {
            self.hardware
                .arrives(from, (packet.class(), packet.bytes()));
        }
        let mut fields = *packet;
        if fields.goes_on() {
            let from = (from, fields.class());
            let packet = Descriptor {
                fields,
                headers,
                from,
            };
            self.handle(now, packet, out);
        } else {
            out.free(headers);
            out.lost(now, move || undeliverable(&fields));
        }
        if has_credits {
            self.hardware.passes(now);
        }
        self.report_dequeued(now, out);
    }

    /// a packet that has come in is for the switch itself or goes on
    #[inline(always)]
    pub fn handle(
        &mut self,
        now: Time,
        packet: Descriptor<S::Shim>,
        out: &mut impl Execution<H, S>,
    ) {
        let DataPlane { program, hardware } = self;
        let (port, _) = packet.from;
        if packet.is_message() && hardware.is_local(packet.dst()) {
            let device = hardware.directory.device(packet.src());
            let source = Source { port, device };
            if let Headers::Message(message) = out.headers().take(packet.headers) {
                let asic = &mut AsicContext::new(now, hardware, out);
                program.message(source, message, asic);
            }
            return;
        }
        let asic = &mut AsicContext::new(now, hardware, out);
        match S::EVENTS.has_ingress() {
            true => program.ingress(port, packet, asic),
            false => asic.forward(packet),
        }
    }

    /// what is no packet
    #[inline(never)]
    pub fn receive_control(
        &mut self,
        delivery: &Delivery<FrameOf<H, S>>,
        out: &mut impl Execution<H, S>,
    ) {
        let (now, from) = (delivery.time, delivery.from.0);
        match delivery.message {
            Frame::Control(Control::Pause { class, paused }) => {
                let port = (from, HeldBy::FarEnd);
                self.hardware.pause(now, port, (class, paused), out);
                self.report_dequeued(now, out);
            }
            Frame::Control(Control::LossOfSignal { until, packets }) => {
                let until = until.into();
                self.link_down(now, from, Outage::Disabled { until, packets }, out);
            }
            Frame::Control(Control::Credits(update, counts)) => {
                self.credits(now, from, (update, counts), out);
            }
            Frame::Control(Control::LinkSpeed { eight_bytes }) => {
                self.hardware.ports[from as usize].set_inbound_speed(eight_bytes);
            }
            Frame::Packet(_) | Frame::Control(Control::Connect(_)) => {}
        }
        if let Some(headers) = delivery.body {
            out.free(headers);
        }
    }

    fn credits(
        &mut self,
        now: Time,
        from: u32,
        (update, counts): (CreditUpdate, CreditCounts),
        out: &mut impl Execution<H, S>,
    ) {
        match update {
            CreditUpdate::Consumed => self.hardware.synchronized(now, from, counts),
            CreditUpdate::Freed => {
                // the edges for control ordered sets come after those for packets
                let port = from - self.hardware.ports.len() as u32;
                let freed = self.hardware.returned(now, port, counts, out);
                self.report_idle(now, port, freed, out);
                self.report_dequeued(now, out);
            }
        }
    }

    #[inline(always)]
    pub fn tx_done(&mut self, now: Time, port: u32, out: &mut impl Execution<H, S>) {
        let freed = self.hardware.tx_done(now, port, out);
        self.report_idle(now, port, freed, out);
        self.report_dequeued(now, out);
    }

    pub fn timer(&mut self, now: Time, timer: Timer<S::Timer>, out: &mut impl Execution<H, S>) {
        match timer {
            Timer::Program(timer) => {
                let asic = &mut AsicContext::new(now, &mut self.hardware, out);
                self.program.timer(timer, asic);
            }
            Timer::LinkUp(port) if self.hardware.ports[port as usize].up_at() == now => {
                let asic = &mut AsicContext::new(now, &mut self.hardware, out);
                self.program.link_changed(port, asic);
            }
            Timer::LinkUp(_) => {}
        }
        self.report_dequeued(now, out);
    }

    pub fn input(&mut self, now: Time, input: S::Input, out: &mut impl Execution<H, S>) {
        let asic = &mut AsicContext::new(now, &mut self.hardware, out);
        self.program.input(input, asic);
        self.report_dequeued(now, out);
    }

    pub fn link_down(
        &mut self,
        now: Time,
        port: u32,
        outage: Outage,
        out: &mut impl Execution<H, S>,
    ) {
        out.catch_up(&mut self.hardware, port);
        let freed = self.hardware.link_down(now, port, outage, out);
        self.report_idle(now, port, freed || outage.drops(now), out);
        if S::EVENTS.has_link_changed() {
            let up_at = self.hardware.ports[port as usize].up_at();
            if now < up_at && up_at < Time::MAX {
                out.timer(up_at - now, Timer::LinkUp(port));
            }
            let asic = &mut AsicContext::new(now, &mut self.hardware, out);
            self.program.link_changed(port, asic);
        }
        self.report_dequeued(now, out);
    }

    /// the program hears of what has left, and of what leaves as it does so
    #[inline(always)]
    fn report_dequeued(&mut self, now: Time, out: &mut impl Execution<H, S>) {
        if !S::EVENTS.has_dequeued() {
            return;
        }
        let mut next = 0;
        while let Some(&(port, class)) = self.hardware.dequeued.get(next) {
            next += 1;
            let asic = &mut AsicContext::new(now, &mut self.hardware, out);
            self.program.dequeued(port, class, asic);
        }
        self.hardware.dequeued.clear();
    }

    /// the program hears of a port that is idle, if it asked for that
    #[inline(always)]
    fn report_idle(&mut self, now: Time, port: u32, freed: bool, out: &mut impl Execution<H, S>) {
        if !S::EVENTS.has_port_idle() || !freed {
            return;
        }
        let Hardware { notify, ports, .. } = &mut self.hardware;
        let (notify, at) = (&mut notify[port as usize], &mut ports[port as usize]);
        // the last packet may have started just now
        if *notify && at.queue_length() == 0 && !at.call_back(now, out) {
            *notify = false;
            let asic = &mut AsicContext::new(now, &mut self.hardware, out);
            self.program.port_idle(port, asic);
        }
    }
}
