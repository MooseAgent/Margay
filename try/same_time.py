"""ns-3 turns seconds into time and back with the same bits on every machine"""
LINE = """sed -i -e 's/const long double round = 0.5;/const long double round = 0;/' -e '249,251s/long double/double/' "$ns3/src/core/model/int64x64-128.h"
grep -n "round = 0;\\|const double fhi\\|const double flo" "$ns3/src/core/model/int64x64-128.h" >&2
"""
for path, before in [
    ("reproductions/ns3-datacenter.sh", 'if [ ! -e "$tree/build/build.ninja" ]; then'),
    ("reproductions/infiniflow-2026/ns-3.sh", 'build=$tree/build/$program-$variant-$lanes-$ports'),
]:
    text = open(path).read()
    assert text.count(before) == 1
    open(path, "w").write(text.replace(before, LINE + before))
