# bfc-ns3-nsdi2022-2d3a229

The simulator of the BFC authors, an ns-3, <https://github.com/prateshg/BFC_NS3_NSDI2022/tree/2d3a229303a957d9a8b16ec5b63fea6bbf9d657a>. Read on 2026-12-27. Its rules differ from those of the paper, [`bfc-2022`](bfc-2022.md), in 4 values.

| Preset | Value | Where it stands |
| --- | --- | --- |
| `BFC`, `pause_threshold` | 3 µs | `UpdatePauseState` in `qbb-net-device.cc`: 1.5 times what drains in 2 µs |
| `BFC`, `pause_single` | false | `Send` in `qbb-net-device.cc`: a packet counts only where its flow has more than 1 queued |
| `BFC`, `sticky_time` | 6 µs | `GetCentralArrayIndex` in `qbb-net-device.cc` |
| `BFC`, `flow_table_entries` | 7,200 for each port | `hqCnt` in `broadcom-node.h`: 200 for each of 36 queues |
| `ROCE`, `mss` and `header_size` | 1,000 bytes in all | `packet_payload_size` in `nsdifinal.cc`, which `udp-client.cc` takes headers from |
| `ROCE`, `ack_size` | 30 bytes | `qbb-header.cc`, with 22 bytes of IPv4 and PPP |
