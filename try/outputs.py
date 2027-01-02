#!/usr/bin/env python3
"""outputs.py GROUP: runs what the pages of a group compare margay with, and margay on the same
flows, and keeps what each prints in out/. a line `@name seconds lines sha256` for each"""
import hashlib, importlib.util, os, subprocess, sys, time

ROOT = os.getcwd()
spec = importlib.util.spec_from_file_location("times", f"{ROOT}/reproductions/times.py")
times = importlib.util.module_from_spec(spec)
spec.loader.exec_module(times)
R, WORK, OUT = times.R, times.WORK, f"{ROOT}/out"

# of reproductions/times.py
TIMED = {
    "uet": ["ue-1.1"],
    "htsim": ["ndp-2017", "eqds-2022", "swift-2020", "mptcp-2011"],
    "opera": ["opera-2020"],
    "ns2-pias": ["pfabric-2013", "pias-2015"],
    "expresspass": ["expresspass-2017"],
    "sird": ["sird-2025"],
    "phost": ["phost-2015"],
    "dcpim": ["dcpim-2022"],
    "hpcc": ["hpcc-2019"],
    "irn": ["irn-2018"],
    "conweave": ["conweave-2023"],
    "ns3-datacenter": ["reverie-2024", "abm-2022"],
    "bfc": ["bfc-2022"],
    "infiniflow": ["infiniflow-2026"],
    "conga": ["conga-2014"],
    "ns-3": ["dctcp-2010", "bbr-2016"],
    "shoal": ["shoal-2019"],
    "homa": ["homa-2018"],
}
GATHER = "../../bindings/astra-sim/8-hosts-400g.txt"
# and what those leave out: what to do before, and then names and commands
MORE = {
    "ns2-pias": [
        ("dctcp-2010-ns-2", f"{ROOT}/target/ns2-pias/ns {R}/dctcp-2010/ns-2.tcl 10"),
        ("pfabric-dctcp", f"{R}/pias-2015/ns-2.sh pfabric.txt scheme=dctcp paper=pfabric-2013"),
    ],
    "expresspass": [("expresspass-dumbbell", f"{R}/expresspass-2017/ns-2.sh dumbbell 16 ms=200")],
    "dcpim": [],
    "hpcc": [(f"hpcc-{cc}", f"{R}/hpcc-2019/ns-3.sh fat.txt hpcc.txt {cc} 12") for cc in ("dcqcn", "timely", "dctcp")],
    "irn": [("irn-roce", f"{R}/irn-2018/ns-3.sh irn.txt roce")],
    "conweave": [("conweave-letflow", f"{R}/conweave-2023/ns-3.sh conweave.txt irn letflow")],
    "ns3-datacenter": [
        (f"powertcp-{cc}", f"{R}/powertcp-2022/ns-3.sh {cc}")
        for cc in ("hpcc", "powertcp", "theta-powertcp", "timely", "dcqcn", "dctcp")
    ]
    + [
        ("reverie-sonic", f"{R}/reverie-2024/ns-3.sh reverie.txt sonic"),
        ("abm-abm", f"{R}/abm-2022/ns-3.sh abm.txt abm"),
    ],
    "infiniflow": [
        ("infiniflow-victim", f"{R}/infiniflow-2026/ns-3.sh victim cbfc 1"),
        ("infiniflow-share", f"{R}/infiniflow-2026/ns-3.sh share 5"),
        ("infiniflow-prototype", f"{R}/infiniflow-2026/ns-3.sh prototype 350"),
    ],
    "conga": [
        ("flowbender", f"{R}/conga-2014/ns-3.sh FlowBender 0.4"),
        ("conga-slow", f"{R}/conga-2014/ns-3.sh Conga 0.4 --asymCapacity2=true"),
    ],
    "ns-3": [
        ("dctcp-2-flows", f"{R}/ns-3.sh {R}/dctcp-2010/ns-3.cc --flows=2"),
        ("dctcp-cubic", f"{R}/ns-3.sh {R}/dctcp-2010/ns-3.cc --flows=2 --tcp=cubic"),
        ("dctcp-example", f"{R}/ns-3.sh {R}/dctcp-2010/ns-3-example.patch"),
        ("vegas", f"{R}/ns-3.sh {R}/bbr-2016/ns-3.cc --cc=TcpVegas --mbps=10 --rtt=40 --queue=1000 --flows=4 --seconds=120 --from=40 --every=200"),
        ("bbr-10", f"{R}/ns-3.sh {R}/bbr-2016/ns-3.cc --mbps=10 --rtt=40 --queue=100 --every=10"),
        ("bbr-patched", f"NS3_PATCH={R}/bbr-2016/rate-sample.patch {R}/ns-3.sh {R}/bbr-2016/ns-3.cc --mbps=10 --rtt=40 --queue=100 --every=10"),
    ],
    "atlahs": [("atlahs", f"{R}/atlahs-2025/loggopsim.sh 2000")],
    "opus": [
        ("opus-0", f"{R}/opus-2026/astra-sim.sh 0"),
        ("opus-0.1", f"{R}/opus-2026/astra-sim.sh 0.1 provision"),
        ("opus-0.1-wakes", f"OPUS_WAKES=1 {R}/opus-2026/astra-sim.sh 0.1 provision"),
        ("opus-margay", "opus_2026 delay=100000 provision=on"),
    ],
    "mixnet": [
        ("mixnet-100", f"{R}/mixnet-2025/htsim.sh mixnet 100"),
        ("fattree-100", f"{R}/mixnet-2025/htsim.sh fattree 100"),
        ("mixnet-800", f"MIXNET_CORRECTED=1 {R}/mixnet-2025/htsim.sh mixnet 800"),
        ("fattree-800", f"MIXNET_CORRECTED=1 {R}/mixnet-2025/htsim.sh fattree 800"),
        ("mixnet-margay", "mixnet_2025 layers=4 expert=52000 attention=12000"),
    ],
    "why-datacenter": [
        (f"theta{name}", f"{env} UBSAN_OPTIONS=log_path={OUT}/ubsan-theta{name}.txt {R}/powertcp-2022/ns-3.sh theta-powertcp")
        for name, env in (("", ""), ("-heap-1", "MALLOC_PERTURB_=1"), ("-heap-85", "MALLOC_PERTURB_=85"), ("-again", ""))
    ],
    "why-infiniflow": [
        (f"share{name}", f"{env} UBSAN_OPTIONS=log_path={OUT}/ubsan-share{name}.txt {R}/infiniflow-2026/ns-3.sh share 5")
        for name, env in (("", ""), ("-heap-1", "MALLOC_PERTURB_=1"), ("-heap-85", "MALLOC_PERTURB_=85"), ("-again", ""))
    ],
    "astra-sim": [
        ("astra-sim-margay", f"{ROOT}/bindings/astra-sim/test.sh"),
        ("astra-sim-ns-3", f"{ROOT}/bindings/astra-sim/ns-3.sh all_gather 8 {GATHER}"),
        ("astra-sim-ns-3-reduce", f"{ROOT}/bindings/astra-sim/ns-3.sh all_reduce 8 {GATHER}"),
    ],
    "ns2": [
        ("appenzeller", f"ns {R}/appenzeller-2004/ns-2.tcl 100 64 80 120 1"),
        ("appenzeller-reno", f"ns {R}/appenzeller-2004/ns-2.tcl 100 64 80 120 1 Reno 0.2 1 20"),
        ("mathis", f"ns {R}/mathis-1997/ns-2.tcl 1000 2 30 40000 1"),
        ("enachescu", f"ns {R}/enachescu-2006/ns-2.tcl 40 100 10 1000 32 100 300 1"),
        ("vasudevan", f"ns {R}/vasudevan-2009/ns-2.tcl 16 0.2 50 21 1"),
        ("vasudevan-loss", f"ns {R}/vasudevan-2009/ns-2.tcl 2 0.2 200 21 1 1e-5"),
    ],
    "python": [
        ("rotornet", f"rotornet_2017 connections=48 >rotor.txt && python3 -I {R}/rotornet-2017/ideal.py <rotor.txt"),
        ("protective-reroute", f"python3 -I {R}/protective-reroute-2023/model.py rto=1000 jitter=0"),
        ("swing", f"[ -e swing ] || {{ git clone -q https://github.com/HLC-Lab/swing-allreduce-sim swing && git -C swing checkout -q 98ad4eb; }}; python3 {R}/swing-2024/published.py swing 64x64"),
    ],
}


def attempt(name, command, keep=True):
    began = time.monotonic()
    path = f"{OUT}/{name}.txt"
    with open(path if keep else os.devnull, "wb") as out:
        done = subprocess.run(["bash", "-c", command], cwd=WORK, stdout=out, stderr=subprocess.PIPE)
    took = time.monotonic() - began
    if done.returncode:
        last = done.stderr.decode(errors="replace").strip()[-600:].replace("\n", " | ")
        print(f"@{name} FAILED {done.returncode} after {took:.0f} s: {last}", flush=True)
        return False
    if keep:
        text = open(path, "rb").read()
        print(f"@{name} {took:.1f} s {text.count(10)} lines {hashlib.sha256(text).hexdigest()[:16]}", flush=True)
    return True


def main():
    group = sys.argv[1]
    for path in (WORK, OUT):
        os.makedirs(path, exist_ok=True)
    cases = [times.CASES[name] for name in TIMED.get(group, [])]
    words = " ".join(" ".join([*before, own]) for before, _, own in cases)
    words += " " + " ".join(command for _, command in MORE.get(group, []))
    examples = {f[:-3] for f in os.listdir("examples") if f.endswith(".rs")}
    examples |= {d for d in os.listdir("examples") if os.path.isdir(f"examples/{d}")}
    wanted = sorted(example for example in examples if example in words.replace("/", " ").split())
    if wanted:
        cargo = "cargo build --release --locked --features mimalloc".split()
        subprocess.run([*cargo, *(f"--example={example}" for example in wanted)], check=True)
    os.environ["PATH"] = f"{ROOT}/target/release/examples:{os.environ['PATH']}"
    fine = True
    for name, (before, other, own) in zip(TIMED.get(group, []), cases):
        if all([attempt(f"{name}-before", command, False) for command in before]):
            fine &= attempt(f"{name}-other", other)
            fine &= attempt(f"{name}-margay", own)
        else:
            fine = False
    for name, command in MORE.get(group, []):
        fine &= attempt(name, command)
    # the flows too
    for file in os.listdir(WORK):
        if file.endswith((".txt", ".cm")) and os.path.getsize(f"{WORK}/{file}") < 200e6:
            text = open(f"{WORK}/{file}", "rb").read()
            print(f"@input {file} {hashlib.sha256(text).hexdigest()[:16]}", flush=True)
    sys.exit(not fine)


if __name__ == "__main__":
    main()
