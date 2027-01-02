# AGENTS.md

margay = deterministic packet-level network simulator for datacenter fabrics. Purpose: number that a researcher can defend, at least cost per packet-hop. One Rust crate, no unsafe. Kernel orders events, knows no protocol. Links, switches, hosts, transports = models.

## Principles

Researcher puts the number in a paper, others build on it. Principle = what such a number needs and its user cannot guard alone. Ranked by how hard harm is to undo: earlier wins.

1. Result is right, or its error is written down. Reader of a paper cannot see a wrong model. Ask: what outside margay says so, and did I compare?
2. Same inputs, same run. Everyone compares runs of a version: across threads, machines, years. Ask: can anything but the inputs change an event?
3. No change makes a path slower. Cost is paid on every packet-hop, and small loss is never found later. Ask: where is the measurement?
4. Word means what a networks researcher takes it to mean. Right number under a wrong word = wrong conclusion. Ask: which paper of the last 10 years uses it this way?
5. Study built today builds tomorrow. Its author does not see the change coming. Ask: what does this break in a program that is not here?
6. Nothing without need. Every line and word is read and kept up while it exists. Second copy of a fact goes stale. Ask: does the problem exist, is this the simplest answer, where else is it said?

## How to decide

- Line below covers the case: follow it. Line = decision that a principle led to, or fact that code cannot show.
- No line: derive one. Ask the questions in order, first principle with an answer decides: no speed for a wrong result, no stable name that misleads.
- Principles silent, or 2 answers left: purpose decides. Still 2: take the one that can be changed later.
- Next case needs the answer too: add the line under its principle.
- Line gives a wrong answer: tell the user which principle it breaks, follow it until they decide. Fact changed: edit line in place. No history: git keeps it.

## 1. Result is right

So every value says where it is from, every model has a comparison, every gap a written line.

- Every packet is simulated on every link, nothing below a packet. Approximation = only with its error against that, measured: `docs/acceleration.md`.
- Model is written from text of standard, paper, or code of its authors. Value stands in a preset, note beside it (`src/model/presets/<name>.md`) says where it was read. Paper and its code differ = value that the comparison runs with, note gives both. No source = margay's choice, note says so.
- Compare on same flows with simulator that authors used, as they ship it, at a fixed commit: `reproductions/fetch.sh`. Fix that it needs = patch beside script, named on the page (`reproductions/<name>/README.md`).
- 2 simulators can share an error: compare with hardware, analysis or a bound too, where there is one.
- Difference: trace to cause, or list as not traced. Never tune until numbers match.
- Conclusion hinges on an assumption: find it, vary it until conclusion breaks, page says where.
- Test against arithmetic, or against second model written another way. Checksum in a test pins repeatability, says nothing about right.
- Transport that sends again ends every flow, once: `tests/liveness.rs` loses, cuts, reorders and copies its packets and sets clocks wrong.
- Model changed = `reproductions/check.sh` names the cases that moved, and runs them with overflow checks and debug assertions. Run what their pages report again, change pages and `expected.txt` in same commit.
- Script fails loudly: non-zero exit, no number from a failed run.
- New mechanism = what does it leave out? Said in `docs/limits.md`, on page of protocol, and where code simplifies as `simplified:`.

## 2. Same inputs, same run

So node sees its state and what comes in, nothing else.

- Visit = kernel hands a node all that is due up to some time. Where it ends leaves no trace: 2 in a row = 1 that goes as far. `Handler` keeps to it by itself.
- Node that takes its messages in another order asks `Inbox::can_group` first: `Sequential` says no, so every test compares both orders on the same set-up. Parts of a node (`Inputs::divide`) share no state that changes.
- Every test runs on `Sequential` and on `Parallel` with 1, 2, 3 threads: `tests/common`. New test = same helper. New kind of queue, buffer, loss or outage = random networks of `tests/port_by_port.rs` draw it too.
- Random numbers from given streams only. Float: `+ - * /` and `sqrt` only, IEEE 754 fixes those on every machine. `clippy.toml` refuses clock, environment, `HashMap`, thread-local.
- x86-64 and arm64 are equals: every script, check, CI job and published speed is there for both, held to same bar. Tried on 1 = half done: GitHub has runners of the other. Differs by nature (instruction counts, `char`, fused multiply and add, memory order) = said where a developer meets it.
- Meaning of run = docs/design.md "What a run means". `run(until)` settles all up to and including `until`, whatever events there were, so stepping changes nothing. Nothing promised depends on number of events, passes, visits: faster executor must stay free to skip them.
- Message on an edge never overtakes, never comes sooner than edge's minimum delay. Kernel checks each send, run stops.
- `src/kernel/bounds.rs` is proved. Changed = `proofs/verify.sh`. Fewer items verified = stop, find out what is no longer checked.

## 3. No slower

So every change is measured, and so is the sum of small ones.

- Shared machine lies. Change = `benches/compare.py main` before commit: instructions decide. Times = workflow `performance` with 6 layouts of the code in memory, as ratio within one machine, beside its control (same version twice). Release = against fastest one too (`docs/release.md` names it): steps too small to see add up.
- Every reported speed = built with `--features mimalloc`. Numbers that a reader compares = one session, in turn. Other simulators run as shipped.
- Use the visit: one port after the other, state in cache once for all its packets. Skip what cannot matter in it, once a bound shows that it cannot.
- Frame = what a link carries of a packet: 20 bytes in memory, copied. Message with time and edge: 32. Headers stay where they are, no hop reads one unless a switch program asks.

## 4. Words

So names and text are part of the result.

- One concept, one name: in code, configurations of all protocols, trace, docs, scripts. One name, one concept.
- Name = word that the community uses most. Exists in one protocol only = its authors' word. None, or not clear = catchy word that a networks researcher gets at first look and keeps: `Asic`.
- Name and type together say what a value is: `ecn_threshold`, not `ecn`. Paper's symbol goes into note or comment.
- Preset = name its authors gave it + year, release or commit. Same name for module, note, example, directory of reproduction.
- Rename = whole project in one commit, then read each sentence that has the word: blind replace leaves nonsense.
- Quantity = as docs/usage.md "Conventions" defines it.
- Text for people: answer first. Number with unit and conditions, claim as strong as its evidence, cost beside gain. What is true now, as an evaluation section would say it. Short sentences, numerals, `µs`. No dash but hyphen, no bold, no curly quotes.

## 5. Study builds tomorrow

So what margay accepts, and what it is called, is a promise from 0.1.0 on: docs/usage.md "Compatibility".

- Before it: misleading name, missing check = changed at once, 4 and 1 come before 5. After it, in every 0.1: name can be added, never taken away, rule relaxed, never tightened.
- No meaning (flow at a port that is not there) = refused as soon as it can be known, by name: port, flow, field (`src/model/checks.rs`). Has meaning, however bad (queue without room) = simulated. Value that a study sets has an effect or is refused. New field = `tests/configurations.rs` tries its edges.
- Model says in constants of its trait what it does without, and compiler drops the cost. Says nothing = taken to need it.
- Config, queue, buffer, link, packet may get a field: study starts from preset or constructor. Enum is `#[non_exhaustive]` unless a standard closes it. Trait a study implements gets a method only with a default.

## 6. Nothing without need

So answer to a new line, option or dependency is no, until a study needs it.

- Need = question about a fabric that people build or plan: docs/design.md "Goals". Older scheme comes in as baseline for one. Before code: question in 1 sentence, and what somebody would build differently after its answer.
- Layer sees the one below through one interface: `Host`, `Nic`, `Asic`, `Queues`. New protocol = model behind one of them.
- Fact has one place, others link to it: speeds in `docs/performance.md`. Only README repeats the main ones.
- Comment = second copy of code, stale once code moves. Default: none, better name or type first. Left over = what code cannot say (unit, source, hazard, `simplified:`), only where missing it does harm, fewest words. `///` on public name = documentation for who writes a study.
- Crate's contents are MIT. Ported algorithm = name its author. Patch of other program keeps that program's license.
- One dependency, optional: mimalloc. Library must not choose allocator for a program.

## Commands

```console
$ cargo fmt --check && cargo clippy --locked --all-targets --features mimalloc
$ cargo test --locked --features mimalloc && cargo test --locked --release --features mimalloc
$ cargo test --locked
$ reproductions/check.sh && benches/test.sh && bindings/c/test.sh && proofs/verify.sh
```

CI publishes when `main` of `BTreeMap/Margay` has a version that crates.io lacks. Change there to packed files (`include` in `Cargo.toml`) = raise version: `docs/release.md`.
