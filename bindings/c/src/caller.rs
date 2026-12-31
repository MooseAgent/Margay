//! an application whose decisions are made on the other side of the interface

use margay::kernel::{Duration, Time};
use margay::model::{Application, Flow, Host, HostId, ReceivedFlow};
use std::collections::{BTreeMap, VecDeque};
use std::convert::Infallible;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// a function to call, with what it is to be given
#[derive(Clone, Copy, Hash)]
pub struct Call {
    function: extern "C" fn(*mut c_void),
    context: *mut c_void,
}

/// what tells of arrivals
#[derive(Clone, Copy)]
pub struct Received {
    pub received: extern "C" fn(*mut c_void, u32, u32, u32),
    pub context: *mut c_void,
}

// the kernel asks for `Send`, as a run may have more threads. here it has one, which is that of
// the caller
unsafe impl Send for Call {}
unsafe impl Send for Received {}

impl Call {
    pub fn new(function: extern "C" fn(*mut c_void), context: *mut c_void) -> Call {
        Call { function, context }
    }
}

#[derive(Clone, Copy)]
pub enum Command {
    Send {
        dst: u32,
        id: u32,
        bytes: u64,
        /// once it is sent
        call: Call,
    },
    After(Duration, Call),
}

/// where the two sides meet. the other side names a host by its place among the hosts of the
/// topology
pub struct Desk {
    /// of the call in progress, or the last
    pub now: Time,
    /// the host whose call is in progress
    calls: Option<u32>,
    /// by place: what the host is still to do, as it was asked for. it starts its flows in
    /// this order, which is that of their numbers
    commands: Vec<VecDeque<Command>>,
    /// by place: flows that the host was asked for
    flows: Vec<u32>,
    /// flows of all hosts that are not acknowledged
    pub open: u64,
    /// by place, and by `HostId`
    hosts: Vec<HostId>,
    places: Vec<u32>,
    pub received: Option<Received>,
}

pub type Shared = Arc<Mutex<Desk>>;

/// never held while a function of the other side runs, which may come back for it
pub fn lock(desk: &Shared) -> MutexGuard<'_, Desk> {
    desk.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Desk {
    pub fn new() -> Shared {
        Arc::new(Mutex::new(Desk {
            now: Time::ZERO,
            calls: None,
            commands: Vec::new(),
            flows: Vec::new(),
            open: 0,
            hosts: Vec::new(),
            places: Vec::new(),
            received: None,
        }))
    }

    /// once they are known, before the run
    pub fn set_hosts(&mut self, hosts: Vec<HostId>) {
        self.commands = vec![VecDeque::new(); hosts.len()];
        self.flows = vec![0; hosts.len()];
        self.places = vec![0; hosts.len()];
        for (place, host) in (0..).zip(&hosts) {
            self.places[host.0 as usize] = place;
        }
        self.hosts = hosts;
    }

    /// `host` is to do `command`: once the call in progress returns, or first thing in the
    /// next run
    pub fn ask(&mut self, host: u32, command: Command) -> Result<(), String> {
        if let Some(at) = self.calls.filter(|at| *at != host) {
            return Err(format!("host {host} asked for in a call at {at}"));
        }
        let commands = self.commands.get_mut(host as usize);
        let commands = commands.ok_or_else(|| format!("no host {host}"))?;
        commands.push_back(command);
        Ok(())
    }

    /// returns the number of the flow at `src`
    pub fn send(&mut self, src: u32, dst: u32, bytes: u64, call: Call) -> Result<u32, String> {
        let id = self.flows.get(src as usize).copied();
        let id = id.ok_or_else(|| format!("no host {src}"))?;
        let next = id.checked_add(1);
        let next = next.ok_or_else(|| format!("host {src} has no number for another flow"))?;
        let send = Command::Send {
            dst,
            id,
            bytes,
            call,
        };
        self.ask(src, send)?;
        self.flows[src as usize] = next;
        Ok(id)
    }

    /// the hosts that have something to do
    pub fn asked(&self) -> Vec<u32> {
        let asked = (0..)
            .zip(&self.commands)
            .filter(|(_, commands)| !commands.is_empty());
        asked.map(|(host, _)| host).collect()
    }
}

#[derive(Clone)]
pub struct Caller {
    desk: Shared,
    /// by flow: what to call once it is sent
    sent: BTreeMap<u32, Call>,
}

impl Caller {
    pub fn new(desk: &Shared) -> Caller {
        Caller {
            desk: desk.clone(),
            sent: BTreeMap::new(),
        }
    }

    /// calls `function`, then does what the host was asked for, before the call, in it, and in
    /// the calls that follow from it at once
    fn call<H: Host<Caller>>(&mut self, host: &mut H, function: impl FnOnce()) {
        let place = {
            let mut desk = lock(&self.desk);
            let place = desk.places[host.id().0 as usize];
            (desk.now, desk.calls) = (host.now(), Some(place));
            place as usize
        };
        function();
        loop {
            // not in the condition: the lock would be held for the whole pass
            let command = lock(&self.desk).commands[place].pop_front();
            match command {
                Some(command) => self.act(host, command),
                None => break,
            }
        }
        lock(&self.desk).calls = None;
    }

    fn act<H: Host<Caller>>(&mut self, host: &mut H, command: Command) {
        match command {
            Command::Send {
                dst,
                id,
                bytes,
                call,
            } => {
                self.sent.insert(id, call);
                let dst = {
                    let mut desk = lock(&self.desk);
                    desk.open += 1;
                    desk.hosts[dst as usize]
                };
                let size = bytes;
                host.start(Flow::new(dst, id, size));
            }
            // the kernel has no timer without a delay
            Command::After(Duration::ZERO, call) => (call.function)(call.context),
            Command::After(delay, call) => host.timer(delay, call),
        }
    }
}

impl Application for Caller {
    type Timer = Call;
    /// it was asked for something before the run
    type Input = ();
    type Record = Infallible;

    fn input<H: Host<Caller>>(&mut self, (): (), host: &mut H) {
        self.call(host, || {});
    }

    fn timer<H: Host<Caller>>(&mut self, call: Call, host: &mut H) {
        self.call(host, || (call.function)(call.context));
    }

    fn sent<H: Host<Caller>>(&mut self, flow: Flow, host: &mut H) {
        if let Some(call) = self.sent.remove(&flow.id) {
            lock(&self.desk).open -= 1;
            self.call(host, || (call.function)(call.context));
        }
    }

    fn received<H: Host<Caller>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        let (received, at, from) = {
            let desk = lock(&self.desk);
            let place = |host: HostId| desk.places[host.0 as usize];
            (desk.received, place(host.id()), place(flow.src))
        };
        if let Some(Received { received, context }) = received {
            self.call(host, || received(context, at, from, flow.id));
        }
    }
}
