#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""times margay beside the simulators that the pages compare it with, on the same flows.

  reproductions/times.py [turns=3] [core=1] [list | case ..]

builds margay, and then works in target/times. a case is a line of `CASES`, and all run unless
some are named. the script of a case fetches and builds the other simulator in its first run. both
programs run in turn on one core, `turns` times after one that does not count. prints each run: case,
program, wall time and CPU time in seconds, and instructions in user mode, or 0 where perf cannot
count them. then the least wall time of both, and how many times as long the other one takes. compare
that ratio between machines, not the times: runners of one kind have different CPUs.
"""

import os
import resource
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = f"{ROOT}/target/times"
R = f"{ROOT}/reproductions"
UET = f"{ROOT}/target/uet-htsim/htsim/sim/datacenter/connection_matrices"
CSG = f"{ROOT}/target/csg-htsim/sim/datacenter/connection_matrices"
OPERA = f"{ROOT}/target/opera-sim"
OPERA_FLOWS = f"{OPERA}/Figure9_websearch/opera/traffic_gen/flows_10percLLload_1sec_648hosts.htsim"
MOTIVATION = (
    f"{ROOT}/target/infiniflow/ns-3/simulator/ns-3-infiniband/examples/SharedCredit-FC/3-motivation"
)
SIZES = "RpcTransportDesign/OMNeT++Simulation/homatransport/sizeDistributions"
HOMA = f"{ROOT}/target/homa-sizes/{SIZES}"
HOMA_SIZES = (
    f"{R}/fetch.sh {ROOT}/target/homa-sizes https://github.com/PlatformLab/HomaSimulation "
    "ab09ecbf2c61b07271a1d797ff34ef3bacdbe723"
)
SIRD = f"{ROOT}/target/sird-simulator/scripts/r2p2/coord/config/homa-size-distributions"
SIRD_SIZES = (
    f"{R}/fetch.sh {ROOT}/target/sird-simulator https://github.com/epfl-dcsl/SIRD-Simulator "
    f"c5f80e5c26d64ece607a036446336f570eae7908 {R}/sird-2025/sird-simulator.patch"
)
# has its generators of flows there. it does not know the argument
CSG_HTSIM = f"{R}/csg-htsim.sh htsim_ndp -fetch || true"

# by name: what to do before, the other simulator, and margay
CASES = {
    # htsim
    "ue-1.1": (
        [],
        f"{R}/uet-htsim.sh -tm {UET}/perm_1024n_1024c_0u_2000000b.cm -sender_cc_only -end 200000 "
        "-seed 1 -o log",
        f"ue_1_1 16 {UET}/perm_1024n_1024c_0u_2000000b.cm seed=1 cc=nscc",
    ),
    "ndp-2017": (
        [CSG_HTSIM, f"python3 {CSG}/gen_permutation.py ndp.cm 432 432 20000000 0 1"],
        f"{R}/csg-htsim.sh htsim_ndp -nodes 432 -tm ndp.cm -strat perm -end 200000 -seed 13 -o log",
        "ndp_2017 12 ndp.cm",
    ),
    "eqds-2022": (
        [CSG_HTSIM, f"python3 {CSG}/gen_permutation.py perm.cm 1024 1024 2000000 0 1"],
        f"{R}/csg-htsim.sh htsim_eqds -nodes 1024 -tm perm.cm -end 10000000 -seed 1 -o log",
        "eqds_2022 16 perm.cm seed=1",
    ),
    "swift-2020": (
        [CSG_HTSIM, f"python3 {CSG}/gen_permutation.py perm.cm 1024 1024 2000000 0 1"],
        f"{R}/swift-2020/htsim.sh perm.cm",
        "swift_2020 16 perm.cm",
    ),
    "mptcp-2011": (
        [CSG_HTSIM, f"python3 {CSG}/gen_permutation.py mptcp.cm 128 128 2000000 0 1"],
        f"{R}/mptcp-2011/htsim.sh mptcp.cm 8 lia",
        "mptcp_2011 permutation 8 mptcp.cm subflows=8 cc=lia",
    ),
    "opera-2020": (
        [],
        f"{R}/opera-2020/opera-sim.sh 10 100",
        f"opera_2020 '{OPERA}/topologies/dynexp_N=108_k=12_1path.txt' {OPERA_FLOWS} until=100",
    ),
    # ns-2
    "pfabric-2013": (
        ["pfabric_2013 load=800 ms=200 write=pfabric.txt"],
        f"{R}/pias-2015/ns-2.sh pfabric.txt scheme=pfabric paper=pfabric-2013",
        "pfabric_2013 flows=pfabric.txt",
    ),
    "pias-2015": (
        ["pfabric_2013 paper=pias-2015 scheme=pias load=800 ms=100 write=pias.txt"],
        f"{R}/pias-2015/ns-2.sh pias.txt scheme=pias load=800",
        "pfabric_2013 paper=pias-2015 scheme=pias load=800 flows=pias.txt",
    ),
    "expresspass-2017": (
        ["expresspass_2017 flows us=100000 >expresspass.txt"],
        f"{R}/expresspass-2017/ns-2.sh fat-tree expresspass.txt",
        "expresspass_2017 fat-tree expresspass.txt",
    ),
    "sird-2025": (
        [SIRD_SIZES, f"sird_2025 {SIRD} load=70 us=10000 write=sird.txt"],
        f"{R}/sird-2025/ns-2.sh sird.txt 0.01",
        f"sird_2025 {SIRD} load=70 us=10000 warm=0 flows=sird.txt",
    ),
    # YAPS
    "phost-2015": (
        ["pfabric_2013 paper=phost-2015 scheme=phost ms=100 write=phost.txt"],
        f"{R}/phost-2015/yaps.sh phost.txt phost",
        "pfabric_2013 paper=phost-2015 scheme=phost flows=phost.txt",
    ),
    "dcpim-2022": (
        ["pfabric_2013 paper=dcpim-2022 scheme=dcpim workload=imc10 ms=10 write=dcpim.txt"],
        f"{R}/dcpim-2022/dcpim.sh dcpim.txt",
        "pfabric_2013 paper=dcpim-2022 scheme=dcpim workload=imc10 flows=dcpim.txt",
    ),
    # ns-3
    "hpcc-2019": (
        [
            f"{R}/fetch.sh {ROOT}/target/hpcc "
            "https://github.com/alibaba-edu/High-Precision-Congestion-Control "
            "9f4be2a9ead8a90e8bf732c66bd758c00e58e5be",
            f"cp {ROOT}/target/hpcc/simulation/mix/fat.txt .",
            "hpcc_2019 fat.txt flows load=50 >hpcc.txt",
        ],
        f"{R}/hpcc-2019/ns-3.sh fat.txt hpcc.txt hpcc 12",
        "hpcc_2019 fat.txt hpcc.txt hpcc until=12000",
    ),
    "irn-2018": (
        ["irn_2018 flows seed=1 >irn.txt"],
        f"{R}/irn-2018/ns-3.sh irn.txt irn",
        "irn_2018 leaf-spine irn irn.txt",
    ),
    "conweave-2023": (
        ["conweave_2023 flows load=80 >conweave.txt"],
        f"{R}/conweave-2023/ns-3.sh conweave.txt irn conweave",
        "conweave_2023 fabric conweave.txt lb=conweave loss=irn",
    ),
    "reverie-2024": (
        ["reverie_2024 tcp=40 write=reverie.txt"],
        f"{R}/reverie-2024/ns-3.sh reverie.txt reverie",
        "reverie_2024 flows=reverie.txt",
    ),
    "abm-2022": (
        ["abm_2022 buffer=dt racks=2 load=40 write=abm.txt"],
        f"{R}/abm-2022/ns-3.sh abm.txt dt",
        "abm_2022 buffer=dt racks=2 load=40 flows=abm.txt",
    ),
    "bfc-2022": (
        [
            HOMA_SIZES,
            f"bfc_2022 flows sizes={HOMA}/Google_AllRPC.txt load=55 incast=1 >bfc.txt",
        ],
        f"{R}/bfc-2022/ns-3.sh bfc.txt",
        "bfc_2022 fabric bfc.txt",
    ),
    "infiniflow-2026": (
        [f"{R}/infiniflow-2026/ns-3.sh victim cbfc 1"],
        f"{R}/infiniflow-2026/ns-3.sh fabric cbfc {MOTIVATION}/flows/W4_load160-sigma2_8.txt 8 100000",
        f"infiniflow_2026 fabric flows={MOTIVATION}/flows/W4_load160-sigma2_8.txt lanes=8 kb=100000 "
        "byte=79 paths=ns-3",
    ),
    "conga-2014": (
        [f"{R}/conga-2014/ns-3.sh Conga 0.7 >conga.txt"],
        f"{R}/conga-2014/ns-3.sh Conga 0.7",
        "conga_2014 conga.txt lb=conga until=800",
    ),
    "dctcp-2010": (
        [],
        f"{R}/ns-3.sh {R}/dctcp-2010/ns-3.cc --flows=40 --time=1",
        "dctcp_2010 40 1",
    ),
    "bbr-2016": (
        [],
        f"{R}/ns-3.sh {R}/bbr-2016/ns-3.cc --loss=100 --queue=5000",
        "bbr_2016 loss=100 queue=5000",
    ),
    # written for one design
    "shoal-2019": (
        ["shoal_2019 nodes=128 count=20000 write=shoal.txt"],
        f"{R}/shoal-2019/shoal.sh shoal.txt 128",
        "shoal_2019 nodes=128 flows=shoal.txt",
    ),
    # OMNeT++
    "homa-2018": (
        [HOMA_SIZES, f"homa_2018 {HOMA} workload=5 left=1 ms=50 warm=0 write=homa.txt"],
        f"{R}/homa-2018/homasim.sh homa.txt 7",
        f"homa_2018 {HOMA} workload=5 left=1 ms=50 warm=0",
    ),
}


def shell(command, out):
    """of a command that succeeds. the output of one that does not is the message"""
    with tempfile.TemporaryFile() as errors:
        done = subprocess.run(["bash", "-c", command], cwd=WORK, stdout=out, stderr=errors)
        if done.returncode:
            errors.seek(0)
            sys.exit(f"{command}\n{errors.read().decode(errors='replace')[-2000:]}")


def counter():
    """the command that counts instructions, if the machine lets it"""
    found = [shutil.which("perf"), *sorted(find("/usr/lib", "perf"))]
    for perf in filter(None, found):
        command = f"{perf} stat -x, -e instructions:u -o counts"
        done = subprocess.run(f"{command} true", shell=True, cwd=WORK, capture_output=True)
        if done.returncode == 0 and counted():
            return command + " "
    return ""


def find(top, name):
    for where in sorted(os.listdir(top)):
        if where.startswith("linux-tools"):
            for path, _, files in os.walk(f"{top}/{where}", followlinks=True):
                if name in files:
                    yield f"{path}/{name}"


def counted():
    for line in open(f"{WORK}/counts"):
        if "instructions" in line and line[0].isdigit():
            return int(line.split(",")[0])
    return 0


def timed(command, count, core):
    """wall time, CPU time and instructions"""
    before, start = resource.getrusage(resource.RUSAGE_CHILDREN), time.monotonic()
    shell(f"{count}taskset -c {core} bash -c '{quoted(command)}'", subprocess.DEVNULL)
    wall, after = time.monotonic() - start, resource.getrusage(resource.RUSAGE_CHILDREN)
    cpu = after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime
    return wall, cpu, counted() if count else 0


def quoted(command):
    return command.replace("'", "'\\''")


def main():
    settings = dict(word.split("=") for word in sys.argv[1:] if "=" in word)
    turns, core = int(settings.pop("turns", 3)), int(settings.pop("core", 1))
    names = [word for word in sys.argv[1:] if "=" not in word]
    if settings or not set(names) <= {"list", *CASES}:
        sys.exit(__doc__)
    if names == ["list"]:
        return print(*CASES, sep="\n")
    os.makedirs(WORK, exist_ok=True)
    names = names or list(CASES)
    examples = {CASES[name][2].split()[0] for name in names}
    cargo = "cargo build --release --locked --features mimalloc".split()
    cargo += [f"--example={example}" for example in sorted(examples)]
    subprocess.run(cargo, cwd=ROOT, check=True)
    target = os.environ.get("CARGO_TARGET_DIR", f"{ROOT}/target")
    os.environ["PATH"] = f"{os.path.abspath(target)}/release/examples:{os.environ['PATH']}"
    count, rows = counter(), []
    for name in names:
        before, *programs = CASES[name]
        for command in before:
            shell(command, subprocess.DEVNULL)
        runs = ([], [])
        for turn in range(turns + 1):
            for who, command in enumerate(programs):
                run = timed(command, count, core)
                if turn > 0:
                    runs[who].append(run)
                    label = ("other", "margay")[who]
                    print(f"{name} {label} {run[0]:.3f} {run[1]:.3f} {run[2]}", flush=True)
        other, own = (min(run[0] for run in some) for some in runs)
        rows.append(f"{name:18} {other:9.2f} s {own:9.3f} s {other / own:7.1f}x")
    print(f"\n{'case':18} {'other':>11} {'margay':>11} {'ratio':>8}", *rows, sep="\n")


if __name__ == "__main__":
    main()
