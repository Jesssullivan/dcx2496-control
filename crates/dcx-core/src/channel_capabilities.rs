//! Offline channel projection of the reviewed protocol layout.

use std::collections::BTreeSet;

use crate::layout::{self, BandField, OutputField};

#[derive(serde::Serialize)]
pub struct ChannelCapabilities {
    pub lane: String,
    pub parameter_channel: u8,
    pub scope: &'static str,
    pub reviewed: BTreeSet<Control>,
    pub linked_crossovers: Vec<CrossoverLink>,
}

#[derive(serde::Serialize)]
pub struct CrossoverLink {
    pub driver: String,
    pub follower: String,
    pub evidence: &'static str,
}

#[derive(serde::Serialize)]
pub struct CapabilityCatalog {
    pub schema_version: &'static str,
    pub evidence: &'static str,
    pub unreviewed: [&'static str; 2],
    pub channels: Vec<ChannelCapabilities>,
}

#[derive(serde::Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Control {
    pub id: &'static str,
    pub label: &'static str,
}

fn control(field: OutputField) -> Control {
    let (id, label) = match field {
        OutputField::InputSum => ("input_sum", "Input sum selection"),
        OutputField::InputGain { .. } | OutputField::Gain => ("gain", "Gain"),
        OutputField::Mute => ("mute", "Mute"),
        OutputField::Source => ("source", "Input source"),
        OutputField::EqEnabled | OutputField::EqCount => ("eq_bank", "EQ enable and band count"),
        OutputField::Band {
            field: BandField::Kind | BandField::Slope,
            ..
        } => ("peq_shape", "Bell, low shelf and high shelf"),
        OutputField::Band { .. } => ("peq_band", "Band frequency, gain and Q"),
        OutputField::DelayEnabled | OutputField::ShortDelay | OutputField::LongDelay => {
            ("delay", "Delay enable, short and long delay")
        }
        OutputField::HighPassType | OutputField::HighPassFrequency => {
            ("high_pass_crossover", "High-pass crossover")
        }
        OutputField::LowPassType | OutputField::LowPassFrequency => {
            ("low_pass_crossover", "Low-pass crossover")
        }
        OutputField::LimiterEnabled
        | OutputField::LimiterThreshold
        | OutputField::LimiterRelease => ("limiter", "Limiter enable, threshold and release"),
        OutputField::Polarity => ("polarity", "Polarity"),
    };
    Control { id, label }
}

/// Project reviewed controls without opening a device or granting write authority.
///
/// # Panics
///
/// A linked crossover in the compiled layout must have reviewed endpoints.
pub fn catalog() -> CapabilityCatalog {
    let mut channels = Vec::new();
    let mut add = |lane: String, parameter_channel, scope| {
        let reviewed = (0..=0x7f)
            .filter_map(|parameter| layout::reviewed_address(parameter_channel, parameter))
            .map(|address| control(address.field))
            .collect();
        let linked_crossovers = layout::LINKED_CROSSOVERS
            .iter()
            .filter(|link| link.driver.0 == parameter_channel)
            .map(|link| {
                let field = |(channel, parameter)| {
                    let address = layout::reviewed_address(channel, parameter)
                        .expect("linked crossover must reference a reviewed field");
                    format!("O{}.{}", address.output, address.field.label())
                };
                CrossoverLink {
                    driver: field(link.driver),
                    follower: field(link.follower),
                    evidence: link.evidence.label(),
                }
            })
            .collect();
        channels.push(ChannelCapabilities {
            lane,
            parameter_channel,
            scope,
            reviewed,
            linked_crossovers,
        });
    };
    add("Setup".to_owned(), layout::SETUP_CHANNEL, "Device setup");
    for (channel, lane) in
        (layout::FIRST_INPUT_CHANNEL..layout::FIRST_OUTPUT_CHANNEL).zip(["A", "B", "C", "SUM"])
    {
        add(lane.to_owned(), channel, "DCX input");
    }
    for output in 1..=layout::OUTPUT_COUNT {
        add(
            format!("O{output}"),
            layout::output_channel(output),
            "Shared output bus",
        );
    }
    CapabilityCatalog {
        schema_version: "dcx.channel-capabilities/v1",
        evidence: "Reviewed protocol layout only. Current state and write eligibility require a snapshot and plan. Dynamic EQ and compressor controls have no reviewed addresses. Output processing affects every source on the bus.",
        unreviewed: ["dynamic_eq", "compressor"],
        channels,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn au_resource_matches_the_reviewed_layout() {
        let resource = include_str!("../../../apple/DCXControlAU/channel-capabilities.json");
        assert_eq!(
            serde_json::to_string_pretty(&catalog()).unwrap(),
            resource.trim_end()
        );
    }

    #[test]
    fn input_processing_and_output_protection_keep_their_scope() {
        let lanes = catalog().channels;
        let controls = |lane| {
            lanes
                .iter()
                .find(|c| c.lane == lane)
                .unwrap()
                .reviewed
                .iter()
                .map(|x| x.id)
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(controls("C"), BTreeSet::from(["gain"]));
        assert!(controls("SUM").is_empty());
        assert!(controls("O4").is_superset(&BTreeSet::from([
            "peq_shape",
            "limiter",
            "delay",
            "low_pass_crossover"
        ])));
        assert!(!controls("O5").contains("limiter"));
        assert_eq!(lanes.len(), 11);
        let output = |id| lanes.iter().find(|lane| lane.lane == id).unwrap();
        assert_eq!(output("O4").linked_crossovers[0].evidence, "observed");
        assert_eq!(
            output("O3").linked_crossovers[0].evidence,
            "inferred_unverified"
        );
    }
}
