# infiniflow-2026

InfiniFlow and the 2 kinds of flow control it is compared with: Tian et al., InfiniFlow: Decoupling
Virtual Channel Scalability from Buffer Requirements in Lossless Datacenter Networks, SIGCOMM 2026,
<https://doi.org/10.1145/3789240.3829135>. The numbers are those of the authors' ns-3,
<https://github.com/zerui-tian/infiniflow> at commit 25b9b32, in `ns-3/simulator/ns-3-infiniband`
for credits, `ns-3-roce` for PFC and `ns-3-infiniflow-mmf` for InfiniFlow. Read on 2026-12-29, and
the paper on 2026-12-30. The page `reproductions/infiniflow-2026` lists where the 2 differ.

- Lanes: 0 for flow control, 1 for ACKs, which go first, and the others for data, one packet after
  the other in turn. The flow file gives each flow its lane.
- Buffer: `BUFFER_SIZE` in equal parts for the ports (`P_CNT`) and the lanes (`Q_CNT`).
- `cbfc`: credits of a byte. A switch returns those of a packet as it begins to send it, in a frame of
  its own that waits for the packet on the wire. A host returns them at once. In margay the update
  goes into the packet on the wire, as UE 1.1 has it.
- `pfc`: Xoff at 2/3 of the part of a lane, Xon at 1/3 (`ConfigThreshold`).
- `infiniflow`: `BUFFER_SIZE` in equal parts for the ports, each for all channels of its port. Qmin is
  3 packets and Qmax 6 (`15-evaluation.cc`), of 1,048 bytes each. The limit of a channel starts at
  the buffer of a port (`maxThreshold`) and never exceeds it. A channel with nothing in flight may
  send a packet whatever its limit, which is the paper's least limit of 1 MTU and 1 byte. The ns-3
  has none. A credit update is a frame of 30 bytes, 14 for Ethernet and 16 of its own.
- `roce`: packets of 1,000 bytes with 48 of headers and an ACK of 60 bytes for each. A host sends at
  line rate and has no window: the check of `IsWinBound` is commented out in `qbb-net-device.cc`.
