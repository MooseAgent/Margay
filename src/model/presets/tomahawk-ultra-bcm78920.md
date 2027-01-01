# tomahawk-ultra-bcm78920

Broadcom's Tomahawk Ultra switch chip, the BCM78920 series, <https://www.broadcom.com/products/ethernet-connectivity/switching/strataxgs/bcm78920-series>. Read on 2026-12-25, with Broadcom's [blog](https://www.broadcom.com/blog/tomahawk-ultra-ethernet-to-the-rescue-for-hpc-and-ai-scale-up) and [release](https://www.broadcom.com/company/news/product-releases/63341).

| Preset | Value | Where it stands |
| --- | --- | --- |
| `LATENCY` | 250 ns | Broadcom gives 250 ns of latency at full load. A [summary of its presentation](https://vimeo.com/1118828682) says they run from the first bit in to the first bit out |

A switch in margay counts its latency from the last bit of a packet. With `Network::cut_through(0)` it counts from the first bit, as this figure does. The chip also has link layer retry (`Link::retry`) and credit-based flow control (`Cbfc`).
