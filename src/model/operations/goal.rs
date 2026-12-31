//! the text form of GOAL (Hoefler et al., ICPP 2009), in which the tools of LogGOPSim and ATLAHS
//! write what they have traced or made up

use super::{OperationGraph, OperationId};
use crate::kernel::Duration;
use crate::model::directory::HostId;
use crate::model::format::FormatError;
use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;

impl OperationGraph {
    /// the graph of each rank, for the host that it is at. a `nic` is a port of the host, if the
    /// text has more than one. a send of no bytes gets 1, as in LogGOPSim. a receive from any source
    /// or of any tag is an error
    pub fn read_goal(text: &str, hosts: &[HostId]) -> Result<Vec<OperationGraph>, FormatError> {
        let mut words = Words {
            text,
            line: 0,
            ends: 0,
        };
        let mut graphs = vec![None; hosts.len()];
        while let Some(word) = words.next() {
            match word {
                "\n" => {}
                "num_ranks" => {
                    if words.number::<usize>()? != hosts.len() {
                        return Err(words.wrong("num_ranks, which is not the number of hosts"));
                    }
                }
                "rank" => {
                    let rank: usize = words.number()?;
                    words.expect("{")?;
                    let graph = words.rank(hosts)?;
                    match graphs.get_mut(rank) {
                        Some(empty @ None) => *empty = Some(graph),
                        _ => return Err(words.wrong(&format!("rank {rank}"))),
                    }
                }
                _ => return Err(words.wrong(word)),
            }
        }
        let mut graphs: Vec<_> = graphs.into_iter().map(Option::unwrap_or_default).collect();
        let ports = |graph: &OperationGraph| {
            let ports = graph.plan.operations.iter().filter_map(|it| it.port);
            ports.max()
        };
        if graphs.iter().filter_map(ports).max() == Some(0) {
            for graph in &mut graphs {
                let operations = &mut Arc::make_mut(&mut graph.plan).operations;
                operations.iter_mut().for_each(|it| it.port = None);
            }
        }
        Ok(graphs)
    }
}

/// words, brackets, colons and the ends of lines. comments are left out
struct Words<'a> {
    text: &'a str,
    /// that of the last word, from 0
    line: usize,
    /// lines that end with it
    ends: usize,
}

impl<'a> Iterator for Words<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        loop {
            self.line += std::mem::take(&mut self.ends);
            self.text = self.text.trim_start_matches([' ', '\t', '\r']);
            let end = match self.text.as_bytes() {
                [] => return None,
                [b'/', b'/', ..] => self.text.find('\n').unwrap_or(self.text.len()),
                [b'/', b'*', ..] => self.text.find("*/").map_or(self.text.len(), |at| at + 2),
                [b'\n' | b':' | b'{' | b'}', ..] => 1,
                _ => {
                    let ends = |at: char| at.is_ascii_whitespace() || ":{}/".contains(at);
                    self.text.find(ends).unwrap_or(self.text.len()).max(1)
                }
            };
            let (word, rest) = self.text.split_at(end);
            self.text = rest;
            self.ends = word.matches('\n').count();
            if !word.starts_with("//") && !word.starts_with("/*") {
                return Some(word);
            }
        }
    }
}

impl<'a> Words<'a> {
    fn wrong(&self, word: &str) -> FormatError {
        FormatError::at(self.line, word)
    }

    /// the next word, on this line
    fn word(&mut self) -> Result<&'a str, FormatError> {
        let word = self.next().filter(|word| *word != "\n");
        word.ok_or_else(|| self.wrong("the line ends"))
    }

    fn expect(&mut self, wanted: &str) -> Result<(), FormatError> {
        match self.word()? {
            word if word == wanted => Ok(()),
            word => Err(self.wrong(word)),
        }
    }

    fn number<T: FromStr>(&mut self) -> Result<T, FormatError> {
        let word = self.word()?;
        word.parse().map_err(|_| self.wrong(word))
    }

    /// from the bracket that begins it to the one that ends it
    fn rank(&mut self, hosts: &[HostId]) -> Result<OperationGraph, FormatError> {
        let mut graph = OperationGraph::new();
        let mut labels = BTreeMap::new();
        loop {
            match self.next() {
                None => return Err(self.wrong("the text ends in a rank")),
                Some("\n") => {}
                Some("}") => return Ok(graph),
                Some(word @ ("calc" | "send" | "recv")) => {
                    self.operation(word, &mut graph, hosts)?;
                }
                Some(label) => match self.word()? {
                    ":" => {
                        let word = self.word()?;
                        let id = self.operation(word, &mut graph, hosts)?;
                        if labels.insert(label, id).is_some() {
                            return Err(self.wrong(&format!("a second {label}")));
                        }
                    }
                    word @ ("requires" | "irequires") => {
                        let other = self.word()?;
                        let find = |label| labels.get(label).copied();
                        let later = find(label).ok_or_else(|| self.wrong(label))?;
                        let earlier = find(other).ok_or_else(|| self.wrong(other))?;
                        match word {
                            "requires" => graph.requires(later, earlier),
                            _ => graph.requires_start(later, earlier),
                        }
                    }
                    word => return Err(self.wrong(word)),
                },
            }
        }
    }

    /// what follows `word` on its line
    fn operation(
        &mut self,
        word: &str,
        graph: &mut OperationGraph,
        hosts: &[HostId],
    ) -> Result<OperationId, FormatError> {
        let direction = match word {
            "calc" => None,
            "send" => Some("to"),
            "recv" => Some("from"),
            _ => return Err(self.wrong(word)),
        };
        let mut other = None;
        let size = match direction {
            None => self.number()?,
            Some(direction) => {
                let bytes = self.bytes()?;
                self.expect(direction)?;
                let rank = self.word()?;
                let host = rank.parse().ok().and_then(|rank: usize| hosts.get(rank));
                other = Some(*host.ok_or_else(|| self.wrong(rank))?);
                bytes
            }
        };
        let (mut tag, mut cpu, mut nic) = (0, 0, 0);
        loop {
            match self.next() {
                None | Some("\n") => break,
                Some("tag") => tag = self.number()?,
                Some("cpu") => cpu = self.number()?,
                Some("nic") => nic = self.number()?,
                Some(word) => return Err(self.wrong(word)),
            }
        }
        let id = match (word, other) {
            ("send", Some(to)) => graph.send(to, size.max(1), tag),
            (_, Some(from)) => graph.receive(from, tag),
            _ => {
                let ps = size.checked_mul(1_000).ok_or_else(|| self.wrong("calc"))?;
                graph.compute(Duration::from_ps(ps))
            }
        };
        graph.on_cpu(id, cpu);
        if word == "send" {
            graph.at_port(id, nic);
        }
        Ok(id)
    }

    /// `10b`, or `10 b`
    fn bytes(&mut self) -> Result<u64, FormatError> {
        let word = self.word()?;
        let digits = match word.strip_suffix('b') {
            Some(digits) => digits,
            None => {
                self.expect("b")?;
                word
            }
        };
        digits.parse().map_err(|_| self.wrong(word))
    }
}
