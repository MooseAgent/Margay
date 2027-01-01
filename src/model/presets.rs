//! configurations read from papers, software and standards. each source has a module of
//! its own under the name its authors gave it with its year or release, in lower case:
//! `dctcp-2010` is `dctcp_2010`, `linux-6.18` is `linux_6_18`. a paper whose subject has
//! no name goes by its first author: `mathis-1997`. the file of that name beside the
//! module is its documentation: every number taken, and where it was read. a number the
//! source does not give is margay's choice, and the file says so

pub mod abm_2022;
pub mod appenzeller_2004;
pub mod bbr_2016;
pub mod bfc_2022;
pub mod bfc_ns3_nsdi2022_2d3a229;
pub mod bolt_2023;
pub mod c_through_2010;
pub mod conga_2014;
pub mod conweave_ns3_236a801;
pub mod csg_htsim_841d9e7;
pub mod dcpim_2022;
pub mod dcqcn_2015;
pub mod dctcp_2010;
pub mod draft_ietf_ccwg_bbr_07;
pub mod enachescu_2006;
pub mod flowbender_2014;
pub mod hermes_2017;
pub mod homa_2018;
pub mod hpcc_2019;
pub mod ieee_802_3dj_2026;
pub mod infiniflow_2026;
pub mod ipronics_one_32;
pub mod irn_2018;
pub mod linkguardian_2023;
pub mod linux_6_18;
pub mod low_2000;
pub mod mathis_1997;
pub mod mission_apollo_2022;
pub mod mixnet_2025;
pub mod mrc_2026;
pub mod ndp_2017;
pub mod negotiator_2024;
pub mod ns2_xpass_f4e38bc;
pub mod ns3_datacenter_4dd55d8;
pub mod ns3_load_balance_41a1350;
pub mod ns_3_49;
pub mod opera_sim_c098613;
pub mod opus_2026;
pub mod pfabric_2013;
pub mod phost_2015;
pub mod pias_2015;
pub mod retcp_2020;
pub mod reverie_2024;
pub mod rfc_9438;
pub mod rotornet_2017;
pub mod shoal_2019;
pub mod sird_2025;
pub mod swing_2024;
pub mod tdtcp_2022;
pub mod tomahawk_ultra_bcm78920;
pub mod trafficgenerator_8e7c516;
pub mod ucmp_2024;
pub mod ue_1_1;
pub mod uet_htsim_65ea315;
pub mod vasudevan_2009;

/// where the numbers of a module of presets were read. a configuration of your own can
/// have one too
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Source {
    /// unique: the name its authors gave it, or the family name of its first author, and
    /// its year or release, in lower case with hyphens
    pub name: &'static str,
    /// the paper, release or standard
    pub title: &'static str,
    /// where to read it
    pub link: &'static str,
    /// every number taken from it and where in it it stands: the file beside the module
    pub notes: &'static str,
}

/// every source in this crate, by name
pub const ALL: &[&Source] = &[
    &abm_2022::SOURCE,
    &appenzeller_2004::SOURCE,
    &bbr_2016::SOURCE,
    &bfc_2022::SOURCE,
    &bfc_ns3_nsdi2022_2d3a229::SOURCE,
    &bolt_2023::SOURCE,
    &c_through_2010::SOURCE,
    &conga_2014::SOURCE,
    &conweave_ns3_236a801::SOURCE,
    &csg_htsim_841d9e7::SOURCE,
    &dcpim_2022::SOURCE,
    &dcqcn_2015::SOURCE,
    &dctcp_2010::SOURCE,
    &draft_ietf_ccwg_bbr_07::SOURCE,
    &enachescu_2006::SOURCE,
    &flowbender_2014::SOURCE,
    &hermes_2017::SOURCE,
    &homa_2018::SOURCE,
    &hpcc_2019::SOURCE,
    &ieee_802_3dj_2026::SOURCE,
    &infiniflow_2026::SOURCE,
    &ipronics_one_32::SOURCE,
    &irn_2018::SOURCE,
    &linkguardian_2023::SOURCE,
    &linux_6_18::SOURCE,
    &low_2000::SOURCE,
    &mathis_1997::SOURCE,
    &mission_apollo_2022::SOURCE,
    &mixnet_2025::SOURCE,
    &mrc_2026::SOURCE,
    &ndp_2017::SOURCE,
    &negotiator_2024::SOURCE,
    &ns_3_49::SOURCE,
    &ns2_xpass_f4e38bc::SOURCE,
    &ns3_datacenter_4dd55d8::SOURCE,
    &ns3_load_balance_41a1350::SOURCE,
    &opera_sim_c098613::SOURCE,
    &opus_2026::SOURCE,
    &pfabric_2013::SOURCE,
    &phost_2015::SOURCE,
    &pias_2015::SOURCE,
    &retcp_2020::SOURCE,
    &reverie_2024::SOURCE,
    &rfc_9438::SOURCE,
    &rotornet_2017::SOURCE,
    &shoal_2019::SOURCE,
    &sird_2025::SOURCE,
    &swing_2024::SOURCE,
    &tdtcp_2022::SOURCE,
    &tomahawk_ultra_bcm78920::SOURCE,
    &trafficgenerator_8e7c516::SOURCE,
    &ucmp_2024::SOURCE,
    &ue_1_1::SOURCE,
    &uet_htsim_65ea315::SOURCE,
    &vasudevan_2009::SOURCE,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MarkAt;
    use crate::model::tcp::EcnMode;
    use crate::model::workload::FlowSizeCdf;

    /// the published sizes are distributions, and their means by hand: each stretch has
    /// half the sum of its two sizes for its share of flows
    #[test]
    fn published_sizes_are_well_formed() {
        for (sizes, mean, largest) in [
            (hpcc_2019::WEB_SEARCH, 1_711_250, 30_000_000),
            (hpcc_2019::HADOOP, 120_420, 10_000_000),
            (
                trafficgenerator_8e7c516::DATA_MINING,
                12_658_198,
                1_000_000_000,
            ),
        ] {
            assert_eq!(FlowSizeCdf::new(sizes.points()), Ok(sizes));
            assert_eq!(sizes.mean(), mean);
            assert_eq!(sizes.quantile(u64::MAX), largest - 1);
        }
    }

    /// the paper's thresholds are in packets of 1,500 bytes, and the kernel's times in ms
    #[test]
    fn presets_say_what_their_notes_say() {
        assert_eq!(dctcp_2010::MARKING_1G.kmin, 30_000);
        let ten = dctcp_2010::MARKING_10G;
        assert_eq!(
            (ten.kmin, ten.kmax, ten.at),
            (97_500, 97_500, MarkAt::Enqueue)
        );
        let linux = linux_6_18::TCP_DCTCP;
        assert_eq!(linux.initial_window, 10);
        assert_eq!(linux.min_rto.as_ps(), 200_000_000_000);
        assert_eq!(
            linux.delayed_ack.map(|wait| wait.as_ps()),
            Some(40_000_000_000)
        );
        assert_eq!(linux.ecn, EcnMode::Dctcp(linux_6_18::DCTCP));
        assert_eq!(linux_6_18::TCP.ecn, EcnMode::Off);
        assert_eq!(ns_3_49::TCP_DCTCP.min_rto.as_ps(), 1_000_000_000_000);
        assert_eq!(
            ndp_2017::ndp(crate::model::Speed::gbps(10)).initial_window,
            30
        );
        let htsim = csg_htsim_841d9e7::ndp(crate::model::Speed::gbps(100));
        // 9,064 bytes at 100 Gb/s, over 0.99
        assert_eq!(
            (htsim.initial_window, htsim.pull_interval.as_ps()),
            (15, 732_444)
        );
        let fabric = pfabric_2013::FABRIC;
        assert_eq!(fabric.leaves * fabric.hosts_per_leaf, 144);
        let link = ieee_802_3dj_2026::ethernet(800, tomahawk_ultra_bcm78920::LATENCY);
        assert_eq!(
            (link.speed.time(1).as_ps(), link.preamble, link.ifg),
            (10, 8, 12)
        );
    }

    /// a name is the same everywhere: lower case letters, digits and dots in words joined
    /// by hyphens. the notes of a source start with its name and link back to it
    #[test]
    fn every_source_has_one_name_and_notes_that_link_back() {
        let word = |word: &str| {
            let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.';
            !word.is_empty() && word.chars().all(plain)
        };
        for (at, source) in ALL.iter().enumerate() {
            let name = source.name;
            assert!(name.contains('-') && name.split('-').all(word), "{name}");
            assert!(source.notes.starts_with(&format!("# {name}\n")), "{name}");
            assert!(source.notes.contains(source.link), "{name}");
            assert!(source.link.starts_with("https://"), "{name}");
            assert!(!source.title.is_empty(), "{name}");
            // in order of name, so that none comes twice
            assert!(at == 0 || ALL[at - 1].name < name, "{name}");
        }
        let modules = include_str!("presets.rs").matches("\npub mod ").count();
        assert_eq!(ALL.len(), modules);
    }
}
