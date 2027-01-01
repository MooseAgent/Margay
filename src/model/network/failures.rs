//! what goes wrong with links and switches at some time. `Network` takes it before the run, and
//! `NodeMap` says it in inputs, for a run that goes on or a copy of one

use super::{CableEnd, Network, NetworkError, NodeMap, PortId};
use crate::kernel::{Duration, InputError, Inputs, NodeId, Time};
use crate::model::app::Application;
use crate::model::checks::check_span;
use crate::model::directory::HostId;
use crate::model::host::{MessageHandler, Transport};
use crate::model::loss::PacketLoss;
use crate::model::packet::SwitchId;
use crate::model::port::{Outage, Speed, WhileDown};
use crate::model::program::Program;
use crate::model::{Device, Input};

/// of both directions of a link, of what a port sends, or of a switch
#[derive(Clone, Copy)]
enum Failure {
    LinkDown { until: Time },
    TxLoss { until: Time, loss: PacketLoss },
    SwitchLoss { until: Time, loss: PacketLoss },
    TxDown { until: Time, packets: WhileDown },
    LinkSpeed(Speed),
}

/// in the order given: when, and at which port
#[derive(Default)]
pub(super) struct Failures(Vec<(Time, PortId, Failure)>);

/// where each port leads, by its node: the switches, and then the hosts
pub(super) struct Cables {
    far_ends: Vec<Vec<(NodeId, u32)>>,
    switches: usize,
    detection_time: Duration,
}

/// inputs, each for a node at a time
pub type NodeInputs<I, J> = Vec<(Time, NodeId, Input<I, J>)>;

impl<T: Transport, A: Application<S::Message>, S: Program<T::Header>> Network<T, A, S> {
    /// how long a port takes to notice that its link is down. until then it sends on, and that is
    /// lost. none unless this says so
    #[track_caller]
    pub fn detection_time(&mut self, time: Duration) {
        check_span("time", time);
        self.detection_time = time;
    }

    /// at `time` the link at `port` is cut in both directions, and what is on it is lost. its
    /// ports notice after `detection_time`: what waits there is lost, and hosts and programs hear
    /// of it. the link is whole again at `until`, or once every other cut of it has ended too
    pub fn link_down(
        &mut self,
        time: Time,
        port: impl Into<PortId>,
        until: Time,
    ) -> Result<(), NetworkError> {
        self.fail(time, port.into(), Failure::LinkDown { until })
    }

    /// every link at `switch` is cut, as by a switch that fails. other switches find no way around
    /// unless `reroute` shows them one
    pub fn switch_down(
        &mut self,
        time: Time,
        switch: SwitchId,
        until: Time,
    ) -> Result<(), NetworkError> {
        (0..self.ports(switch)?).try_for_each(|port| self.link_down(time, (switch, port), until))
    }

    /// from `time` to `until` packets that `port` begins to send are lost, all or those that
    /// `loss` picks. no device notices: a gray failure
    pub fn tx_loss(
        &mut self,
        time: Time,
        port: impl Into<PortId>,
        until: Time,
        loss: impl Into<PacketLoss>,
    ) -> Result<(), NetworkError> {
        let loss = loss.into();
        self.fail(time, port.into(), Failure::TxLoss { until, loss })
    }

    /// the same for packets inside of `switch`, on their way from any port to the queues of
    /// another. each output port counts and draws for itself
    pub fn switch_loss(
        &mut self,
        time: Time,
        switch: SwitchId,
        until: Time,
        loss: impl Into<PacketLoss>,
    ) -> Result<(), NetworkError> {
        let loss = loss.into();
        let failure = Failure::SwitchLoss { until, loss };
        let mut ports = 0..self.ports(switch)?;
        ports.try_for_each(|port| self.fail(time, PortId::Switch(switch, port), failure))
    }

    /// from `time` on the link at `port` goes on at `speed` in both directions, as with fewer
    /// lanes. a packet that is leaving goes on as it began. it cannot be faster than it was made,
    /// and a fiber to an optical circuit switch keeps its speed
    pub fn link_speed(
        &mut self,
        time: Time,
        port: impl Into<PortId>,
        speed: Speed,
    ) -> Result<(), NetworkError> {
        let port = port.into();
        self.locate(port)?;
        match self.far_end(port) {
            (CableEnd::Ocs(..), _) => Err(NetworkError::LinkSpeed(port)),
            _ => self.fail(time, port, Failure::LinkSpeed(speed)),
        }
    }

    /// from `time` to `until` `port` sends nothing, and still receives. it sends again if that is
    /// not after `time`. takes the place of what this said before, and leaves a link cut that is
    pub fn tx_down(
        &mut self,
        time: Time,
        port: impl Into<PortId>,
        until: Time,
        packets: WhileDown,
    ) -> Result<(), NetworkError> {
        self.fail(time, port.into(), Failure::TxDown { until, packets })
    }

    fn fail(&mut self, time: Time, port: PortId, failure: Failure) -> Result<(), NetworkError> {
        self.locate(port)?;
        self.failures.0.push((time, port, failure));
        Ok(())
    }

    pub(super) fn wired(&self, node: impl Fn(CableEnd) -> NodeId) -> Cables {
        let far = |port: PortId| {
            let (end, port) = self.far_end(port);
            (node(end), port)
        };
        let switches = (0..).map(SwitchId).zip(&self.switches);
        let switches = switches.map(|(switch, (_, ports))| {
            let ports = 0..ports.len() as u32;
            ports
                .map(|port| far(PortId::Switch(switch, port)))
                .collect()
        });
        let hosts = (0..).map(HostId).zip(&self.hosts).map(|(host, config)| {
            let ports = 0..config.ports.len() as u32;
            ports.map(|port| far(PortId::Host(host, port))).collect()
        });
        Cables {
            far_ends: switches.chain(hosts).collect(),
            switches: self.switches.len(),
            detection_time: self.detection_time,
        }
    }
}

/// each says what the function of `Network` with its name does, in inputs for a run that has not
/// come to `time`
impl NodeMap {
    pub fn link_down<I, J>(
        &self,
        time: Time,
        port: impl Into<PortId>,
        until: Time,
    ) -> Result<NodeInputs<I, J>, NetworkError> {
        self.inputs(time, port.into(), Failure::LinkDown { until })
    }

    pub fn switch_down<I, J>(
        &self,
        time: Time,
        switch: SwitchId,
        until: Time,
    ) -> Result<NodeInputs<I, J>, NetworkError> {
        self.at_all_ports(switch, |port| self.link_down(time, port, until))
    }

    pub fn tx_loss<I, J>(
        &self,
        time: Time,
        port: impl Into<PortId>,
        until: Time,
        loss: impl Into<PacketLoss>,
    ) -> Result<NodeInputs<I, J>, NetworkError> {
        let loss = loss.into();
        self.inputs(time, port.into(), Failure::TxLoss { until, loss })
    }

    pub fn switch_loss<I, J>(
        &self,
        time: Time,
        switch: SwitchId,
        until: Time,
        loss: impl Into<PacketLoss>,
    ) -> Result<NodeInputs<I, J>, NetworkError> {
        let loss = loss.into();
        let failure = Failure::SwitchLoss { until, loss };
        self.at_all_ports(switch, |port| self.inputs(time, port, failure))
    }

    pub fn link_speed<I, J>(
        &self,
        time: Time,
        port: impl Into<PortId>,
        speed: Speed,
    ) -> Result<NodeInputs<I, J>, NetworkError> {
        self.inputs(time, port.into(), Failure::LinkSpeed(speed))
    }

    pub fn tx_down<I, J>(
        &self,
        time: Time,
        port: impl Into<PortId>,
        until: Time,
        packets: WhileDown,
    ) -> Result<NodeInputs<I, J>, NetworkError> {
        self.inputs(time, port.into(), Failure::TxDown { until, packets })
    }

    fn at_all_ports<I, J>(
        &self,
        switch: SwitchId,
        inputs: impl Fn(PortId) -> Result<NodeInputs<I, J>, NetworkError>,
    ) -> Result<NodeInputs<I, J>, NetworkError> {
        let ports = match (switch.0 as usize) < self.cables.switches {
            true => self.cables.far_ends[switch.0 as usize].len() as u32,
            false => return Err(NetworkError::NoSuchSwitch(switch)),
        };
        let mut all = Vec::new();
        for port in 0..ports {
            all.extend(inputs(PortId::Switch(switch, port))?);
        }
        Ok(all)
    }

    fn inputs<I, J>(
        &self,
        time: Time,
        port: PortId,
        failure: Failure,
    ) -> Result<NodeInputs<I, J>, NetworkError> {
        let [near, far] = self.cables.ends(port)?;
        let (node, port) = near;
        Ok(match failure {
            Failure::LinkDown { until } => {
                let cut = |(node, port)| (time, node, Input::LinkCut { port, until });
                let mut inputs = vec![cut(near), cut(far)];
                let noticed = time.checked_add(self.cables.detection_time);
                if let Some(noticed) = noticed.filter(|noticed| *noticed < until) {
                    let outage = Outage::LinkCut { until };
                    // an optical circuit switch looks at no light
                    let ends = [near, far]
                        .into_iter()
                        .filter(|(node, _)| self.has_ports(*node));
                    inputs.extend(
                        ends.map(|(node, port)| (noticed, node, Input::LinkDown { port, outage })),
                    );
                }
                inputs
            }
            Failure::TxLoss { until, loss } => {
                vec![(time, node, Input::TxLoss { port, until, loss })]
            }
            Failure::SwitchLoss { until, loss } => {
                vec![(time, node, Input::SwitchLoss { port, until, loss })]
            }
            Failure::TxDown { until, packets } => {
                let outage = Outage::Disabled { until, packets };
                vec![(time, node, Input::LinkDown { port, outage })]
            }
            Failure::LinkSpeed(speed) => {
                let slower = |(node, port)| (time, node, Input::LinkSpeed { port, speed });
                vec![slower(near), slower(far)]
            }
        })
    }

    /// it is a switch or a host
    fn has_ports(&self, node: NodeId) -> bool {
        (node.0 as usize) < self.cables.far_ends.len()
    }
}

impl Cables {
    /// of the cable at `port`, that one first
    fn ends(&self, port: PortId) -> Result<[(NodeId, u32); 2], NetworkError> {
        let (node, port) = match port {
            PortId::Switch(switch, port) => match (switch.0 as usize) < self.switches {
                true => (switch.0, port),
                false => return Err(NetworkError::NoSuchSwitch(switch)),
            },
            PortId::Host(host, port) => {
                match (host.0 as usize) < self.far_ends.len() - self.switches {
                    true => (self.switches as u32 + host.0, port),
                    false => return Err(NetworkError::NoSuchHost(host)),
                }
            }
        };
        let far = self.far_ends[node as usize].get(port as usize);
        let far = far.ok_or(NetworkError::NoSuchPort(port))?;
        Ok([(NodeId(node), port), *far])
    }
}

impl Failures {
    /// gives them to the nodes
    pub(super) fn begin<T, A, S>(
        self,
        nodes: &NodeMap,
        inputs: &mut Inputs<Device<T, A, S>>,
    ) -> Result<(), NetworkError>
    where
        T: Transport + MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
        A: Application<S::Message>,
        S: Program<T::Header>,
    {
        for (time, port, failure) in self.0 {
            for (time, node, input) in nodes.inputs(time, port, failure)? {
                inputs
                    .event(time, node, input)
                    .map_err(|error| match failure {
                        Failure::LinkSpeed(_) if error == InputError::Refused(node) => {
                            NetworkError::LinkSpeed(port)
                        }
                        _ => error.into(),
                    })?;
            }
        }
        Ok(())
    }
}
