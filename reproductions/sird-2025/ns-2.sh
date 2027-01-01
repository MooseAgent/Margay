#!/bin/bash
# SPDX-License-Identifier: MIT
#
# SIRD in the authors' ns-2, on the messages that examples/sird_2025.rs has written. prints what
# that does with `each=1`: a line `from to bytes start ns` for each message that arrives, and then
# what the leaves hold.
#
#   reproductions/sird-2025/ns-2.sh <messages> <seconds> [scheme=sird] [workload=b] [core=400]
#
# simulates so many seconds of sird, homa or expresspass, with links of `core` Gb/s to the spines.
# Homa divides its classes by the sizes of `workload`. the first run fetches the simulator into
# target/sird-simulator, with sird-simulator.patch applied, and builds it with the packages
# tcl-dev, tk-dev, libotcl1-dev, libtclcl1-dev, tclcl, libx11-dev and libxext-dev of Debian or
# Ubuntu. SIRD_SIMULATOR names another place.
set -euo pipefail

commit=c5f80e5c26d64ece607a036446336f570eae7908
usage() { sed -n '8p' "$0" >&2; exit 2; }
[ $# -ge 2 ] || usage
messages=$(realpath "$1") seconds=$2 scheme=sird workload=b core=400
for word in "${@:3}"; do
    case $word in
    scheme=* | workload=* | core=*) declare "$word" ;;
    *) usage ;;
    esac
done
case $scheme in
sird) scheme=micro-hybrid ;;
homa) ;;
expresspass) scheme=xpass ;;
*) usage ;;
esac
here=$(cd "$(dirname "$0")" && pwd)
root=$here/../..
tree=${SIRD_SIMULATOR:-$root/target/sird-simulator}
"$root/reproductions/fetch.sh" "$tree" https://github.com/epfl-dcsl/SIRD-Simulator "$commit" \
    "$here/sird-simulator.patch"
tree=$(cd "$tree" && pwd)
ns=$tree/ns2.34/ns-2.34/ns
if [ ! -x "$ns" ]; then
    DEB_HOST_MULTIARCH=$(cc -print-multiarch)
    export DEB_HOST_MULTIARCH
    # its configure tests are C of before 1999, and it does not know the name aarch64
    (
        cd "$(dirname "$ns")" && mkdir -p gen &&
            sh ./configure --build="$(uname -m | sed s/aarch64/arm/)-linux-gnu" \
                --disable-stl --with-tcl-ver=8.6 --with-tk-ver=8.6 \
                --x-includes=/usr/include --x-libraries="/usr/lib/$DEB_HOST_MULTIARCH" \
                CFLAGS="-w -O2 -std=gnu89" CXXFLAGS="-w -O2 -fpermissive" &&
            make -j"$(nproc)" ns CCOPT="-O2 -w -fpermissive -DUSE_INTERP_RESULT"
    ) >"$tree/build.log" 2>&1 || { echo "build failed: $tree/build.log" >&2; exit 1; }
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
scripts=$tree/scripts/r2p2
cd "$work"
# Homa reads the sizes of messages from there
ln -s "$scripts/coord/config" config
# the parameters of the paper come from its own scripts, which do not check for unset variables
set +u
source "$scripts/coord/config/common.sh"
source "$scripts/coord/config/nsdi25/large-scale-common.default"
source "$scripts/coord/util.sh"
transp_prots=x simulation_name_l=x
# a is W3 of Homa's paper. their runs of it set the scheduled classes, and the others do not
homa_workload_type=$(($(printf '%d' "'$workload") - 94))
[ "$workload" != a ] || homa_adaptive_sched_prio_levels_l=5
req_interval_distr=manual req_target_distr=manual req_size_distr=manual
manual_req_interval_file_l=x mean_req_size_B_l=1000 client_injection_rate_gbps=50
duration_modifier_l=$seconds trace_last_ratio=1.0
set_parameters 0
set_r2p2_cc_scheme "$scheme"
manual_req_interval_file=$messages
root_dir=$work vertigo_mac_files=x experiment_id_prefix=x experiment_id=x
results_path=$work/out q_mon_results_path=$work/out/queues
mkdir -p "$q_mon_results_path"/{aggr_tor,tor_aggr,tor_host,host_tor}
write_tcl_params_to_file params.tcl $required_params >/dev/null
set -u
{
    hosts=$(seq -s ' ' 0 143)
    printf 'set hosts [dict create'
    for host in $hosts; do
        printf ' %s [dict create tor %s client True server True]' "$host" $((host / 16))
    done
    echo ']'
    for tor in {0..8}; do
        for what in hosts clients servers; do
            echo "set tor_${tor}_$what { $(seq -s ' ' $((tor * 16)) $((tor * 16 + 15))) }"
        done
    done
    cat <<T
set client_apps { $hosts }
set server_apps { $hosts }
set num_client_apps 144
set num_server_apps 144
set num_hosts 144
set num_tors 9
set num_aggr 4
set num_spines 0
set leaf_link_speed_gbps 100
set core_link_speed_gbps $core
set core_link_latency_ms 0.0005
set leaf_link_latency_ms 0.00125
set host_placement uniform
T
} >>params.tcl
for step in calc_derivative_params simulation; do
    "$ns" "$scripts/sim-scripts/r2p2cc/$step.tcl" params.tcl 1 >log 2>&1 || {
        tail -n 5 log >&2
        exit 1
    }
done
# the run starts at 10 s
awk '$2 == "rrq" {
    printf "%d %d %d %.0f %.3f\n", $4, $3, $9, ($1 - 10 - $8) * 1e9, $8 * 1e9
}' out/applications_trace.str
# sampled every 10 us: time, the switch, the other end, bytes
awk '{ held[$2, FNR] += $4 }
    END {
        for (at in held) {
            sum += held[at]
            if (held[at] > most) most = held[at]
        }
        printf "a leaf holds %.1f kB, at most %.1f\n", sum / length(held) / 1e3, most / 1e3
    }' out/queues/tor_host/*.q out/queues/tor_aggr/*.q
