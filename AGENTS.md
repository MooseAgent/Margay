# AGENTS.md

margay = deterministic packet-level network simulator. One Rust crate, no unsafe. Kernel orders events, knows no protocol. Links, switches, hosts, transports = models. Goal: number a researcher can defend, at least cost per packet-hop.

## How to use this file

- Principle = who relies on margay, for what, and why they cannot guard it themselves. Ranked by how hard harm is to undo: earlier wins.
- Line under it = what principle already decided here, or fact code cannot show.
- Case without line: ask principle's question, decide. Rule seems wrong for case: say so.
- Fact changed = edit line in place. No history: git keeps it.

## Principles

1. Result is right, or its error is written down. Paper is built on a number, and its reader cannot see a wrong model. Ask: what outside margay says so, and did I compare?
2. Same inputs, same run. Everyone compares runs: across threads, machines, years. Ask: can anything but the inputs change an event?
3. No change makes a path slower. Cost is paid on every packet-hop, and small loss is never found later. Ask: where is the measurement?
4. Word means what a networks researcher takes it to mean. Ask: which paper of the last 10 years uses it this way?
5. Study built today builds tomorrow. Ask: what does this break in a program that is not here?
6. Nothing without need. Every line and word is read and kept up while it exists. Second copy of a fact goes stale. Ask: does the problem exist, is this the simplest answer, where else is it said?

## 1. Result is right

- Model is written from text of standard, paper, or code of its authors. Value stands in a preset, note beside it says where it was read. No source = margay's choice, note says so.
- Compare on same flows with simulator that authors used. It runs as they ship it: fixed commit, patch beside script, `reproductions/fetch.sh`. Fix in it = named on the page.
- Difference: trace to cause, or list as not traced. Never tune until numbers match.
- Test against arithmetic, or against second model written another way. Checksum in a test pins repeatability, says nothing about right.
- Model changed = `reproductions/check.sh` names the cases that moved, with every sum and invariant checked. Run their pages again, change pages and `expected.txt` in same commit.
- New mechanism = what does it leave out? `docs/limits.md`.

## 2. Same inputs, same run

- Node sees its state and what comes in, nothing else. Where a visit ends leaves no trace: 2 in a row = 1 that goes as far. `Handler` keeps to it by itself. Node that takes its messages in another order asks `Inbox::can_group` first: `Sequential` says no, so every test compares both orders on the same set-up. New kind of queue, buffer, loss or outage = random networks of `tests/port_by_port.rs` draw it too. Part of a node (`Inputs::divide`) = shares nothing that changes with the others.
- Random numbers from given streams only. Float: `+ - * /` and `sqrt` only, IEEE 754 fixes those on every machine. `clippy.toml` refuses clock, environment, `HashMap`, thread-local.
- Meaning of run = docs/design.md "What a run means". `run(until)` settles all up to `until`, whatever events there were. Nothing promised depends on number of events, passes, visits: faster executor must stay free to skip them.
- Every test runs on `Sequential` and on `Parallel` with 1, 2, 3 threads: `tests/common`. New test = same helper.
- Message on an edge never overtakes, never comes sooner than edge's minimum delay. Kernel checks each send, run stops.
- `src/kernel/bounds.rs` is proved. Changed = `proofs/verify.sh`. Fewer items verified = stop, find out what is no longer checked.

## 3. No slower

- Shared machine lies. Change = `benches/compare.py main` before commit: instructions decide. Times = workflow `performance` with 6 layouts, as ratio within one machine, beside its control. Release = against 0.0.18 too: steps too small to see add up.
- Every reported speed = built with `--features mimalloc`. Numbers that a reader compares = one session, in turn. Other simulators run as shipped.
- Kernel hands a node all that is due up to some time. Use it: one port after the other, state in cache once for all its packets. Skip what cannot matter in this visit, and prove by a bound that it cannot.
- Frame is 20 bytes and copied, message with time and edge 32, headers stay where they are. Hop reads no header unless a program asks.

## 4. Words

- One concept, one name, in code, trace, docs.
- Docs: what is true now, as an evaluation section would say it. Short sentences, numerals, `µs`. No dash but hyphen, no bold, no curly quotes.
- Speeds only in `docs/performance.md` and README. Missing features only in `docs/limits.md` and on page of protocol.
- Comment says what code cannot: unit, source, hazard, simplification. Nothing else.

## 5. Study builds tomorrow

- 0.1.0 freezes what is accepted. Rule can be relaxed later, never tightened. No meaning = refuse now, name port or flow. Has meaning, however bad = simulate. Every field has an effect or is refused.
- What a part does not declare is assumed of it: default of a capability = the costly one.
- Config, queue, buffer, link, packet may get a field. Enum is `#[non_exhaustive]` unless a standard closes it. Trait a study implements gets a method only with a default.
- Preset name = name its authors gave it + year, release or commit. Same name for module, note, example, directory of reproduction.

## 6. Nothing without need

- Crate's contents are MIT. Ported algorithm = name its author. Patch of other program keeps that program's license.
- One dependency, optional: mimalloc. Library must not choose allocator for a program.
- Script: fails loudly, non-zero exit, no number from a failed run.

## Commands

```console
$ cargo fmt --check && cargo clippy --locked --all-targets --features mimalloc
$ cargo test --locked --features mimalloc && cargo test --locked --release --features mimalloc
$ cargo test --locked
$ reproductions/check.sh && benches/test.sh && bindings/c/test.sh && proofs/verify.sh
```

CI publishes when `main` of `BTreeMap/Margay` has a version that crates.io lacks. Packed files changed = raise version, `docs/release.md`.
