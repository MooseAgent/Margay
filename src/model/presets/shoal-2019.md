# shoal-2019

Shrivastav, Valadarsky, Ballani, Costa, Lee, Wang, Agarwal and Weatherspoon, "[Shoal: A Network Architecture for Disaggregated Racks](https://www.usenix.org/conference/nsdi19/presentation/shrivastav)", NSDI 2019. Read on 2027-01-01 in a [copy of the first author](https://web.ics.purdue.edu/~vshriva/courses/papers/shoal_2019.pdf), through a tool that answers questions about the document. The [simulator](https://github.com/vishal1303/shoal) of its authors was read at commit `9084858`.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `SHOAL.nodes` | 512 | section 7.1, and `NUM_OF_NODES` in `params.h` |
| `cell_size`, `header_size` | 64 and 8 bytes | sections 3.5 and 7.1, and the defaults of `run.sh` |
| `slot`, `guard` | 5.632 ns and 0.512 ns | `driver.c`: 5.12 ns for a cell, and 10% more. Section 7.1 has 4 links of 25 Gb/s per node, and on each a slot of 23.25 ns with a guard band of 2.75 ns. An epoch takes 2.9 µs in both |
| `slow_start` | none | the default of `run.sh`. With `-i`, a flow puts a cell in a queue of `2^n` cells only once it is `n` intervals old. That is the rule of section 3.3.3 for new flows |
| `LINK` | 100 Gb/s and 1 ps | section 7.1. The simulator has no propagation delay, and 1 ps is the least in margay |
