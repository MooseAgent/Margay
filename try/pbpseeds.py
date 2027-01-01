# the random tests go over seeds FROM..TO, each caught: pbpseeds.py TREE
import sys
p=sys.argv[1]+'/tests/port_by_port.rs'
s=open(p).read()
s=s.replace("""        println!("seed {seed}");
""","")
for name in ("any_network_fares_the_same_in_both_orders","any_program_fares_the_same_in_both_orders","any_traffic_manager_fares_the_same_in_both_orders","any_port_fares_the_same_in_both_orders"):
    i=s.index("fn %s() {"%name)
    j=s.index("    for seed in ",i); k=s.index("{\n",j)
    s=s[:j]+"    for seed in seeds() {\n        let ran = std::panic::catch_unwind(|| {\n"+s[k+2:]
    m=s.index("        counts = [0, 1, 2].map(|at| counts[at] + ran[at]);\n",j)
    s=s[:m]+"""        ran
        });
        if seed % 10_000 == 9_999 { println!("NAME DONE {seed}"); }
        let Ok(ran) = ran else { println!("NAME FAILS {seed}"); continue; };
""".replace("NAME",name)+s[m:]
s+="""
fn seeds() -> std::ops::Range<u64> {
    let of = |name: &str| std::env::var(name).ok().and_then(|value| value.parse().ok());
    of("FROM").unwrap_or(0)..of("TO").unwrap_or(300)
}
"""
open(p,'w').write(s)
