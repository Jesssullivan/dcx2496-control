//! Golden encoder vectors, refusal, ordering, rollback, and dump-consistency
//! tests for typed writes. Every frame here is synthetic; nothing is device
//! evidence. The one external vector is the public `UltradrivePi`
//! `protocol.md` example "set in A gain of device #1 to +6dB".

use super::*;
use crate::{
    ApplyPlanError,
    layout::{DumpLocation, LIMITER_ENABLED_PARAMETER},
    protocol::{DUMP0_RESPONSE_LEN, DUMP1_RESPONSE_LEN, DumpPart},
};

fn identity() -> Vec<u8> {
    let mut frame = vec![0xf0, 0x00, 0x20, 0x32, 0x00, 0x0e, 0x00];
    frame.extend_from_slice(b"SYNTHETIC-IDENTITY");
    frame.push(0xf7);
    frame
}

fn blank_dump(part: u8) -> Vec<u8> {
    let length = if part == 0 {
        DUMP0_RESPONSE_LEN
    } else {
        DUMP1_RESPONSE_LEN
    };
    let mut frame = vec![0; length];
    frame[..7].copy_from_slice(&[0xf0, 0x00, 0x20, 0x32, 0x00, 0x0e, 0x10]);
    frame[12] = part;
    frame[length - 1] = 0xf7;
    frame
}

/// Synthetic state shaped like a plausible bench baseline: O1-O4 unmuted at
/// 0 dB with PEQ off, crossovers off, limiters off at 0 dB threshold, no
/// delay; O5/O6 muted; inputs at 0 dB. PEQ bands sit at code 160, Q code 20,
/// flat bells.
struct Builder {
    dump0: Vec<u8>,
    dump1: Vec<u8>,
}

impl Builder {
    fn new() -> Self {
        let mut builder = Self {
            dump0: blank_dump(0),
            dump1: blank_dump(1),
        };
        for output in 1..=6 {
            let channel = output_channel(output);
            builder.set(channel, MUTE_PARAMETER, u16::from(output >= 5));
            for band in 1..=9 {
                builder.set(channel, band_parameter(band, BandField::Frequency), 160);
                builder.set(channel, band_parameter(band, BandField::Q), 20);
                builder.set(channel, band_parameter(band, BandField::Gain), 150);
                builder.set(channel, band_parameter(band, BandField::Kind), 1);
            }
            if output <= 4 {
                builder.set(channel, GAIN_PARAMETER, 150);
                builder.set(channel, LIMITER_THRESHOLD_PARAMETER, 240);
                builder.set(channel, HIGH_PASS_FREQUENCY_PARAMETER, 0);
                builder.set(channel, LOW_PASS_FREQUENCY_PARAMETER, 320);
            }
        }
        for channel in 1..=3 {
            builder.set(channel, GAIN_PARAMETER, 150);
        }
        builder
    }

    fn set(&mut self, channel: u8, parameter: u8, value: u16) -> &mut Self {
        let location = reviewed_address(channel, parameter).unwrap().location;
        let frame = match location.part() {
            DumpPart::Part0 => &mut self.dump0,
            DumpPart::Part1 => &mut self.dump1,
        };
        location.write(frame, value).unwrap();
        self
    }

    fn snapshot(&self) -> SnapshotV1 {
        SnapshotV1::from_frames(&identity(), &self.dump0, &self.dump1).unwrap()
    }
}

fn baseline() -> SnapshotV1 {
    Builder::new().snapshot()
}

fn plan(changes: Vec<TypedChange>) -> WritePlanV1 {
    WritePlanV1 {
        schema: WRITE_PLAN_SCHEMA.to_owned(),
        device_id: 0,
        allow_routing: false,
        allow_unmute: false,
        allow_protection_change: false,
        changes,
    }
}

fn run(changes: Vec<TypedChange>) -> Result<WriteTransactionV1, TypedWriteError> {
    plan_writes(&baseline(), &plan(changes), &WritePolicyV1::default())
}

fn frame(actions: &[[u8; 4]]) -> String {
    let mut bytes = vec![0xf0, 0x00, 0x20, 0x32, 0x00, 0x0e, 0x20];
    bytes.push(u8::try_from(actions.len()).unwrap());
    for action in actions {
        bytes.extend_from_slice(action);
    }
    bytes.push(0xf7);
    hex_upper(&bytes)
}

fn wires(transaction: &WriteTransactionV1) -> Vec<[u8; 4]> {
    transaction.writes.iter().map(|write| write.wire).collect()
}

#[test]
fn protocol_notes_input_a_gain_example_is_reproduced_exactly() {
    // UltradrivePi protocol.md: "Set in A gain of device #1 to +6dB"
    // F0 00 20 32 00 0E 20 01 01 02 01 52 F7. The policy never admits it;
    // the encoder and frame builder must still reproduce the vector.
    let code = encode_gain("input A", 6.0, 15.0).unwrap();
    assert_eq!(code, 210);
    let action = DirectParameterAction::new(InputName::A.channel(), GAIN_PARAMETER, code).unwrap();
    assert_eq!(
        wire_bytes(DeviceId::new(0).unwrap(), action).unwrap(),
        [0x01, 0x02, 0x01, 0x52]
    );
    let command = DirectParameterCommand::new(DeviceId::new(0).unwrap(), vec![action]).unwrap();
    assert_eq!(
        hex_upper(&command.encode().unwrap()),
        "F0002032000E200101020152F7"
    );
    // The same change as a plan is refused: an input gain stays at 0 dB.
    assert!(matches!(
        run(vec![TypedChange::InputGain {
            input: InputName::A,
            gain_db: 6.0,
        }]),
        Err(TypedWriteError::GainCeiling { .. })
    ));
}

#[test]
fn peq_band_golden_vector_and_exact_rollback() {
    let transaction = run(vec![TypedChange::PeqBand {
        output: 1,
        band: 1,
        filter: PeqKind::Bell,
        frequency_hz: 63.0,
        gain_db: -6.0,
        q: 4.0,
        shelf_slope_db: None,
    }])
    .unwrap();
    // Frequency 53 (63.1 Hz), Q 32 (3.98), gain 90 (-6 dB). The kind is
    // already a bell and is not written. The deepening cut is written first.
    let expected = [
        [0x05, 0x15, 0x00, 0x5a],
        [0x05, 0x13, 0x00, 0x35],
        [0x05, 0x14, 0x00, 0x20],
    ];
    assert_eq!(wires(&transaction), expected);
    assert_eq!(
        transaction.apply_frame_hex.as_deref(),
        Some(frame(&expected).as_str())
    );
    // Rollback is the exact baseline values of exactly those addresses,
    // reversed: Q 20, frequency 160, then gain 150 last.
    let rollback = [
        [0x05, 0x14, 0x00, 0x14],
        [0x05, 0x13, 0x01, 0x20],
        [0x05, 0x15, 0x01, 0x16],
    ];
    assert_eq!(
        transaction.rollback_frame_hex.as_deref(),
        Some(frame(&rollback).as_str())
    );
    assert_eq!(transaction.wire_budget.apply_actions, 3);
    assert_eq!(transaction.wire_budget.apply_frame_bytes, 9 + 4 * 3);
    assert_eq!(transaction.wire_budget.apply_direct_frames, 1);
    assert_eq!(transaction.wire_budget.apply_remote_mode_writes, 5);
    assert_eq!(transaction.wire_budget.rollback_remote_mode_writes, 3);
    assert!(transaction.dry_run);
    // O1 band 1 lives in Dump0 at the transcribed offsets.
    assert_eq!(transaction.writes[0].dump_offsets.part, 0);
    assert_eq!(transaction.writes[1].dump_offsets.low, 752);
}

#[test]
fn shallower_cut_writes_gain_first_and_shelves_carry_slope() {
    let mut builder = Builder::new();
    builder.set(5, band_parameter(2, BandField::Gain), 60);
    let baseline = builder.snapshot();
    let transaction = plan_writes(
        &baseline,
        &plan(vec![TypedChange::PeqBand {
            output: 1,
            band: 2,
            filter: PeqKind::LowShelf,
            frequency_hz: 100.0,
            gain_db: -3.0,
            q: 1.0,
            shelf_slope_db: Some(12),
        }]),
        &WritePolicyV1::default(),
    )
    .unwrap();
    // Gain 60 -> 120 gets shallower: written last, after frequency 74,
    // kind 0 and slope 1, so the moving band is never louder than its end.
    assert_eq!(
        wires(&transaction),
        [
            [0x05, 0x18, 0x00, 0x4a],
            [0x05, 0x1b, 0x00, 0x00],
            [0x05, 0x1c, 0x00, 0x01],
            [0x05, 0x1a, 0x00, 0x78],
        ]
    );
}

#[test]
fn crossover_golden_vectors_for_the_accepted_d1_and_d4_settings() {
    // D1: O1 high-pass LR24 at 80 Hz (code 64, exact). D4: O4 high-pass
    // LR24 at 100 Hz (code 74, 99.4 Hz). Frequency is written before type.
    let transaction = run(vec![
        TypedChange::Crossover {
            output: 1,
            side: CrossoverSide::HighPass,
            filter: CrossoverFilter::LinkwitzRiley24,
            frequency_hz: Some(80.0),
        },
        TypedChange::Crossover {
            output: 4,
            side: CrossoverSide::HighPass,
            filter: CrossoverFilter::LinkwitzRiley24,
            frequency_hz: Some(100.0),
        },
    ])
    .unwrap();
    assert_eq!(
        wires(&transaction),
        [
            [0x05, 0x43, 0x00, 0x40],
            [0x05, 0x42, 0x00, 0x08],
            [0x08, 0x43, 0x00, 0x4a],
            [0x08, 0x42, 0x00, 0x08],
        ]
    );
    assert_eq!(
        transaction.writes[1].after,
        serde_json::json!({"filter": "lr24"})
    );
    // O4 crossover lives in Dump1.
    assert_eq!(transaction.writes[3].dump_offsets.part, 1);
    assert_eq!(transaction.writes[3].dump_offsets.low, 367);
    // Every crossover type code round-trips through its name.
    for code in 0..=10 {
        assert_eq!(CrossoverFilter::from_code(code).unwrap().code(), code);
    }
    assert_eq!(CrossoverFilter::from_code(11), None);
    // Switching a filter off writes only its type.
    let mut builder = Builder::new();
    builder.set(7, LOW_PASS_TYPE_PARAMETER, 8);
    let off = plan_writes(
        &builder.snapshot(),
        &plan(vec![TypedChange::Crossover {
            output: 3,
            side: CrossoverSide::LowPass,
            filter: CrossoverFilter::Off,
            frequency_hz: None,
        }]),
        &WritePolicyV1::default(),
    )
    .unwrap();
    assert_eq!(wires(&off), [[0x07, 0x44, 0x00, 0x00]]);
    // Switching off while moving the corner writes the type first.
    let moved = plan_writes(
        &builder.snapshot(),
        &plan(vec![TypedChange::Crossover {
            output: 3,
            side: CrossoverSide::LowPass,
            filter: CrossoverFilter::Off,
            frequency_hz: Some(80.0),
        }]),
        &WritePolicyV1::default(),
    )
    .unwrap();
    assert_eq!(
        wires(&moved),
        [[0x07, 0x44, 0x00, 0x00], [0x07, 0x45, 0x00, 0x40]]
    );
}

#[test]
fn level_mute_polarity_delay_and_limiter_golden_vectors() {
    let transaction = run(vec![
        TypedChange::OutputGain {
            output: 3,
            gain_db: -6.0,
        },
        TypedChange::OutputMute {
            output: 3,
            muted: true,
        },
        TypedChange::Polarity {
            output: 3,
            inverted: true,
        },
        TypedChange::Delay {
            output: 1,
            enabled: Some(true),
            long_mm: Some(1000),
            short_mm: Some(1716),
        },
        TypedChange::Limiter {
            output: 1,
            enabled: Some(true),
            threshold_db: Some(-12.0),
            release_ms: Some(100.0),
        },
        TypedChange::InputGain {
            input: InputName::C,
            gain_db: -3.0,
        },
    ])
    .unwrap();
    // Phase order: mute on; level/threshold cuts; limiter on and release;
    // then delay and polarity.
    assert_eq!(
        wires(&transaction),
        [
            [0x07, 0x03, 0x00, 0x01],
            [0x07, 0x02, 0x00, 0x5a],
            [0x05, 0x47, 0x00, 0x78],
            [0x03, 0x02, 0x00, 0x78],
            [0x05, 0x48, 0x00, 0x4c],
            [0x05, 0x46, 0x00, 0x01],
            [0x07, 0x49, 0x00, 0x01],
            [0x05, 0x05, 0x00, 0x14],
            [0x05, 0x4b, 0x06, 0x5a],
            [0x05, 0x04, 0x00, 0x01],
        ]
    );
    let input = transaction
        .writes
        .iter()
        .find(|write| write.channel == 3)
        .unwrap();
    assert_eq!(input.output, 0);
    assert_eq!(input.field, "input_c.gain");
    assert_eq!(input.dump_offsets.low, 430);
    assert!((limiter_threshold_db(120) + 12.0).abs() < 1e-9);
    assert!((limiter_release_ms(76) - 100.0).abs() < 2.5);
    assert!((limiter_release_ms(0) - 20.0).abs() < 1e-9);
    assert!((limiter_release_ms(251) - 4000.0).abs() < 1e-6);
}

#[test]
fn every_written_value_lands_at_its_transcribed_dump_offsets() {
    // Offline consistency: for every reviewed address on O1-O4 and inputs
    // A-C, a projected value decodes back from the frame bytes the plan
    // names, and `verify_written_values` passes the exact desired snapshot.
    let base = baseline();
    let mut addresses = Vec::new();
    for channel in (1..=3).chain(5..=8) {
        for parameter in 0..=0x7f_u8 {
            if let Some(address) = reviewed_address(channel, parameter)
                && (address.field.is_typed_write() || address.field == OutputField::Mute)
            {
                addresses.push((channel, parameter, address));
            }
        }
    }
    assert_eq!(addresses.len(), 3 + 4 * 13);
    for (channel, parameter, address) in addresses {
        let current = base.read_reviewed(address);
        // Level and threshold fields are cut; every other field moves one
        // code inside its domain.
        let value = if address.field.is_level() || address.field == OutputField::LimiterThreshold {
            current - 7
        } else if current < address.field.device_max() {
            current + 1
        } else {
            current - 1
        };
        let action = DirectParameterAction::new(channel, parameter, value).unwrap();
        let transaction = ApplyTransactionV1::stage_projected(base.clone(), vec![action]).unwrap();
        let desired = transaction.apply_plan().desired();
        let offsets = DumpOffsetsV1::of(address);
        let frame = desired.frame(if offsets.part == 0 {
            crate::SnapshotSection::Dump0
        } else {
            crate::SnapshotSection::Dump1
        });
        let mut decoded = u16::from(frame[offsets.low] & 0x7f);
        if let Some((carrier, bit)) = offsets.carrier {
            decoded |= u16::from((frame[carrier] >> bit) & 1) << 7;
        }
        if let Some(high) = offsets.high {
            decoded |= u16::from(frame[high] & 0x7f) << 8;
        }
        assert_eq!(decoded, value, "{channel}/{parameter:#04x}");
        let verification = verify_written_values(transaction.apply_plan(), desired).unwrap();
        assert_eq!(verification.status, "consistent");
        assert!(verification.values.iter().all(|value| value.matches));
        // The untouched baseline is not consistent with the plan.
        let stale = verify_written_values(transaction.apply_plan(), &base).unwrap();
        assert_eq!(stale.status, "inconsistent");
        assert!(!stale.values[0].matches);
    }
}

#[test]
fn readback_with_a_foreign_byte_change_is_inconsistent() {
    let transaction = run(vec![TypedChange::OutputGain {
        output: 1,
        gain_db: -1.0,
    }])
    .unwrap();
    let mut builder = Builder::new();
    builder.set(5, GAIN_PARAMETER, 140);
    builder.set(6, GAIN_PARAMETER, 149);
    let mut readback = builder.snapshot();
    // Keep the readback's trailer arbitrary; the foreign O2 gain change is
    // the finding.
    let verification = verify_written_values(&transaction.apply_plan, &readback).unwrap();
    assert_eq!(verification.status, "inconsistent");
    assert!(verification.values[0].matches);
    assert!(verification.uncontained_changes > 0);
    readback = transaction.apply_plan.desired().clone();
    assert_eq!(
        verify_written_values(&transaction.apply_plan, &readback)
            .unwrap()
            .status,
        "consistent"
    );
}

#[test]
fn reserved_outputs_are_never_addressed_and_must_read_muted() {
    for output in [5, 6] {
        assert!(matches!(
            run(vec![TypedChange::OutputGain {
                output,
                gain_db: -3.0
            }]),
            Err(TypedWriteError::ReservedOutput { output: o, .. }) if o == output
        ));
        assert!(matches!(
            run(vec![TypedChange::OutputMute {
                output,
                muted: true
            }]),
            Err(TypedWriteError::ReservedOutput { .. })
        ));
    }
    assert!(matches!(
        run(vec![TypedChange::OutputMute {
            output: 7,
            muted: true
        }]),
        Err(TypedWriteError::InvalidOutput { .. })
    ));
    // A baseline with O6 unmuted refuses every plan, even a harmless cut.
    let mut builder = Builder::new();
    builder.set(10, MUTE_PARAMETER, 0);
    let error = plan_writes(
        &builder.snapshot(),
        &plan(vec![TypedChange::OutputGain {
            output: 1,
            gain_db: -3.0,
        }]),
        &WritePolicyV1::default(),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        TypedWriteError::ReservedOutputUnmuted {
            output: 6,
            value: 0
        }
    ));
}

#[test]
fn rollback_never_addresses_o5_or_o6_and_restores_only_touched_addresses() {
    let transaction = run(vec![
        TypedChange::OutputMute {
            output: 3,
            muted: true,
        },
        TypedChange::Crossover {
            output: 2,
            side: CrossoverSide::HighPass,
            filter: CrossoverFilter::LinkwitzRiley24,
            frequency_hz: Some(80.0),
        },
    ])
    .unwrap();
    let apply: Vec<_> = transaction
        .apply_plan
        .command()
        .unwrap()
        .actions()
        .iter()
        .map(|action| (action.channel(), action.parameter()))
        .collect();
    let rollback: Vec<_> = transaction
        .rollback_plan
        .command()
        .unwrap()
        .actions()
        .iter()
        .map(|action| (action.channel(), action.parameter(), action.value()))
        .collect();
    assert_eq!(apply, [(7, 0x03), (6, 0x43), (6, 0x42)]);
    // Exact reverse, with baseline values: O2 type off, O2 frequency 0, O3
    // unmuted (its baseline), never O5/O6.
    assert_eq!(rollback, [(6, 0x42, 0), (6, 0x43, 0), (7, 0x03, 0)]);
    check_rollback(&transaction.rollback_plan).unwrap();
    assert_eq!(
        transaction
            .apply_plan
            .desired()
            .project_direct_actions(transaction.rollback_plan.command().unwrap().actions())
            .unwrap(),
        baseline()
    );
}

#[test]
fn eq_boosts_are_refused_and_stored_boosts_stay_inactive() {
    assert!(matches!(
        run(vec![TypedChange::PeqBand {
            output: 2,
            band: 1,
            filter: PeqKind::Bell,
            frequency_hz: 1000.0,
            gain_db: 1.0,
            q: 1.0,
            shelf_slope_db: None,
        }]),
        Err(TypedWriteError::EqBoost { .. })
    ));
    // Raising the band count over a stored +3 dB band is a core refusal.
    let mut builder = Builder::new();
    builder.set(6, band_parameter(2, BandField::Gain), 180);
    builder.set(6, EQ_ENABLED_PARAMETER, 1);
    builder.set(6, EQ_COUNT_PARAMETER, 1);
    let error = plan_writes(
        &builder.snapshot(),
        &plan(vec![TypedChange::PeqBandCount {
            output: 2,
            count: 2,
        }]),
        &WritePolicyV1::default(),
    )
    .unwrap_err();
    assert!(matches!(
        error,
        TypedWriteError::Transaction(ApplyTransactionError::Plan(
            ApplyPlanError::StoredBoostActivation {
                output: 2,
                band: 2,
                ..
            }
        ))
    ));
}

#[test]
fn peq_activation_writes_fields_then_count_then_enable() {
    let transaction = run(vec![
        TypedChange::PeqEnabled {
            output: 1,
            enabled: true,
        },
        TypedChange::PeqBandCount {
            output: 1,
            count: 1,
        },
        TypedChange::PeqBand {
            output: 1,
            band: 1,
            filter: PeqKind::Bell,
            frequency_hz: 63.0,
            gain_db: -4.0,
            q: 4.0,
            shelf_slope_db: None,
        },
    ])
    .unwrap();
    let order: Vec<_> = transaction
        .writes
        .iter()
        .map(|write| write.parameter)
        .collect();
    assert_eq!(
        order,
        [0x15, 0x13, 0x14, EQ_COUNT_PARAMETER, EQ_ENABLED_PARAMETER]
    );
    // Rollback deactivates first: enable off, count 0, then the fields.
    let rollback: Vec<_> = transaction
        .rollback_plan
        .command()
        .unwrap()
        .actions()
        .iter()
        .map(|action| action.parameter())
        .collect();
    assert_eq!(
        rollback,
        [EQ_ENABLED_PARAMETER, EQ_COUNT_PARAMETER, 0x14, 0x13, 0x15]
    );
}

#[test]
fn unmute_needs_both_consents_and_is_written_last() {
    let mut builder = Builder::new();
    builder.set(7, MUTE_PARAMETER, 1);
    let base = builder.snapshot();
    let changes = vec![
        TypedChange::OutputMute {
            output: 3,
            muted: false,
        },
        TypedChange::OutputGain {
            output: 3,
            gain_db: -10.0,
        },
    ];
    let mut document = plan(changes);
    let mut policy = WritePolicyV1::default();
    for (plan_flag, cli_flag) in [(false, false), (true, false), (false, true)] {
        document.allow_unmute = plan_flag;
        policy.allow_unmute = cli_flag;
        assert!(matches!(
            plan_writes(&base, &document, &policy),
            Err(TypedWriteError::UnmuteNotAllowed { output: 3 })
        ));
    }
    document.allow_unmute = true;
    policy.allow_unmute = true;
    let transaction = plan_writes(&base, &document, &policy).unwrap();
    assert_eq!(
        wires(&transaction),
        [[0x07, 0x02, 0x00, 0x32], [0x07, 0x03, 0x00, 0x00]]
    );
    // Rollback re-mutes first, then restores the gain.
    assert_eq!(
        transaction.rollback_frame_hex.as_deref(),
        Some(frame(&[[0x07, 0x03, 0x00, 0x01], [0x07, 0x02, 0x01, 0x16]]).as_str())
    );
}

#[test]
fn routing_needs_both_consents_is_o3_o4_only_and_never_joins_an_unmute() {
    let source = TypedChange::OutputSource {
        output: 3,
        source: OutputSource::B,
    };
    assert!(matches!(
        run(vec![source.clone()]),
        Err(TypedWriteError::RoutingNotAllowed { .. })
    ));
    let mut document = plan(vec![source.clone()]);
    document.allow_routing = true;
    let policy = WritePolicyV1 {
        allow_routing: true,
        ..WritePolicyV1::default()
    };
    let transaction = plan_writes(&baseline(), &document, &policy).unwrap();
    assert_eq!(wires(&transaction), [[0x07, 0x41, 0x00, 0x01]]);
    assert!(matches!(
        run(vec![TypedChange::OutputSource {
            output: 1,
            source: OutputSource::B,
        }]),
        Err(TypedWriteError::SourceNotReviewed { output: 1, .. })
    ));
    let mut builder = Builder::new();
    builder.set(8, MUTE_PARAMETER, 1);
    builder.set(8, SOURCE_PARAMETER, 1);
    let both = WritePlanV1 {
        allow_routing: true,
        allow_unmute: true,
        ..plan(vec![
            TypedChange::OutputMute {
                output: 4,
                muted: false,
            },
            TypedChange::OutputSource {
                output: 4,
                source: OutputSource::C,
            },
        ])
    };
    let consent = WritePolicyV1 {
        allow_routing: true,
        allow_unmute: true,
        ..WritePolicyV1::default()
    };
    assert!(matches!(
        plan_writes(&builder.snapshot(), &both, &consent),
        Err(TypedWriteError::UnmuteWithRouting)
    ));
}

#[test]
#[allow(clippy::too_many_lines)]
fn level_rises_are_bounded_by_step_and_ceiling() {
    let mut builder = Builder::new();
    builder.set(5, GAIN_PARAMETER, 100);
    builder.set(5, LIMITER_THRESHOLD_PARAMETER, 100);
    let base = builder.snapshot();
    let attempt = |changes, policy: WritePolicyV1| plan_writes(&base, &plan(changes), &policy);
    // A rise toward 0 dB is free: -5 dB -> 0 dB is admitted in one plan.
    // Above unity it spends the step: -5 dB -> +3 dB spends 3 dB and is
    // admitted; +3.1 dB passes the +3 dB output ceiling and is refused.
    for gain_db in [-1.9, 0.0, 3.0] {
        assert!(
            attempt(
                vec![TypedChange::OutputGain { output: 1, gain_db }],
                WritePolicyV1::default()
            )
            .is_ok(),
            "{gain_db}"
        );
    }
    assert!(matches!(
        attempt(
            vec![TypedChange::OutputGain {
                output: 1,
                gain_db: 3.1
            }],
            WritePolicyV1::default()
        ),
        Err(TypedWriteError::GainCeiling { .. })
    ));
    // A tighter step binds above unity only: -5 dB -> +1 dB spends 1 dB.
    let narrow = WritePolicyV1 {
        max_gain_step_db: 1.0,
        ..WritePolicyV1::default()
    };
    assert!(
        attempt(
            vec![TypedChange::OutputGain {
                output: 1,
                gain_db: 1.0
            }],
            narrow
        )
        .is_ok()
    );
    assert!(matches!(
        attempt(
            vec![TypedChange::OutputGain {
                output: 1,
                gain_db: 1.1
            }],
            narrow
        ),
        Err(TypedWriteError::GainStep { .. })
    ));
    // A tighter step and ceiling bind.
    let tight = WritePolicyV1 {
        max_gain_step_db: 1.0,
        gain_ceiling_db: -4.5,
        ..WritePolicyV1::default()
    };
    assert!(matches!(
        attempt(
            vec![TypedChange::OutputGain {
                output: 1,
                gain_db: -3.5
            }],
            tight
        ),
        Err(TypedWriteError::GainCeiling { .. })
    ));
    assert!(
        attempt(
            vec![TypedChange::OutputGain {
                output: 1,
                gain_db: -4.5
            }],
            tight
        )
        .is_ok()
    );
    // Limiter threshold rises obey the step too: -14 dB -> -10 dB refused.
    assert!(matches!(
        attempt(
            vec![TypedChange::Limiter {
                output: 1,
                enabled: None,
                threshold_db: Some(-10.0),
                release_ms: None
            }],
            WritePolicyV1::default()
        ),
        Err(TypedWriteError::GainStep { .. })
    ));
    // A ceiling above +3 dB or a step above 3 dB is not a policy.
    for policy in [
        WritePolicyV1 {
            gain_ceiling_db: 3.5,
            ..WritePolicyV1::default()
        },
        WritePolicyV1 {
            max_gain_step_db: 6.0,
            ..WritePolicyV1::default()
        },
        WritePolicyV1 {
            max_actions: 33,
            ..WritePolicyV1::default()
        },
    ] {
        assert!(matches!(
            attempt(
                vec![TypedChange::OutputGain {
                    output: 1,
                    gain_db: -6.0
                }],
                policy
            ),
            Err(TypedWriteError::Policy(_))
        ));
    }
}

#[test]
fn limiter_switch_off_is_admitted_by_policy_and_core() {
    // Legalab ruling 105, and ruling 108 in TIN-5385 comment 15475103.
    let mut builder = Builder::new();
    builder.set(8, LIMITER_ENABLED_PARAMETER, 1);
    let base = builder.snapshot();
    let transaction = plan_writes(
        &base,
        &plan(vec![limiter_switch(4, false)]),
        &WritePolicyV1::default(),
    )
    .unwrap();
    assert_eq!(wires(&transaction), [[8, LIMITER_ENABLED_PARAMETER, 0, 0]]);
    let off = DirectParameterAction::new(8, LIMITER_ENABLED_PARAMETER, 0).unwrap();
    let staged = ApplyTransactionV1::stage_projected(base, vec![off]).unwrap();
    assert_eq!(
        staged.rollback_plan().command().unwrap().actions(),
        [DirectParameterAction::new(8, LIMITER_ENABLED_PARAMETER, 1).unwrap()]
    );
}

// Limiter off by software, TIN-5385 rulings 105 and 108. The bound image
// `f20fddae` holds the O1 and O2 limiters on at -13.8 dB (threshold code
// 102). Whether the device links the O1 and O2 switches is untested, so a
// plan for one output admits the partner either unchanged or at the written
// value, and names the second under `device_moves`.

const O1_LIMITER_SWITCH: usize = 869;
const O1_LIMITER_CARRIER: (usize, u8) = (876, 0);
const O2_LIMITER_SWITCH: usize = 38;
const O2_LIMITER_CARRIER: (usize, u8) = (44, 1);

fn limiter_switch(output: u8, enabled: bool) -> TypedChange {
    TypedChange::Limiter {
        output,
        enabled: Some(enabled),
        threshold_db: None,
        release_ms: None,
    }
}

/// O1 and O2 at 0 dB trim with their limiters at -13.8 dB, switched as given.
fn jbl_baseline(o1: bool, o2: bool) -> SnapshotV1 {
    let mut builder = Builder::new();
    for (output, enabled) in [(1, o1), (2, o2)] {
        let channel = output_channel(output);
        builder.set(channel, LIMITER_THRESHOLD_PARAMETER, 102);
        builder.set(channel, LIMITER_ENABLED_PARAMETER, u16::from(enabled));
    }
    builder.snapshot()
}

fn limiter_transaction(base: &SnapshotV1, output: u8, enabled: bool) -> WriteTransactionV1 {
    plan_writes(
        base,
        &plan(vec![limiter_switch(output, enabled)]),
        &WritePolicyV1::default(),
    )
    .unwrap()
}

/// A readback shaped as a linked device would leave it: `snapshot` with one
/// byte set and that dump's trailer moved to keep its modulo-128 balance.
fn device_sets(
    snapshot: &SnapshotV1,
    section: crate::SnapshotSection,
    offset: usize,
    value: u8,
) -> SnapshotV1 {
    let mut dump0 = snapshot.frame(crate::SnapshotSection::Dump0).to_vec();
    let mut dump1 = snapshot.frame(crate::SnapshotSection::Dump1).to_vec();
    let frame = if section == crate::SnapshotSection::Dump0 {
        &mut dump0
    } else {
        &mut dump1
    };
    let before = frame[offset];
    frame[offset] = value;
    let trailer = frame.len() - 2;
    frame[trailer] = frame[trailer].wrapping_add(before).wrapping_sub(value) & 0x7f;
    SnapshotV1::from_frames(
        snapshot.frame(crate::SnapshotSection::Identity),
        &dump0,
        &dump1,
    )
    .unwrap()
}

#[test]
fn limiter_layout_matches_the_reviewed_bytes() {
    let o1 = reviewed_address(output_channel(1), LIMITER_ENABLED_PARAMETER).unwrap();
    let o2 = reviewed_address(output_channel(2), LIMITER_ENABLED_PARAMETER).unwrap();
    assert_eq!(
        (o1.location.part(), o1.location.low_offset()),
        (DumpPart::Part0, O1_LIMITER_SWITCH)
    );
    assert_eq!(
        (o2.location.part(), o2.location.low_offset()),
        (DumpPart::Part1, O2_LIMITER_SWITCH)
    );
    assert_eq!(
        crate::layout::packing_carrier(O1_LIMITER_SWITCH),
        Some(O1_LIMITER_CARRIER)
    );
    assert_eq!(
        crate::layout::packing_carrier(O2_LIMITER_SWITCH),
        Some(O2_LIMITER_CARRIER)
    );
    // Dump0 101 keeps its own rule: carrier 108 bit 0.
    assert_eq!(crate::layout::packing_carrier(101), Some((108, 0)));
}

#[test]
fn limiter_off_plan_states_the_switch_and_keeps_the_wire_budget() {
    let base = jbl_baseline(true, true);
    let transaction = limiter_transaction(&base, 1, false);
    assert_eq!(wires(&transaction), [[5, LIMITER_ENABLED_PARAMETER, 0, 0]]);
    assert_eq!(
        transaction.rollback_frame_hex.as_deref(),
        Some(frame(&[[5, LIMITER_ENABLED_PARAMETER, 0, 1]]).as_str())
    );
    assert_eq!(transaction.wire_budget.apply_remote_mode_writes, 5);
    assert_eq!(transaction.wire_budget.apply_direct_frames, 1);
    assert_eq!(transaction.wire_budget.rollback_remote_mode_writes, 3);
    assert!(transaction.linked_effects.is_empty());
    let [switch] = transaction.limiter_switches.as_slice() else {
        panic!("one limiter switch expected")
    };
    assert_eq!(
        (
            switch.output,
            switch.enabled_before,
            switch.enabled_after,
            switch.counted_in_gain_step,
            switch.link_partner
        ),
        (1, true, false, false, Some(2))
    );
    assert!(switch.notice.starts_with("O1 limiter goes off."));
    assert!(switch.notice.contains("O2 limiter may also go off"));
    // The desired snapshot expects only O1 to move.
    let desired = transaction.apply_plan.desired();
    assert_eq!(
        desired.frame(crate::SnapshotSection::Dump1)[O2_LIMITER_SWITCH],
        1
    );
    assert_eq!(
        transaction.apply_plan.limiter_link_moves(),
        [crate::AllowedDeviceMove {
            rule: crate::LIMITER_LINK_RULE,
            section: crate::SnapshotSection::Dump1,
            offset: O2_LIMITER_SWITCH,
            carrier: O2_LIMITER_CARRIER,
            before: 1,
            after: 0,
        }]
    );
}

#[test]
fn limiter_switch_is_not_counted_in_the_gain_step() {
    let base = jbl_baseline(true, true);
    // A full +3 dB threshold rise still fits beside the switch.
    let transaction = plan_writes(
        &base,
        &plan(vec![TypedChange::Limiter {
            output: 1,
            enabled: Some(false),
            threshold_db: Some(-10.8),
            release_ms: None,
        }]),
        &WritePolicyV1::default(),
    )
    .unwrap();
    // The threshold rise goes first, the switch-off after it.
    assert_eq!(
        transaction
            .writes
            .iter()
            .map(|write| write.parameter)
            .collect::<Vec<_>>(),
        [LIMITER_THRESHOLD_PARAMETER, LIMITER_ENABLED_PARAMETER]
    );
    assert!(matches!(
        plan_writes(
            &base,
            &plan(vec![TypedChange::Limiter {
                output: 1,
                enabled: Some(false),
                threshold_db: Some(-10.7),
                release_ms: None,
            }]),
            &WritePolicyV1::default(),
        ),
        Err(TypedWriteError::GainStep { .. })
    ));
}

#[test]
fn limiter_off_refuses_a_second_output_and_o5_o6() {
    let base = jbl_baseline(true, true);
    for changes in [
        vec![limiter_switch(1, false), limiter_switch(2, false)],
        vec![
            limiter_switch(1, false),
            TypedChange::OutputGain {
                output: 3,
                gain_db: -1.0,
            },
        ],
    ] {
        assert!(matches!(
            plan_writes(&base, &plan(changes), &WritePolicyV1::default()),
            Err(TypedWriteError::LimiterOffWithOtherOutput { output: 1, .. })
        ));
    }
    for output in [5, 6] {
        assert!(matches!(
            plan_writes(
                &base,
                &plan(vec![limiter_switch(output, false)]),
                &WritePolicyV1::default()
            ),
            Err(TypedWriteError::ReservedOutput { output: o, .. }) if o == output
        ));
    }
    // An unmuted O5 refuses the O1 switch-off too.
    let mut builder = Builder::new();
    builder.set(output_channel(1), LIMITER_ENABLED_PARAMETER, 1);
    builder.set(output_channel(5), MUTE_PARAMETER, 0);
    assert!(matches!(
        plan_writes(
            &builder.snapshot(),
            &plan(vec![limiter_switch(1, false)]),
            &WritePolicyV1::default()
        ),
        Err(TypedWriteError::ReservedOutputUnmuted { output: 5, .. })
    ));
}

#[test]
fn limiter_off_replay_unlinked_readback_verifies_and_rolls_back() {
    let base = jbl_baseline(true, true);
    let transaction = limiter_transaction(&base, 1, false);
    let plan = &transaction.apply_plan;
    let readback = plan.desired().clone();
    let verification = verify_written_values(plan, &readback).unwrap();
    assert_eq!(verification.status, "consistent");
    assert!(verification.readback_matches_desired);
    assert!(verification.device_moves.is_empty());
    let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
    apply.begin_apply().unwrap();
    assert!(apply.verify_apply_readback(&readback).unwrap().is_exact());
    assert_eq!(apply.state(), crate::ApplyTransactionState::Verified);
    let mut rollback = ApplyTransactionV1::resume_rollback(&transaction.rollback_plan).unwrap();
    rollback.begin_rollback().unwrap();
    let receipt = rollback.verify_rollback_readback(&base).unwrap();
    assert!(receipt.is_exact());
    assert_eq!(rollback.state(), crate::ApplyTransactionState::RolledBack);
}

#[test]
fn limiter_off_replay_linked_partner_is_contained_and_named() {
    let base = jbl_baseline(true, true);
    let transaction = limiter_transaction(&base, 1, false);
    let plan = &transaction.apply_plan;
    let readback = device_sets(
        plan.desired(),
        crate::SnapshotSection::Dump1,
        O2_LIMITER_SWITCH,
        0,
    );
    let expected_move = crate::DeviceMoveV1 {
        classification: "device",
        rule: crate::LIMITER_LINK_RULE,
        section: crate::SnapshotSection::Dump1,
        offset: O2_LIMITER_SWITCH,
        before: 1,
        after: 0,
    };
    assert!(uncontained_offsets(plan, &readback).is_empty());
    assert_eq!(
        plan.device_moves(&readback).unwrap(),
        std::slice::from_ref(&expected_move)
    );
    let verification = verify_written_values(plan, &readback).unwrap();
    assert_eq!(verification.status, "consistent");
    assert!(!verification.readback_matches_desired);
    assert_eq!(
        verification.device_moves,
        std::slice::from_ref(&expected_move)
    );
    let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
    apply.begin_apply().unwrap();
    let receipt = apply.verify_apply_readback(&readback).unwrap();
    assert!(!receipt.is_exact() && receipt.is_verified());
    assert_eq!(receipt.device_moves(), [expected_move]);
    assert_eq!(apply.state(), crate::ApplyTransactionState::Verified);
    // The O2 plan then sees O2 already off and sends nothing.
    let follow_up = limiter_transaction(&readback, 2, false);
    assert!(follow_up.writes.is_empty());
    assert_eq!(follow_up.unchanged_changes, [0]);
    assert!(follow_up.apply_frame_hex.is_none());
}

#[test]
fn limiter_off_replay_rollback_must_bring_the_partner_back() {
    let base = jbl_baseline(true, true);
    let transaction = limiter_transaction(&base, 1, false);
    // A linked device moves O2 back on with O1: exact baseline.
    let mut rollback = ApplyTransactionV1::resume_rollback(&transaction.rollback_plan).unwrap();
    rollback.begin_rollback().unwrap();
    assert!(
        rollback
            .verify_rollback_readback(&base)
            .unwrap()
            .is_verified()
    );
    // O2 left off after the rollback is not a clean rollback.
    let partner_off = device_sets(&base, crate::SnapshotSection::Dump1, O2_LIMITER_SWITCH, 0);
    let mut rollback = ApplyTransactionV1::resume_rollback(&transaction.rollback_plan).unwrap();
    rollback.begin_rollback().unwrap();
    let receipt = rollback.verify_rollback_readback(&partner_off).unwrap();
    assert!(!receipt.is_verified());
    assert!(receipt.device_moves().is_empty());
    assert_eq!(rollback.state(), crate::ApplyTransactionState::Faulted);
    assert!(
        transaction
            .apply_plan
            .rollback_device_moves(&partner_off)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn limiter_off_replay_refuses_any_other_partner_move() {
    let base = jbl_baseline(true, true);
    let transaction = limiter_transaction(&base, 1, false);
    let plan = &transaction.apply_plan;
    let desired = plan.desired();
    let refused = |readback: &SnapshotV1| {
        let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
        apply.begin_apply().unwrap();
        assert!(!apply.verify_apply_readback(readback).unwrap().is_verified());
        assert_eq!(
            apply.state(),
            crate::ApplyTransactionState::RollbackRequired
        );
        assert_eq!(
            verify_written_values(plan, readback).unwrap().status,
            "inconsistent"
        );
    };
    // Another value at the partner switch.
    let other = device_sets(desired, crate::SnapshotSection::Dump1, O2_LIMITER_SWITCH, 2);
    refused(&other);
    assert!(!uncontained_offsets(plan, &other).is_empty());
    // The partner moved with its carrier bit set.
    let mut carried = device_sets(desired, crate::SnapshotSection::Dump1, O2_LIMITER_SWITCH, 0);
    carried = device_sets(
        &carried,
        crate::SnapshotSection::Dump1,
        O2_LIMITER_CARRIER.0,
        carried.frame(crate::SnapshotSection::Dump1)[O2_LIMITER_CARRIER.0] | 0x02,
    );
    refused(&carried);
    // The partner moved without the Dump1 trailer moving to match.
    let mut dump1 = desired.frame(crate::SnapshotSection::Dump1).to_vec();
    dump1[O2_LIMITER_SWITCH] = 0;
    let unbalanced = SnapshotV1::from_frames(
        desired.frame(crate::SnapshotSection::Identity),
        desired.frame(crate::SnapshotSection::Dump0),
        &dump1,
    )
    .unwrap();
    refused(&unbalanced);
    // The O2 threshold moved: not the switch.
    let threshold = device_sets(
        desired,
        crate::SnapshotSection::Dump1,
        40,
        desired.frame(crate::SnapshotSection::Dump1)[40] ^ 0x01,
    );
    refused(&threshold);
}

#[test]
fn limiter_off_partner_rule_needs_an_agreeing_pair_and_one_side_written() {
    // O2 already off: no partner rule for the O1 switch-off.
    let base = jbl_baseline(true, false);
    let transaction = limiter_transaction(&base, 1, false);
    assert!(transaction.apply_plan.limiter_link_moves().is_empty());
    assert_eq!(transaction.limiter_switches[0].link_partner, None);
    // O3 and O4 have no limiter partner rule.
    let mut builder = Builder::new();
    builder.set(output_channel(3), LIMITER_ENABLED_PARAMETER, 1);
    builder.set(output_channel(4), LIMITER_ENABLED_PARAMETER, 1);
    let transaction = limiter_transaction(&builder.snapshot(), 3, false);
    assert!(transaction.apply_plan.limiter_link_moves().is_empty());
    // A plan that turns both O1 and O2 on writes both and predicts nothing.
    let base = jbl_baseline(false, false);
    let both = plan_writes(
        &base,
        &plan(vec![limiter_switch(1, true), limiter_switch(2, true)]),
        &WritePolicyV1::default(),
    )
    .unwrap();
    assert!(both.apply_plan.limiter_link_moves().is_empty());
}

#[test]
fn limiter_on_replay_admits_the_partner_following_and_rolls_back() {
    // Back on after both went off: the O1 plan may bring O2 on too.
    let base = jbl_baseline(false, false);
    let transaction = limiter_transaction(&base, 1, true);
    assert_eq!(wires(&transaction), [[5, LIMITER_ENABLED_PARAMETER, 0, 1]]);
    assert!(
        transaction.limiter_switches[0]
            .notice
            .starts_with("O1 limiter goes on.")
    );
    let plan = &transaction.apply_plan;
    let readback = device_sets(
        plan.desired(),
        crate::SnapshotSection::Dump1,
        O2_LIMITER_SWITCH,
        1,
    );
    let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
    apply.begin_apply().unwrap();
    assert!(
        apply
            .verify_apply_readback(&readback)
            .unwrap()
            .is_verified()
    );
    // The rollback switches O1 off again under the same guards.
    assert_eq!(
        transaction.rollback_frame_hex.as_deref(),
        Some(frame(&[[5, LIMITER_ENABLED_PARAMETER, 0, 0]]).as_str())
    );
    let mut rollback = ApplyTransactionV1::resume_rollback(&transaction.rollback_plan).unwrap();
    rollback.begin_rollback().unwrap();
    assert!(
        rollback
            .verify_rollback_readback(&base)
            .unwrap()
            .is_verified()
    );
}

#[test]
fn limiter_off_replay_from_o2_admits_o1_and_dump0_101() {
    // The O2 plan writes Dump1 only. The O1 partner sits in Dump0 next to
    // the Dump0 101 rule, and both moves are named.
    let base = jbl_baseline(true, true);
    let transaction = limiter_transaction(&base, 2, false);
    let plan = &transaction.apply_plan;
    let readback = device_sets(
        &device_sets(
            plan.desired(),
            crate::SnapshotSection::Dump0,
            O1_LIMITER_SWITCH,
            0,
        ),
        crate::SnapshotSection::Dump0,
        DUMP0_XCUR_FLAG,
        1,
    );
    let moves = plan.device_moves(&readback).unwrap();
    assert_eq!(
        moves
            .iter()
            .map(|change| (change.rule, change.offset))
            .collect::<Vec<_>>(),
        [
            ("dump0_101_set_by_device", DUMP0_XCUR_FLAG),
            (crate::LIMITER_LINK_RULE, O1_LIMITER_SWITCH)
        ]
    );
    assert!(uncontained_offsets(plan, &readback).is_empty());
    assert_eq!(
        verify_written_values(plan, &readback).unwrap().status,
        "consistent"
    );
}

#[test]
fn core_carriers_refuse_level_rises_past_their_ceiling() {
    let mut builder = Builder::new();
    builder.set(5, GAIN_PARAMETER, 100);
    builder.set(1, GAIN_PARAMETER, 100);
    let base = builder.snapshot();
    let gain = |value| DirectParameterAction::new(5, GAIN_PARAMETER, value).unwrap();
    let input = |value| DirectParameterAction::new(1, GAIN_PARAMETER, value).unwrap();
    // An output gain rises freely to unity and on to +3 dB (code 180).
    for value in [131, 150, 180] {
        assert!(
            ApplyTransactionV1::stage_projected(base.clone(), vec![gain(value)]).is_ok(),
            "{value}"
        );
    }
    assert!(matches!(
        ApplyTransactionV1::stage_projected(base.clone(), vec![gain(181)]),
        Err(ApplyTransactionError::Plan(
            ApplyPlanError::LevelAboveCeiling { .. }
        ))
    ));
    // An input gain rises freely to unity and never past it.
    assert!(ApplyTransactionV1::stage_projected(base.clone(), vec![input(150)]).is_ok());
    assert!(matches!(
        ApplyTransactionV1::stage_projected(base.clone(), vec![input(151)]),
        Err(ApplyTransactionError::Plan(
            ApplyPlanError::LevelAboveCeiling { .. }
        ))
    ));
    // A limiter threshold still rises by at most 3 dB.
    let mut builder = Builder::new();
    builder.set(5, LIMITER_THRESHOLD_PARAMETER, 100);
    let threshold =
        |value| DirectParameterAction::new(5, LIMITER_THRESHOLD_PARAMETER, value).unwrap();
    assert!(ApplyTransactionV1::stage_projected(builder.snapshot(), vec![threshold(130)]).is_ok());
    assert!(matches!(
        ApplyTransactionV1::stage_projected(builder.snapshot(), vec![threshold(131)]),
        Err(ApplyTransactionError::Plan(
            ApplyPlanError::LevelStepTooLarge { .. }
        ))
    ));
    // A baseline already above unity may still be cut, and its rollback
    // restores it.
    let mut builder = Builder::new();
    builder.set(5, GAIN_PARAMETER, 170);
    let transaction =
        ApplyTransactionV1::stage_projected(builder.snapshot(), vec![gain(160)]).unwrap();
    assert_eq!(
        transaction.rollback_plan().command().unwrap().actions()[0].value(),
        170
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn malformed_values_and_documents_are_refused() {
    let refusals = [
        TypedChange::PeqBand {
            output: 1,
            band: 10,
            filter: PeqKind::Bell,
            frequency_hz: 100.0,
            gain_db: -1.0,
            q: 1.0,
            shelf_slope_db: None,
        },
        TypedChange::PeqBand {
            output: 1,
            band: 1,
            filter: PeqKind::Bell,
            frequency_hz: 19.0,
            gain_db: -1.0,
            q: 1.0,
            shelf_slope_db: None,
        },
        TypedChange::PeqBand {
            output: 1,
            band: 1,
            filter: PeqKind::Bell,
            frequency_hz: 100.0,
            gain_db: -1.0,
            q: 11.0,
            shelf_slope_db: None,
        },
        TypedChange::PeqBand {
            output: 1,
            band: 1,
            filter: PeqKind::HighShelf,
            frequency_hz: 100.0,
            gain_db: -1.0,
            q: 1.0,
            shelf_slope_db: Some(9),
        },
        TypedChange::PeqBand {
            output: 1,
            band: 1,
            filter: PeqKind::Bell,
            frequency_hz: f64::NAN,
            gain_db: -1.0,
            q: 1.0,
            shelf_slope_db: None,
        },
        TypedChange::PeqBandCount {
            output: 1,
            count: 10,
        },
        TypedChange::Crossover {
            output: 1,
            side: CrossoverSide::LowPass,
            filter: CrossoverFilter::Butterworth12,
            frequency_hz: None,
        },
        TypedChange::Delay {
            output: 1,
            enabled: None,
            long_mm: Some(1001),
            short_mm: None,
        },
        TypedChange::Delay {
            output: 1,
            enabled: None,
            long_mm: None,
            short_mm: Some(4002),
        },
        TypedChange::Delay {
            output: 1,
            enabled: None,
            long_mm: None,
            short_mm: None,
        },
        TypedChange::Limiter {
            output: 1,
            enabled: None,
            threshold_db: Some(0.5),
            release_ms: None,
        },
        TypedChange::Limiter {
            output: 1,
            enabled: None,
            threshold_db: None,
            release_ms: Some(5000.0),
        },
        TypedChange::OutputGain {
            output: 1,
            gain_db: -15.5,
        },
    ];
    for change in refusals {
        assert!(run(vec![change.clone()]).is_err(), "{change:?}");
    }
    // Two changes may not write one address.
    assert!(matches!(
        run(vec![
            TypedChange::OutputGain {
                output: 1,
                gain_db: -1.0
            },
            TypedChange::OutputGain {
                output: 1,
                gain_db: -2.0
            },
        ]),
        Err(TypedWriteError::DuplicateAddress { .. })
    ));
    // Unknown fields, unknown kinds, another schema, and an empty list fail.
    for document in [
        r#"{"schema":"dcx.write-plan/v1","device_id":0,"changes":[{"kind":"output_gain","output":1,"gain_db":-1,"extra":1}]}"#,
        r#"{"schema":"dcx.write-plan/v1","device_id":0,"changes":[{"kind":"phase","output":1}]}"#,
        r#"{"schema":"dcx.write-plan/v2","device_id":0,"changes":[{"kind":"output_mute","output":1,"muted":true}]}"#,
        r#"{"schema":"dcx.write-plan/v1","device_id":0,"changes":[]}"#,
        r#"{"schema":"dcx.write-plan/v1","device_id":0,"changes":[],"bytes":"F0"}"#,
    ] {
        assert!(
            WritePlanV1::from_json(document.as_bytes()).is_err(),
            "{document}"
        );
    }
    let parsed = WritePlanV1::from_json(
        br#"{"schema":"dcx.write-plan/v1","device_id":0,"changes":[{"kind":"crossover","output":1,"side":"high_pass","filter":"lr24","frequency_hz":80}]}"#,
    )
    .unwrap();
    assert_eq!(
        parsed.changes[0],
        TypedChange::Crossover {
            output: 1,
            side: CrossoverSide::HighPass,
            filter: CrossoverFilter::LinkwitzRiley24,
            frequency_hz: Some(80.0),
        }
    );
    // Another device is refused.
    let mut other = plan(vec![TypedChange::OutputMute {
        output: 1,
        muted: true,
    }]);
    other.device_id = 3;
    assert!(matches!(
        plan_writes(&baseline(), &other, &WritePolicyV1::default()),
        Err(TypedWriteError::DeviceMismatch { .. })
    ));
}

#[test]
fn action_limit_binds_and_no_op_plans_send_nothing() {
    let changes: Vec<_> = (1..=9)
        .map(|band| TypedChange::PeqBand {
            output: 2,
            band,
            filter: PeqKind::HighShelf,
            frequency_hz: 1000.0,
            gain_db: -1.0,
            q: 2.0,
            shelf_slope_db: None,
        })
        .collect();
    // Nine bands with four changed fields each is 36 actions: over 16.
    assert!(matches!(
        run(changes),
        Err(TypedWriteError::TooManyActions {
            actions: 36,
            maximum: 16
        })
    ));
    let no_op = run(vec![TypedChange::OutputGain {
        output: 1,
        gain_db: 0.0,
    }])
    .unwrap();
    assert!(no_op.writes.is_empty());
    assert_eq!(no_op.unchanged_changes, [0]);
    assert_eq!(no_op.apply_frame_hex, None);
    assert_eq!(no_op.wire_budget.apply_direct_frames, 0);
    assert_eq!(no_op.wire_budget.rollback_remote_mode_writes, 0);
}

#[test]
fn carrier_policy_revalidation_matches_planning() {
    let mut builder = Builder::new();
    builder.set(7, MUTE_PARAMETER, 1);
    let base = builder.snapshot();
    let unmute = DirectParameterAction::new(7, MUTE_PARAMETER, 0).unwrap();
    assert!(matches!(
        check_policy(&base, &[unmute], &WritePolicyV1::default()),
        Err(TypedWriteError::UnmuteNotAllowed { output: 3 })
    ));
    let consent = WritePolicyV1 {
        allow_unmute: true,
        ..WritePolicyV1::default()
    };
    check_policy(&base, &[unmute], &consent).unwrap();
    // An O5 mute write in a carrier (as the routing lane can make) is not a
    // typed-write carrier.
    let o5 = DirectParameterAction::new(9, MUTE_PARAMETER, 1).unwrap();
    assert!(matches!(
        check_policy(&base, &[o5], &consent),
        Err(TypedWriteError::ReservedOutputAction { output: 5 })
    ));
}

#[test]
fn typed_state_decodes_every_reviewed_field_and_flags_out_of_domain_codes() {
    let mut builder = Builder::new();
    builder.set(5, HIGH_PASS_TYPE_PARAMETER, 8);
    builder.set(5, HIGH_PASS_FREQUENCY_PARAMETER, 64);
    builder.set(6, POLARITY_PARAMETER, 1);
    // A crossover type code of 11 is outside the documented domain.
    let location: DumpLocation = reviewed_address(8, LOW_PASS_TYPE_PARAMETER)
        .unwrap()
        .location;
    location.write(&mut builder.dump1, 11).unwrap();
    let state = decode_typed_state(&builder.snapshot()).unwrap();
    assert_eq!(state.outputs.len(), 6);
    let o1 = &state.outputs[0].fields;
    assert_eq!(o1["high_pass.type"]["filter"], "lr24");
    assert_eq!(o1["high_pass.frequency"]["frequency_hz"], 80.0);
    assert_eq!(state.outputs[1].fields["polarity"]["inverted"], true);
    assert_eq!(
        state.outputs[3].fields["low_pass.type"]["out_of_domain"],
        true
    );
    assert_eq!(state.outputs[4].fields["mute"]["muted"], true);
    assert!(!state.outputs[4].fields.contains_key("gain"));
    assert_eq!(state.inputs["input_a.gain"]["gain_db"], 0.0);
    assert_eq!(state.inputs.len(), 3);
}

#[test]
fn first_bench_write_frames_match_the_documented_procedure() {
    // docs/agent-notes/2026-10-15-typed-writes.md step 3: O1 PEQ on, count 0,
    // band 1 an inactive low shelf at code 58, Q 20, gain 95, slope 0. These
    // are synthetic codes chosen to mirror the decoded 10-09 state; they are
    // not a capture.
    let mut builder = Builder::new();
    builder.set(5, EQ_ENABLED_PARAMETER, 1);
    builder.set(5, band_parameter(1, BandField::Frequency), 58);
    builder.set(5, band_parameter(1, BandField::Gain), 95);
    builder.set(5, band_parameter(1, BandField::Kind), 0);
    let transaction = plan_writes(
        &builder.snapshot(),
        &plan(vec![TypedChange::PeqBand {
            output: 1,
            band: 1,
            filter: PeqKind::Bell,
            frequency_hz: 63.0,
            gain_db: -3.0,
            q: 4.0,
            shelf_slope_db: None,
        }]),
        &WritePolicyV1 {
            max_actions: 4,
            ..WritePolicyV1::default()
        },
    )
    .unwrap();
    assert_eq!(
        transaction.apply_frame_hex.as_deref(),
        Some("F0002032000E200405130035051400200516000105150078F7")
    );
    assert_eq!(
        transaction.rollback_frame_hex.as_deref(),
        Some("F0002032000E20040515005F05160000051400140513003AF7")
    );
    assert_eq!(transaction.wire_budget.apply_frame_bytes, 25);
}

#[test]
fn loosening_an_active_high_pass_needs_both_consents() {
    let mut builder = Builder::new();
    builder.set(8, HIGH_PASS_TYPE_PARAMETER, 6);
    builder.set(8, HIGH_PASS_FREQUENCY_PARAMETER, 180);
    let base = builder.snapshot();
    let d4 = TypedChange::Crossover {
        output: 4,
        side: CrossoverSide::HighPass,
        filter: CrossoverFilter::LinkwitzRiley24,
        frequency_hz: Some(100.0),
    };
    let tighten = TypedChange::Crossover {
        output: 4,
        side: CrossoverSide::HighPass,
        filter: CrossoverFilter::Butterworth24,
        frequency_hz: Some(2000.0),
    };
    // Raising the corner of the active filter, same type, is admitted.
    assert!(plan_writes(&base, &plan(vec![tighten]), &WritePolicyV1::default()).is_ok());
    let mut document = plan(vec![d4]);
    let mut policy = WritePolicyV1::default();
    for (plan_flag, cli_flag) in [(false, false), (true, false), (false, true)] {
        document.allow_protection_change = plan_flag;
        policy.allow_protection_change = cli_flag;
        assert!(matches!(
            plan_writes(&base, &document, &policy),
            Err(TypedWriteError::ProtectionChange { output: 4, .. })
        ));
    }
    document.allow_protection_change = true;
    policy.allow_protection_change = true;
    let transaction = plan_writes(&base, &document, &policy).unwrap();
    assert_eq!(
        wires(&transaction),
        [[0x08, 0x43, 0x00, 0x4a], [0x08, 0x42, 0x00, 0x08]]
    );
    // Switching it off is the same consent.
    let off = plan(vec![TypedChange::Crossover {
        output: 4,
        side: CrossoverSide::HighPass,
        filter: CrossoverFilter::Off,
        frequency_hz: None,
    }]);
    assert!(matches!(
        plan_writes(&base, &off, &WritePolicyV1::default()),
        Err(TypedWriteError::ProtectionChange { .. })
    ));
}

#[test]
fn level_rises_above_unity_are_summed_and_cuts_lift_to_flat_freely() {
    let mut builder = Builder::new();
    builder.set(5, GAIN_PARAMETER, 150);
    builder.set(6, GAIN_PARAMETER, 150);
    builder.set(5, EQ_ENABLED_PARAMETER, 1);
    builder.set(5, EQ_COUNT_PARAMETER, 1);
    builder.set(5, band_parameter(1, BandField::Gain), 0);
    let base = builder.snapshot();
    let attempt = |changes| plan_writes(&base, &plan(changes), &WritePolicyV1::default());
    // +2 dB on O1 and +2 dB on O2 above unity are each inside the step, not
    // together.
    let gain = |output, gain_db| TypedChange::OutputGain { output, gain_db };
    assert!(attempt(vec![gain(1, 2.0)]).is_ok());
    assert!(matches!(
        attempt(vec![gain(1, 2.0), gain(2, 2.0)]),
        Err(TypedWriteError::GainStep { .. })
    ));
    // A -15 dB active cut lifts to -3 dB or to flat in one plan, whatever
    // the size. The band stays at its baseline 640 Hz (code 160), Q 1 (code
    // 20), so only its gain moves.
    let band = |gain_db| TypedChange::PeqBand {
        output: 1,
        band: 1,
        filter: PeqKind::Bell,
        frequency_hz: 640.0,
        gain_db,
        q: 1.0,
        shelf_slope_db: None,
    };
    assert!(attempt(vec![band(-3.0)]).is_ok());
    assert!(attempt(vec![band(0.0)]).is_ok());
    // With the cut lifted to flat, +3 dB of O1 gain still fits the step.
    assert!(attempt(vec![band(0.0), gain(1, 3.0)]).is_ok());
    // Switching PEQ off releases the cut toward flat: free.
    assert!(
        attempt(vec![TypedChange::PeqEnabled {
            output: 1,
            enabled: false,
        }])
        .is_ok()
    );
    // Moving or reshaping an active cut releases it to flat: free.
    let moved = TypedChange::PeqBand {
        output: 1,
        band: 1,
        filter: PeqKind::Bell,
        frequency_hz: 63.0,
        gain_db: -5.0,
        q: 4.0,
        shelf_slope_db: None,
    };
    let reshaped = TypedChange::PeqBand {
        output: 1,
        band: 1,
        filter: PeqKind::Bell,
        frequency_hz: 640.0,
        gain_db: -5.0,
        q: 4.0,
        shelf_slope_db: None,
    };
    assert!(attempt(vec![moved]).is_ok());
    assert!(attempt(vec![reshaped]).is_ok());
    // A boost is still refused under every policy.
    assert!(matches!(
        attempt(vec![band(0.5)]),
        Err(TypedWriteError::EqBoost { .. })
    ));
}

#[test]
fn sources_follow_routing_rank_and_cuts_from_above_the_ceiling_pass() {
    let consent = WritePolicyV1 {
        allow_routing: true,
        ..WritePolicyV1::default()
    };
    let document = WritePlanV1 {
        allow_routing: true,
        ..plan(vec![
            TypedChange::OutputSource {
                output: 3,
                source: OutputSource::B,
            },
            TypedChange::OutputSource {
                output: 4,
                source: OutputSource::B,
            },
        ])
    };
    let transaction = plan_writes(&baseline(), &document, &consent).unwrap();
    assert_eq!(
        wires(&transaction),
        [[0x08, 0x41, 0x00, 0x01], [0x07, 0x41, 0x00, 0x01]]
    );
    // A front-panel +5 dB may be cut to +2 dB; it may not be raised.
    let mut builder = Builder::new();
    builder.set(5, GAIN_PARAMETER, 200);
    let hot = builder.snapshot();
    let to = |gain_db| {
        plan_writes(
            &hot,
            &plan(vec![TypedChange::OutputGain { output: 1, gain_db }]),
            &WritePolicyV1::default(),
        )
    };
    assert!(to(2.0).is_ok());
    assert!(to(5.0).unwrap().writes.is_empty());
    assert!(matches!(to(6.0), Err(TypedWriteError::GainCeiling { .. })));
}

#[test]
fn core_refuses_typed_lane_carriers_while_a_reserved_output_is_live() {
    let mut builder = Builder::new();
    builder.set(9, MUTE_PARAMETER, 0);
    let live = builder.snapshot();
    let cut = DirectParameterAction::new(5, GAIN_PARAMETER, 140).unwrap();
    assert!(matches!(
        ApplyTransactionV1::stage_projected(live.clone(), vec![cut]),
        Err(ApplyTransactionError::Plan(
            ApplyPlanError::TypedLaneReservedUnmuted {
                output: 5,
                value: 0
            }
        ))
    ));
    // The older lanes are unchanged: a PEQ cut still plans on that baseline.
    let peq = DirectParameterAction::new(5, band_parameter(1, BandField::Gain), 140).unwrap();
    assert!(ApplyTransactionV1::stage_projected(live, vec![peq]).is_ok());
}

// Regression tests for the PR #58 adversarial review (2026-10-17). Each one
// started as a proof of concept that passed against the defect at b543b1a;
// the assertions are inverted to pin the fix.

#[test]
fn core_carriers_refuse_every_o5_o6_unmute_on_every_lane() {
    // Review finding 1 (R4): a routing-lane mute of a live O6 has an exact
    // rollback that unmutes it, so it can no longer be staged at all.
    let mut builder = Builder::new();
    builder.set(10, MUTE_PARAMETER, 0);
    let live = builder.snapshot();
    let mute = DirectParameterAction::new(10, MUTE_PARAMETER, 1).unwrap();
    assert!(
        !reviewed_address(10, MUTE_PARAMETER)
            .unwrap()
            .is_typed_lane()
    );
    assert!(matches!(
        ApplyTransactionV1::stage_projected(live, vec![mute]),
        Err(ApplyTransactionError::Plan(
            ApplyPlanError::ReservedUnmute {
                output: 6,
                value: 0
            }
        ))
    ));
    // And an apply that unmutes O6 from a muted baseline is refused before
    // any carrier exists.
    let unmute = DirectParameterAction::new(10, MUTE_PARAMETER, 0).unwrap();
    assert!(matches!(
        ApplyTransactionV1::stage_projected(baseline(), vec![unmute]),
        Err(ApplyTransactionError::Plan(
            ApplyPlanError::ReservedUnmute {
                output: 6,
                value: 0
            }
        ))
    ));
}

#[test]
fn write_apply_recheck_refuses_an_unsafe_in_frame_order() {
    // Review finding 3: [raise O1 to 0 dB, then mute] passes the core, but a
    // frame cut short after action 1 leaves O1 live at 0 dB, louder than
    // either end state. The `write apply` policy re-check refuses it.
    let mut builder = Builder::new();
    builder.set(5, GAIN_PARAMETER, 120); // O1 live at -3 dB
    let base = builder.snapshot();
    let rise = DirectParameterAction::new(5, GAIN_PARAMETER, 150).unwrap();
    let mute = DirectParameterAction::new(5, MUTE_PARAMETER, 1).unwrap();
    let transaction = ApplyTransactionV1::stage_projected(base.clone(), vec![rise, mute]).unwrap();
    let carrier = ApplyPlanV1::from_json(&transaction.apply_plan().to_json().unwrap()).unwrap();
    assert!(matches!(
        check_policy(
            carrier.baseline(),
            carrier.command().unwrap().actions(),
            &WritePolicyV1::default(),
        ),
        Err(TypedWriteError::UnsafeOrder {
            channel: 5,
            parameter: MUTE_PARAMETER
        })
    ));
    // Planning the same intent orders the mute first and passes the check.
    let planned = plan_writes(
        &base,
        &plan(vec![
            TypedChange::OutputGain {
                output: 1,
                gain_db: 0.0,
            },
            TypedChange::OutputMute {
                output: 1,
                muted: true,
            },
        ]),
        &WritePolicyV1::default(),
    )
    .unwrap();
    let actions = planned.apply_plan.command().unwrap().actions();
    let order: Vec<_> = actions.iter().map(|action| action.parameter()).collect();
    assert_eq!(order, [MUTE_PARAMETER, GAIN_PARAMETER]);
    check_policy(&base, actions, &WritePolicyV1::default()).unwrap();
}

#[test]
fn write_rollback_refuses_a_non_reverse_order() {
    // Review finding 3, rollback side: restoring [unmute, then gain] leaves
    // O1 live at 0 dB between the two writes.
    let mut builder = Builder::new();
    builder.set(5, GAIN_PARAMETER, 120);
    let base = builder.snapshot();
    let apply = vec![
        DirectParameterAction::new(5, MUTE_PARAMETER, 1).unwrap(),
        DirectParameterAction::new(5, GAIN_PARAMETER, 150).unwrap(),
    ];
    let desired = base.project_direct_actions(&apply).unwrap();
    let rollback = vec![
        DirectParameterAction::new(5, MUTE_PARAMETER, 0).unwrap(),
        DirectParameterAction::new(5, GAIN_PARAMETER, 120).unwrap(),
    ];
    let transaction = ApplyTransactionV1::stage(base, desired, apply, rollback).unwrap();
    let parsed =
        RollbackPlanV1::from_json(&transaction.rollback_plan().to_json().unwrap()).unwrap();
    assert!(matches!(
        check_rollback(&parsed),
        Err(TypedWriteError::RollbackOrder)
    ));
}

#[test]
fn moving_a_deep_active_cut_releases_it_toward_flat_for_free() {
    // Review finding 4: moving an active -15 dB bell off the 63 Hz front
    // mode releases all 15 dB at 63 Hz, exactly as releasing it by gain.
    // Since 2026-11-29 (Jess, TIN-5385) a release toward flat is not
    // counted against the step, so both moves are admitted in one plan.
    let mut builder = Builder::new();
    builder.set(5, EQ_ENABLED_PARAMETER, 1);
    builder.set(5, EQ_COUNT_PARAMETER, 1);
    builder.set(5, band_parameter(1, BandField::Frequency), 53); // ~63 Hz
    builder.set(5, band_parameter(1, BandField::Q), 32); // ~4
    builder.set(5, band_parameter(1, BandField::Gain), 0); // -15 dB
    let base = builder.snapshot();
    let band = |frequency_hz, gain_db, q| TypedChange::PeqBand {
        output: 1,
        band: 1,
        filter: PeqKind::Bell,
        frequency_hz,
        gain_db,
        q,
        shelf_slope_db: None,
    };
    for change in [band(63.0, 0.0, 4.0), band(10_000.0, -15.0, 10.0)] {
        assert!(plan_writes(&base, &plan(vec![change]), &WritePolicyV1::default()).is_ok());
    }
}

#[test]
fn peq_only_carriers_stay_under_core_rules_only() {
    // Review finding 5 (scope, documented): a PEQ-only carrier on O1-O4 is
    // not a typed-write-lane carrier. The write policy would refuse this
    // PEQ-off over a -15 dB cut with O6 live, but the core admits it, as it
    // did before the typed-write lane existed, and `control apply` does not
    // route it through the write policy. docs/typed-writes.md says so.
    let mut builder = Builder::new();
    builder.set(5, EQ_ENABLED_PARAMETER, 1);
    builder.set(5, EQ_COUNT_PARAMETER, 1);
    builder.set(5, band_parameter(1, BandField::Gain), 0);
    builder.set(10, MUTE_PARAMETER, 0);
    let base = builder.snapshot();
    let off = DirectParameterAction::new(5, EQ_ENABLED_PARAMETER, 0).unwrap();
    assert!(
        !reviewed_address(5, EQ_ENABLED_PARAMETER)
            .unwrap()
            .is_typed_lane()
    );
    let transaction = ApplyTransactionV1::stage_projected(base.clone(), vec![off]).unwrap();
    assert!(
        check_policy(
            &base,
            transaction.apply_plan().command().unwrap().actions(),
            &WritePolicyV1::default()
        )
        .is_err()
    );
}

/// Synthetic baseline shaped like the 2026-10-20 PA-leg pre-write state at
/// the linked-crossover bytes only: O4 high-pass BW24 at code 180 and O3
/// low-pass frequency at the same code 180 (Dump1 205 = 52, carrier 212 bit 0
/// set), with the O3 limiter threshold (240) and release (141) high bits
/// setting carrier 212 bits 4 and 6, so 212 = 81. Nothing else is device data.
fn linked_baseline() -> SnapshotV1 {
    let mut builder = Builder::new();
    builder.set(8, HIGH_PASS_TYPE_PARAMETER, 6);
    builder.set(8, HIGH_PASS_FREQUENCY_PARAMETER, 180);
    builder.set(7, LOW_PASS_FREQUENCY_PARAMETER, 180);
    builder.set(7, LIMITER_RELEASE_PARAMETER, 141);
    builder.snapshot()
}

fn o4_hpf_lr24_100hz(base: &SnapshotV1) -> WriteTransactionV1 {
    let mut document = plan(vec![TypedChange::Crossover {
        output: 4,
        side: CrossoverSide::HighPass,
        filter: CrossoverFilter::LinkwitzRiley24,
        frequency_hz: Some(100.0),
    }]);
    document.allow_protection_change = true;
    let policy = WritePolicyV1 {
        allow_protection_change: true,
        ..WritePolicyV1::default()
    };
    plan_writes(base, &document, &policy).unwrap()
}

fn with_dump1(snapshot: &SnapshotV1, patch: impl FnOnce(&mut Vec<u8>)) -> SnapshotV1 {
    let mut dump1 = snapshot.frame(crate::SnapshotSection::Dump1).to_vec();
    patch(&mut dump1);
    SnapshotV1::from_frames(
        snapshot.frame(crate::SnapshotSection::Identity),
        snapshot.frame(crate::SnapshotSection::Dump0),
        &dump1,
    )
    .unwrap()
}

#[test]
fn o4_high_pass_write_predicts_the_linked_o3_low_pass_move() {
    let base = linked_baseline();
    let dump1 = base.frame(crate::SnapshotSection::Dump1);
    assert_eq!((dump1[205], dump1[206], dump1[212]), (52, 0, 81));
    let transaction = o4_hpf_lr24_100hz(&base);
    // The frame is unchanged: the link adds no write.
    assert_eq!(
        wires(&transaction),
        [[0x08, 0x43, 0x00, 0x4a], [0x08, 0x42, 0x00, 0x08]]
    );
    assert_eq!(
        transaction.rollback_frame_hex.as_deref(),
        Some("F0002032000E20020842000608430134F7")
    );
    let [effect] = transaction.linked_effects.as_slice() else {
        panic!("one linked effect expected")
    };
    assert_eq!(effect.evidence, "observed");
    assert_eq!((effect.driver_output, effect.follower_output), (4, 3));
    assert_eq!((effect.before_code, effect.after_code), (180, 74));
    assert!(effect.in_desired_snapshot);
    assert_eq!(
        (
            effect.dump_offsets.low,
            effect.dump_offsets.carrier,
            effect.dump_offsets.high
        ),
        (205, Some((212, 0)), Some(206))
    );
    // The desired snapshot expects 52/81 -> 74/80 and the O4 bytes.
    let desired = transaction.apply_plan.desired();
    let after = desired.frame(crate::SnapshotSection::Dump1);
    assert_eq!((after[205], after[206], after[212]), (74, 0, 80));
    assert_eq!((after[369], after[370], after[372] & 0x10), (74, 0, 0));
    // A readback equal to it is consistent; the O3 move is reported as linked.
    let verification = verify_written_values(&transaction.apply_plan, desired).unwrap();
    assert_eq!(verification.status, "consistent");
    assert_eq!(verification.uncontained_changes, 0);
    let [linked] = verification.linked_changes.as_slice() else {
        panic!("one linked change expected")
    };
    assert_eq!(linked.classification, "linked");
    assert_eq!(linked.evidence, "observed");
    assert_eq!((linked.before_code, linked.code), (180, 74));
    assert_eq!(
        linked
            .changes
            .iter()
            .map(|change| (change.offset, change.before, change.after))
            .collect::<Vec<_>>(),
        [(205, 52, 74), (212, 81, 80)]
    );
    // The rollback carrier restores the exact baseline: re-writing O4 moves
    // the linked O3 field back to the shared baseline code.
    check_rollback(&transaction.rollback_plan).unwrap();
    assert_eq!(transaction.rollback_plan.baseline(), &base);
}

#[test]
fn linked_containment_is_exact_to_the_field_bits_and_the_written_code() {
    let base = linked_baseline();
    let transaction = o4_hpf_lr24_100hz(&base);
    let plan = &transaction.apply_plan;
    let desired = plan.desired();

    // O3 low-pass moved to another code (75): uncontained, not linked.
    let other_code = with_dump1(desired, |dump1| dump1[205] = 75);
    assert!(plan.linked_changes(&other_code).unwrap().is_empty());
    let uncontained = plan.uncontained_changes(&other_code).unwrap();
    assert!(uncontained.iter().any(|change| change.offset == 205));
    assert_eq!(
        verify_written_values(plan, &other_code).unwrap().status,
        "inconsistent"
    );

    // The O3 limiter threshold high bit (212 bit 4) also flipped: the field
    // move stays linked, but that neighbouring bit is uncontained.
    let neighbour = with_dump1(desired, |dump1| dump1[212] &= !0x10);
    assert_eq!(plan.linked_changes(&neighbour).unwrap().len(), 1);
    assert_eq!(
        plan.uncontained_changes(&neighbour)
            .unwrap()
            .iter()
            .map(|change| (change.offset, change.before, change.after))
            .collect::<Vec<_>>(),
        [(212, 81, 64)]
    );

    // The O3 low-pass high byte moved too: that is another code, uncontained.
    let high_byte = with_dump1(desired, |dump1| dump1[206] = 1);
    assert!(plan.linked_changes(&high_byte).unwrap().is_empty());
    assert!(!plan.uncontained_changes(&high_byte).unwrap().is_empty());

    // The device did not follow (FREE mode): nothing uncontained, nothing
    // linked, but the readback is not the desired state.
    let unlinked = with_dump1(desired, |dump1| {
        dump1[205] = 52;
        dump1[212] |= 0x01;
    });
    assert!(plan.linked_changes(&unlinked).unwrap().is_empty());
    let verification = verify_written_values(plan, &unlinked).unwrap();
    assert!(!verification.readback_matches_desired);
    assert_eq!(verification.status, "inconsistent");

    // The O4 driver did not land at the written code: the O3 move is not
    // explained by the link.
    let no_driver = with_dump1(desired, |dump1| dump1[369] = 73);
    assert!(plan.linked_changes(&no_driver).unwrap().is_empty());
    assert!(
        plan.uncontained_changes(&no_driver)
            .unwrap()
            .iter()
            .any(|change| change.offset == 205)
    );
}

#[test]
fn linked_prediction_needs_the_baseline_to_show_the_pair_linked() {
    // O3 low-pass at 320 while O4 high-pass is 180: the pair is not linked
    // in this baseline, so nothing is predicted and an O3 move is uncontained.
    let mut builder = Builder::new();
    builder.set(8, HIGH_PASS_TYPE_PARAMETER, 6);
    builder.set(8, HIGH_PASS_FREQUENCY_PARAMETER, 180);
    let base = builder.snapshot();
    let transaction = o4_hpf_lr24_100hz(&base);
    assert!(transaction.linked_effects.is_empty());
    let desired = transaction.apply_plan.desired();
    let o3_low_pass = reviewed_address(7, LOW_PASS_FREQUENCY_PARAMETER).unwrap();
    assert_eq!(desired.read_reviewed(o3_low_pass), 320);
    let moved = with_dump1(desired, |dump1| {
        o3_low_pass.location.write(dump1, 74).unwrap();
    });
    assert!(
        transaction
            .apply_plan
            .linked_changes(&moved)
            .unwrap()
            .is_empty()
    );
    assert!(
        !transaction
            .apply_plan
            .uncontained_changes(&moved)
            .unwrap()
            .is_empty()
    );

    // Aligning a FREE pair (O4 high-pass written to the O3 low-pass code):
    // the written code lands, the readback verifies, and the rollback
    // restores the exact baseline. No link is inferred from the desired state.
    let aligned = plan_writes(
        &base,
        &plan(vec![TypedChange::Crossover {
            output: 4,
            side: CrossoverSide::HighPass,
            filter: CrossoverFilter::Butterworth24,
            frequency_hz: Some(20_480.0),
        }]),
        &WritePolicyV1::default(),
    )
    .unwrap();
    assert!(aligned.linked_effects.is_empty());
    let actions = aligned.apply_plan.command().unwrap().actions();
    assert_eq!(
        actions
            .iter()
            .map(|action| (action.channel(), action.parameter(), action.value()))
            .collect::<Vec<_>>(),
        [(8, HIGH_PASS_FREQUENCY_PARAMETER, 320)]
    );
    let desired = aligned.apply_plan.desired();
    let o4_high_pass = reviewed_address(8, HIGH_PASS_FREQUENCY_PARAMETER).unwrap();
    assert_eq!(desired.read_reviewed(o4_high_pass), 320);
    assert_eq!(desired.read_reviewed(o3_low_pass), 320);
    assert_eq!(
        verify_written_values(&aligned.apply_plan, desired)
            .unwrap()
            .status,
        "consistent"
    );
    let rollback = aligned.rollback_plan.command().unwrap().actions();
    assert_eq!(desired.project_direct_actions(rollback).unwrap(), base);
}

#[test]
fn equal_codes_on_a_free_device_fail_safe_into_an_exact_rollback() {
    // The heuristic's false-positive mode: the baseline holds O3 low-pass and
    // O4 high-pass at one code, but the device is in FREE mode. The plan
    // expects the O3 move; the device writes only O4.
    let base = linked_baseline();
    let transaction = o4_hpf_lr24_100hz(&base);
    assert_eq!(transaction.linked_effects.len(), 1);
    let actions = transaction.apply_plan.command().unwrap().actions();
    assert!(actions.iter().any(|action| {
        (action.channel(), action.parameter(), action.value())
            == (8, HIGH_PASS_FREQUENCY_PARAMETER, 74)
    }));
    let free_readback = base.project_direct_actions(actions).unwrap();
    let verification = verify_written_values(&transaction.apply_plan, &free_readback).unwrap();
    // Not the desired state, so a live apply reports rollback_required.
    assert!(!verification.readback_matches_desired);
    assert_eq!(verification.status, "inconsistent");
    assert_eq!(verification.uncontained_changes, 0);
    assert!(verification.linked_changes.is_empty());
    assert!(verification.values.iter().all(|value| value.matches));
    // The bound rollback restores the exact baseline from that state.
    let rollback = transaction.rollback_plan.command().unwrap().actions();
    assert_eq!(
        free_readback.project_direct_actions(rollback).unwrap(),
        base
    );
}

#[test]
fn a_linked_follower_on_an_active_filter_needs_protection_consent() {
    // Raising O4 high-pass (same type) needs no consent of its own, but it is
    // predicted to move an active O3 low-pass too.
    let tighten = || {
        plan(vec![TypedChange::Crossover {
            output: 4,
            side: CrossoverSide::HighPass,
            filter: CrossoverFilter::Butterworth24,
            frequency_hz: Some(2000.0),
        }])
    };
    assert!(plan_writes(&linked_baseline(), &tighten(), &WritePolicyV1::default()).is_ok());
    let mut builder = Builder::new();
    builder.set(8, HIGH_PASS_TYPE_PARAMETER, 6);
    builder.set(8, HIGH_PASS_FREQUENCY_PARAMETER, 180);
    builder.set(7, LOW_PASS_FREQUENCY_PARAMETER, 180);
    builder.set(7, LOW_PASS_TYPE_PARAMETER, 8);
    let base = builder.snapshot();
    let mut document = tighten();
    let mut policy = WritePolicyV1::default();
    for (plan_flag, cli_flag) in [(false, false), (true, false), (false, true)] {
        document.allow_protection_change = plan_flag;
        policy.allow_protection_change = cli_flag;
        assert!(matches!(
            plan_writes(&base, &document, &policy),
            Err(TypedWriteError::LinkedProtectionChange {
                driver_output: 4,
                follower_output: 3,
                evidence: "observed",
                ..
            })
        ));
    }
    document.allow_protection_change = true;
    policy.allow_protection_change = true;
    let transaction = plan_writes(&base, &document, &policy).unwrap();
    assert_eq!(transaction.linked_effects.len(), 1);
}

#[test]
fn writing_both_fields_of_a_linked_pair_is_refused() {
    let base = linked_baseline();
    let mut document = plan(vec![
        TypedChange::Crossover {
            output: 4,
            side: CrossoverSide::HighPass,
            filter: CrossoverFilter::Butterworth24,
            frequency_hz: Some(2000.0),
        },
        TypedChange::Crossover {
            output: 3,
            side: CrossoverSide::LowPass,
            filter: CrossoverFilter::Off,
            frequency_hz: Some(80.0),
        },
    ]);
    document.allow_protection_change = true;
    let error = plan_writes(&base, &document, &WritePolicyV1::default()).unwrap_err();
    assert!(
        error.to_string().contains("linked crossover pair"),
        "{error}"
    );
}

#[test]
fn the_reverse_link_is_reported_as_inferred_and_never_contained() {
    // O3 low-pass 80 Hz (code 64) on the linked baseline. The reverse
    // direction (O3 low-pass moving O4 high-pass) has never been observed,
    // and here it would lower O4's active BW24 high-pass.
    let base = linked_baseline();
    let mut document = plan(vec![TypedChange::Crossover {
        output: 3,
        side: CrossoverSide::LowPass,
        filter: CrossoverFilter::Off,
        frequency_hz: Some(80.0),
    }]);
    assert!(matches!(
        plan_writes(&base, &document, &WritePolicyV1::default()),
        Err(TypedWriteError::LinkedProtectionChange {
            driver_output: 3,
            follower_output: 4,
            evidence: "inferred_unverified",
            ..
        })
    ));
    document.allow_protection_change = true;
    let policy = WritePolicyV1 {
        allow_protection_change: true,
        ..WritePolicyV1::default()
    };
    let transaction = plan_writes(&base, &document, &policy).unwrap();
    assert_eq!(wires(&transaction), [[0x07, 0x45, 0x00, 0x40]]);
    let [effect] = transaction.linked_effects.as_slice() else {
        panic!("one inferred effect expected")
    };
    assert_eq!(effect.evidence, "inferred_unverified");
    assert!(!effect.in_desired_snapshot);
    let desired = transaction.apply_plan.desired();
    let o4_high_pass = reviewed_address(8, HIGH_PASS_FREQUENCY_PARAMETER).unwrap();
    assert_eq!(desired.read_reviewed(o4_high_pass), 180);
    // The predicted O3 bytes match the legalab offline prediction for an O3
    // low-pass 80 Hz write: 205 52 -> 64, 212 bit 0 cleared.
    let after = desired.frame(crate::SnapshotSection::Dump1);
    assert_eq!((after[205], after[212] & 0x01), (64, 0));
    // If the device does follow, the O4 move is reported as an inferred
    // linked change and still counts as uncontained: the gate fails.
    let followed = with_dump1(desired, |dump1| {
        o4_high_pass.location.write(dump1, 64).unwrap();
    });
    let verification = verify_written_values(&transaction.apply_plan, &followed).unwrap();
    assert!(verification.uncontained_changes > 0);
    let [linked] = verification.linked_changes.as_slice() else {
        panic!("one inferred linked change expected")
    };
    assert_eq!(linked.evidence, "inferred_unverified");
    assert!(!linked.contained);
    assert_eq!(verification.status, "inconsistent");
    assert!(
        transaction
            .apply_plan
            .uncontained_changes(&followed)
            .unwrap()
            .iter()
            .any(|change| change.offset == 369)
    );
}

#[test]
fn no_other_output_pair_is_linked() {
    // O2 low-pass equal to O3 high-pass: no device event shows that pair
    // linked, so writing either side predicts nothing. O1/O2 is linked.
    let mut builder = Builder::new();
    builder.set(6, LOW_PASS_FREQUENCY_PARAMETER, 100);
    builder.set(7, HIGH_PASS_FREQUENCY_PARAMETER, 100);
    builder.set(5, LOW_PASS_FREQUENCY_PARAMETER, 90);
    builder.set(6, HIGH_PASS_FREQUENCY_PARAMETER, 90);
    let base = builder.snapshot();
    for (channel, parameter) in [
        (7, HIGH_PASS_FREQUENCY_PARAMETER),
        (6, LOW_PASS_FREQUENCY_PARAMETER),
    ] {
        let action = DirectParameterAction::new(channel, parameter, 120).unwrap();
        assert!(base.linked_predictions(&[action]).is_empty());
    }
    let action = DirectParameterAction::new(6, HIGH_PASS_FREQUENCY_PARAMETER, 120).unwrap();
    let [prediction] = base.linked_predictions(&[action])[..] else {
        panic!("the O2 high-pass write moves the O1 low-pass")
    };
    assert_eq!(prediction.link.evidence, LinkEvidence::Observed);
    assert_eq!((prediction.follower.output, prediction.before), (1, 90));
}

// TIN-6805 replays the 2026-10-20 PA-leg write. Its receipt is
// `dcxctl-tw-9c56384` and its plan is `pa.dcx-write-plan.json`. The raw S0
// and S2b frames stay on PZM, so the baseline is synthetic. It holds the
// recorded pre-write values at the bytes the event touched: O1-O3 unmuted,
// O4 high-pass BW24 at code 180, O3 low-pass frequency at code 180 and
// Dump0 101 = 0 with its carrier Dump0 108 bit 0 clear. The O3 low-pass code
// sits at Dump1 205 = 52 with carrier Dump1 212 = 81. The record names
// three bytes outside the plan: Dump0 101 0 -> 1, Dump1 205 52 -> 74 and
// Dump1 212 81 -> 80.

/// The PA-leg plan: mute O1-O3, then set O4 high-pass LR24 at 100 Hz, which
/// encodes as code 74.
fn pa_leg_transaction(base: &SnapshotV1) -> WriteTransactionV1 {
    let mut document = plan(vec![
        TypedChange::OutputMute {
            output: 1,
            muted: true,
        },
        TypedChange::OutputMute {
            output: 2,
            muted: true,
        },
        TypedChange::OutputMute {
            output: 3,
            muted: true,
        },
        TypedChange::Crossover {
            output: 4,
            side: CrossoverSide::HighPass,
            filter: CrossoverFilter::LinkwitzRiley24,
            frequency_hz: Some(100.0),
        },
    ]);
    // Moving an active 987 Hz high-pass down to 99 Hz loosens protection.
    document.allow_protection_change = true;
    let policy = WritePolicyV1 {
        allow_protection_change: true,
        ..WritePolicyV1::default()
    };
    plan_writes(base, &document, &policy).unwrap()
}

/// Dump0 frame offset of the device-maintained byte in the `XCUR` setup
/// header, and its carrier. Frame offset 101 is decoded offset 77, at packing
/// group 11 position 0.
const DUMP0_XCUR_FLAG: usize = 101;
const DUMP0_XCUR_FLAG_CARRIER: usize = 108;

/// Returns a copy of the snapshot with its Dump0 frame patched in place.
fn with_dump0(snapshot: &SnapshotV1, patch: impl FnOnce(&mut Vec<u8>)) -> SnapshotV1 {
    let mut dump0 = snapshot.frame(crate::SnapshotSection::Dump0).to_vec();
    patch(&mut dump0);
    SnapshotV1::from_frames(
        snapshot.frame(crate::SnapshotSection::Identity),
        &dump0,
        snapshot.frame(crate::SnapshotSection::Dump1),
    )
    .unwrap()
}

/// A readback shaped as the device produced it: the snapshot plus the Dump0
/// 101 move. The device keeps each dump's modulo-128 trailer balance, so a
/// +1 at 101 lowers the Dump0 trailer by 1.
fn device_moves_xcur_flag(snapshot: &SnapshotV1, value: u8) -> SnapshotV1 {
    with_dump0(snapshot, |dump0| {
        let before = dump0[DUMP0_XCUR_FLAG];
        dump0[DUMP0_XCUR_FLAG] = value;
        let trailer = dump0.len() - 2;
        dump0[trailer] = dump0[trailer].wrapping_add(before).wrapping_sub(value) & 0x7f;
    })
}

fn uncontained_offsets(
    plan: &ApplyPlanV1,
    readback: &SnapshotV1,
) -> Vec<(crate::SnapshotSection, usize, u8, u8)> {
    plan.uncontained_changes(readback)
        .unwrap()
        .into_iter()
        .map(|change| (change.section, change.offset, change.before, change.after))
        .collect()
}

#[test]
fn pa_leg_replay_frame_addresses_only_the_planned_fields() {
    let base = linked_baseline();
    let dump0 = base.frame(crate::SnapshotSection::Dump0);
    assert_eq!(
        (
            dump0[DUMP0_XCUR_FLAG],
            dump0[DUMP0_XCUR_FLAG_CARRIER] & 0x01
        ),
        (0, 0)
    );
    let transaction = pa_leg_transaction(&base);
    // Five actions: three mutes and the O4 high-pass frequency and type.
    let mut addresses = wires(&transaction)
        .iter()
        .map(|wire| (wire[0], wire[1]))
        .collect::<Vec<_>>();
    addresses.sort_unstable();
    assert_eq!(
        addresses,
        [
            (output_channel(1), MUTE_PARAMETER),
            (output_channel(2), MUTE_PARAMETER),
            (output_channel(3), MUTE_PARAMETER),
            (output_channel(4), HIGH_PASS_TYPE_PARAMETER),
            (output_channel(4), HIGH_PASS_FREQUENCY_PARAMETER),
        ]
    );
    // No planned action owns any bit of the three moved bytes: the encoder
    // and planner did not write them. The device moved them.
    let masks = transaction.apply_plan.projected_masks();
    let mask = |section, offset| masks.get(&(section, offset)).copied().unwrap_or(0);
    assert_eq!(mask(crate::SnapshotSection::Dump0, DUMP0_XCUR_FLAG), 0);
    assert_eq!(
        mask(crate::SnapshotSection::Dump0, DUMP0_XCUR_FLAG_CARRIER) & 0x01,
        0
    );
    assert_eq!(mask(crate::SnapshotSection::Dump1, 205), 0);
    assert_eq!(mask(crate::SnapshotSection::Dump1, 212), 0);
    // The O1-O3 mutes put the Dump0 trailer inside the plan, so a balanced
    // trailer move there is never reported on its own.
    assert_eq!(
        mask(crate::SnapshotSection::Dump0, DUMP0_RESPONSE_LEN - 2),
        0xff
    );
    // The O3 low-pass move is predicted as the observed linked follower.
    let [effect] = transaction.linked_effects.as_slice() else {
        panic!("one linked effect expected")
    };
    assert_eq!((effect.driver_output, effect.follower_output), (4, 3));
    assert_eq!((effect.before_code, effect.after_code), (180, 74));
    assert_eq!(effect.evidence, "observed");
    // The desired snapshot does not predict the Dump0 101 move.
    let desired = transaction.apply_plan.desired();
    assert_eq!(
        desired.frame(crate::SnapshotSection::Dump0)[DUMP0_XCUR_FLAG],
        0
    );
}

#[test]
fn pa_leg_replay_reports_the_dump0_101_device_move_under_its_own_field() {
    let base = linked_baseline();
    let transaction = pa_leg_transaction(&base);
    let plan = &transaction.apply_plan;
    assert!(plan.admits_device_moves());
    let readback = device_moves_xcur_flag(plan.desired(), 1);
    // All five written values read back, and the O3 follower is linked.
    let verification = verify_written_values(plan, &readback).unwrap();
    assert_eq!(verification.values.len(), 5);
    assert!(verification.values.iter().all(|value| value.matches));
    let [linked] = verification.linked_changes.as_slice() else {
        panic!("one linked change expected")
    };
    assert!(linked.contained);
    assert_eq!(
        linked
            .changes
            .iter()
            .map(|change| (change.offset, change.before, change.after))
            .collect::<Vec<_>>(),
        [(205, 52, 74), (212, 81, 80)]
    );
    // Ruling 69: the device move is contained and reported on its own.
    let expected_move = crate::DeviceMoveV1 {
        classification: "device",
        rule: "dump0_101_set_by_device",
        section: crate::SnapshotSection::Dump0,
        offset: DUMP0_XCUR_FLAG,
        before: 0,
        after: 1,
    };
    assert_eq!(
        verification.device_moves,
        std::slice::from_ref(&expected_move)
    );
    assert_eq!(
        plan.device_moves(&readback).unwrap(),
        std::slice::from_ref(&expected_move)
    );
    assert_eq!(verification.uncontained_changes, 0);
    assert!(!verification.readback_matches_desired);
    assert_eq!(verification.status, "consistent");
    let json = serde_json::to_value(&verification).unwrap();
    assert_eq!(
        json["device_moves"],
        serde_json::json!([{
            "classification": "device",
            "rule": "dump0_101_set_by_device",
            "section": "dump0",
            "offset": 101,
            "before": 0,
            "after": 1,
        }])
    );
    let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
    apply.begin_apply().unwrap();
    let receipt = apply.verify_apply_readback(&readback).unwrap();
    assert!(!receipt.is_exact());
    assert!(receipt.is_verified());
    assert_eq!(receipt.device_moves(), [expected_move]);
    assert_eq!(apply.state(), crate::ApplyTransactionState::Verified);
}

/// The device move breaks no check when it does not happen: an exact
/// readback still verifies and reports no move.
#[test]
fn pa_leg_replay_exact_readback_reports_no_device_move() {
    let base = linked_baseline();
    let transaction = pa_leg_transaction(&base);
    let plan = &transaction.apply_plan;
    let verification = verify_written_values(plan, plan.desired()).unwrap();
    assert_eq!(verification.status, "consistent");
    assert!(verification.readback_matches_desired);
    assert!(verification.device_moves.is_empty());
    let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
    apply.begin_apply().unwrap();
    let receipt = apply.verify_apply_readback(plan.desired()).unwrap();
    assert!(receipt.is_exact() && receipt.is_verified());
    assert!(receipt.device_moves().is_empty());
}

#[test]
fn pa_leg_replay_refuses_every_other_device_move() {
    let base = linked_baseline();
    let transaction = pa_leg_transaction(&base);
    let plan = &transaction.apply_plan;
    let desired = plan.desired();
    let dump0 = crate::SnapshotSection::Dump0;
    let dump1 = crate::SnapshotSection::Dump1;
    // Each case is one device move that no plan field or rule explains.
    // Ruling 69 allows Dump0 101 to move from 0 to 1 only, with the Dump0
    // trailer kept in balance.
    let cases: [(&str, SnapshotV1, (crate::SnapshotSection, usize)); 8] = [
        (
            "Dump0 101 at a value other than 1",
            device_moves_xcur_flag(desired, 2),
            (dump0, DUMP0_XCUR_FLAG),
        ),
        (
            "Dump0 101 at the maximum 7-bit value",
            device_moves_xcur_flag(desired, 0x7f),
            (dump0, DUMP0_XCUR_FLAG),
        ),
        (
            "Dump0 101 at 1 with the Dump0 trailer left unbalanced",
            with_dump0(desired, |frame| frame[DUMP0_XCUR_FLAG] = 1),
            (dump0, DUMP0_XCUR_FLAG),
        ),
        (
            "Dump0 101 at 1 and its high bit set in carrier 108",
            with_dump0(&device_moves_xcur_flag(desired, 1), |frame| {
                frame[DUMP0_XCUR_FLAG_CARRIER] |= 0x01;
            }),
            (dump0, DUMP0_XCUR_FLAG_CARRIER),
        ),
        (
            "the high bit of Dump0 101 in carrier 108",
            with_dump0(desired, |frame| frame[DUMP0_XCUR_FLAG_CARRIER] |= 0x01),
            (dump0, DUMP0_XCUR_FLAG_CARRIER),
        ),
        (
            "O3 low-pass at a code other than the written driver code",
            with_dump1(desired, |frame| frame[205] = 75),
            (dump1, 205),
        ),
        (
            "an O3 limiter bit in the shared carrier 212",
            with_dump1(desired, |frame| frame[212] &= !0x10),
            (dump1, 212),
        ),
        (
            "the O4 low-pass frequency",
            with_dump1(desired, |frame| {
                let location = reviewed_address(8, LOW_PASS_FREQUENCY_PARAMETER)
                    .unwrap()
                    .location;
                frame[location.low_offset()] ^= 0x01;
            }),
            (
                dump1,
                reviewed_address(8, LOW_PASS_FREQUENCY_PARAMETER)
                    .unwrap()
                    .location
                    .low_offset(),
            ),
        ),
    ];
    for (name, readback, (section, offset)) in cases {
        let uncontained = uncontained_offsets(plan, &readback);
        assert!(
            uncontained
                .iter()
                .any(|&(seen, at, _, _)| (seen, at) == (section, offset)),
            "{name}: expected {section:?} {offset} uncontained, got {uncontained:?}"
        );
        let verification = verify_written_values(plan, &readback).unwrap();
        assert_eq!(verification.status, "inconsistent", "{name}");
        let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
        apply.begin_apply().unwrap();
        apply.verify_apply_readback(&readback).unwrap();
        assert_eq!(
            apply.state(),
            crate::ApplyTransactionState::RollbackRequired,
            "{name}"
        );
    }
}

/// TIN-6805 acceptance 1, under ruling 69 (Linear TIN-5385 comment
/// `50be9d3b`, "Yes, value 1 only"): a compliant PA-leg write whose
/// readback shows the device setting Dump0 101 from 0 to 1 is contained,
/// consistent and verified.
#[test]
fn pa_leg_replay_compliant_write_is_contained_and_verified() {
    let base = linked_baseline();
    let transaction = pa_leg_transaction(&base);
    let plan = &transaction.apply_plan;
    let readback = device_moves_xcur_flag(plan.desired(), 1);
    assert_eq!(uncontained_offsets(plan, &readback), []);
    let verification = verify_written_values(plan, &readback).unwrap();
    assert_eq!(verification.status, "consistent");
    let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
    apply.begin_apply().unwrap();
    apply.verify_apply_readback(&readback).unwrap();
    assert_eq!(apply.state(), crate::ApplyTransactionState::Verified);
}

/// The reverse move, 1 to 0, stays refused: the rule names one direction.
#[test]
fn pa_leg_replay_refuses_dump0_101_moving_from_1_to_0() {
    let base = device_moves_xcur_flag(&linked_baseline(), 1);
    let transaction = pa_leg_transaction(&base);
    let plan = &transaction.apply_plan;
    let readback = device_moves_xcur_flag(plan.desired(), 0);
    assert_eq!(
        uncontained_offsets(plan, &readback),
        [(crate::SnapshotSection::Dump0, DUMP0_XCUR_FLAG, 1, 0)]
    );
    assert!(plan.device_moves(&readback).unwrap().is_empty());
    let verification = verify_written_values(plan, &readback).unwrap();
    assert_eq!(verification.status, "inconsistent");
    let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
    apply.begin_apply().unwrap();
    apply.verify_apply_readback(&readback).unwrap();
    assert_eq!(
        apply.state(),
        crate::ApplyTransactionState::RollbackRequired
    );
    // A baseline already at 1 that stays at 1 is no move at all.
    let verification = verify_written_values(plan, plan.desired()).unwrap();
    assert_eq!(verification.status, "consistent");
    assert!(verification.device_moves.is_empty());
}

/// A typed write that leaves Dump0 alone does not mask the Dump0 trailer, so
/// the trailer balance is checked on its own: a balanced move is contained,
/// an unbalanced one names both bytes.
#[test]
fn device_move_in_a_dump1_only_typed_write_needs_a_balanced_trailer() {
    let base = linked_baseline();
    let transaction = o4_hpf_lr24_100hz(&base);
    let plan = &transaction.apply_plan;
    assert!(plan.admits_device_moves());
    let trailer = DUMP0_RESPONSE_LEN - 2;
    let masks = plan.projected_masks();
    assert!(!masks.contains_key(&(crate::SnapshotSection::Dump0, trailer)));
    let balanced = device_moves_xcur_flag(plan.desired(), 1);
    assert_eq!(uncontained_offsets(plan, &balanced), []);
    assert_eq!(
        verify_written_values(plan, &balanced).unwrap().status,
        "consistent"
    );
    let unbalanced = with_dump0(plan.desired(), |frame| frame[DUMP0_XCUR_FLAG] = 1);
    let base_trailer = base.frame(crate::SnapshotSection::Dump0)[trailer];
    assert_eq!(
        uncontained_offsets(plan, &unbalanced),
        [(crate::SnapshotSection::Dump0, DUMP0_XCUR_FLAG, 0, 1)]
    );
    assert_eq!(
        unbalanced.frame(crate::SnapshotSection::Dump0)[trailer],
        base_trailer
    );
    assert!(plan.device_moves(&unbalanced).unwrap().is_empty());
    assert_eq!(
        verify_written_values(plan, &unbalanced).unwrap().status,
        "inconsistent"
    );
    // A balanced move beside a second unplanned, also balanced, Dump0 byte
    // move excuses only 101.
    let other = DUMP0_XCUR_FLAG + 1;
    let with_other = with_dump0(&balanced, |frame| {
        let before = frame[other];
        frame[other] ^= 0x01;
        frame[trailer] = frame[trailer]
            .wrapping_add(before)
            .wrapping_sub(frame[other])
            & 0x7f;
    });
    let uncontained = uncontained_offsets(plan, &with_other);
    assert!(uncontained.iter().any(
        |&(section, offset, _, _)| (section, offset) == (crate::SnapshotSection::Dump0, other)
    ));
    assert!(
        !uncontained
            .iter()
            .any(|&(section, offset, _, _)| (section, offset)
                == (crate::SnapshotSection::Dump0, DUMP0_XCUR_FLAG))
    );
    assert_eq!(
        verify_written_values(plan, &with_other).unwrap().status,
        "inconsistent"
    );
}

/// A typed write that touches Dump0 puts the whole Dump0 trailer inside the
/// plan, so the trailer is never reported on its own. The balance check in
/// the rule still holds there: Dump0 101 at 1 with the trailer not moved,
/// moved by the wrong step or moved the wrong way is no device move. The byte
/// is uncontained, and apply, `write verify` and rollback all refuse it.
#[test]
fn device_move_in_a_dump0_typed_write_needs_a_balanced_trailer() {
    let base = linked_baseline();
    let transaction = pa_leg_transaction(&base);
    let plan = &transaction.apply_plan;
    assert!(plan.admits_device_moves());
    let trailer = DUMP0_RESPONSE_LEN - 2;
    assert_eq!(
        plan.projected_masks()
            .get(&(crate::SnapshotSection::Dump0, trailer)),
        Some(&0xff)
    );
    // The device step is 101 up by 1 and the trailer down by 1. Each case
    // sets 101 to 1 and moves the trailer by another amount.
    for (name, trailer_step) in [
        ("trailer not moved", 0u8),
        ("trailer down by 2", 0x7e),
        ("trailer up by 1", 0x01),
    ] {
        let unbalanced = |snapshot: &SnapshotV1| {
            with_dump0(snapshot, |frame| {
                frame[DUMP0_XCUR_FLAG] = 1;
                frame[trailer] = frame[trailer].wrapping_add(trailer_step) & 0x7f;
            })
        };
        let readback = unbalanced(plan.desired());
        assert_eq!(
            uncontained_offsets(plan, &readback),
            [(crate::SnapshotSection::Dump0, DUMP0_XCUR_FLAG, 0, 1)],
            "{name}"
        );
        assert!(plan.device_moves(&readback).unwrap().is_empty(), "{name}");
        let verification = verify_written_values(plan, &readback).unwrap();
        assert_eq!(verification.status, "inconsistent", "{name}");
        assert!(verification.device_moves.is_empty(), "{name}");
        let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
        apply.begin_apply().unwrap();
        let receipt = apply.verify_apply_readback(&readback).unwrap();
        assert!(!receipt.is_verified(), "{name}");
        assert!(receipt.device_moves().is_empty(), "{name}");
        assert_eq!(
            apply.state(),
            crate::ApplyTransactionState::RollbackRequired,
            "{name}"
        );
        let mut rollback = ApplyTransactionV1::resume_rollback(&transaction.rollback_plan).unwrap();
        rollback.begin_rollback().unwrap();
        let receipt = rollback
            .verify_rollback_readback(&unbalanced(&base))
            .unwrap();
        assert!(!receipt.is_verified(), "{name}");
        assert!(receipt.device_moves().is_empty(), "{name}");
        assert_eq!(
            rollback.state(),
            crate::ApplyTransactionState::Faulted,
            "{name}"
        );
    }
}

/// The rule covers typed writes only. A plan without a typed-write-lane
/// address, here the O4 mute, keeps exact equality.
#[test]
fn device_move_stays_uncontained_outside_a_typed_write() {
    let base = Builder::new().snapshot();
    let mute = DirectParameterAction::new(output_channel(4), MUTE_PARAMETER, 1).unwrap();
    let transaction = ApplyTransactionV1::stage_projected(base, vec![mute]).unwrap();
    let plan = transaction.apply_plan();
    assert!(!plan.admits_device_moves());
    let readback = device_moves_xcur_flag(plan.desired(), 1);
    assert!(plan.device_moves(&readback).unwrap().is_empty());
    let uncontained = uncontained_offsets(plan, &readback);
    assert!(
        uncontained
            .iter()
            .any(|&(section, offset, _, _)| (section, offset)
                == (crate::SnapshotSection::Dump0, DUMP0_XCUR_FLAG))
    );
    let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
    apply.begin_apply().unwrap();
    let receipt = apply.verify_apply_readback(&readback).unwrap();
    assert!(!receipt.is_verified());
    assert!(receipt.device_moves().is_empty());
    assert_eq!(
        apply.state(),
        crate::ApplyTransactionState::RollbackRequired
    );
}

/// Rollback after a write that moved Dump0 101: the inverse cannot reach
/// the byte, so a restored readback that differs from the baseline only by
/// that allowed move rolls back and reports it. Any other value at 101, an
/// unbalanced trailer or a carrier bit still faults.
#[test]
fn pa_leg_replay_rollback_accepts_dump0_101_left_at_1() {
    let base = linked_baseline();
    let transaction = pa_leg_transaction(&base);
    let rollback_after = |restored: &SnapshotV1| {
        let mut rollback = ApplyTransactionV1::resume_rollback(&transaction.rollback_plan).unwrap();
        rollback.begin_rollback().unwrap();
        let receipt = rollback.verify_rollback_readback(restored).unwrap().clone();
        (rollback.state(), receipt)
    };
    let (state, receipt) = rollback_after(&device_moves_xcur_flag(&base, 1));
    assert_eq!(state, crate::ApplyTransactionState::RolledBack);
    assert!(!receipt.is_exact());
    assert!(receipt.is_verified());
    assert_eq!(
        receipt
            .device_moves()
            .iter()
            .map(|change| (change.rule, change.offset, change.before, change.after))
            .collect::<Vec<_>>(),
        [("dump0_101_set_by_device", DUMP0_XCUR_FLAG, 0, 1)]
    );
    // The byte back at 0 is an exact restore with no move.
    let (state, receipt) = rollback_after(&base);
    assert_eq!(state, crate::ApplyTransactionState::RolledBack);
    assert!(receipt.is_exact() && receipt.device_moves().is_empty());
    for (name, restored) in [
        ("value 2", device_moves_xcur_flag(&base, 2)),
        (
            "unbalanced trailer",
            with_dump0(&base, |frame| frame[DUMP0_XCUR_FLAG] = 1),
        ),
        (
            "carrier bit",
            with_dump0(&device_moves_xcur_flag(&base, 1), |frame| {
                frame[DUMP0_XCUR_FLAG_CARRIER] |= 0x01;
            }),
        ),
        (
            "an O1 mute left written",
            device_moves_xcur_flag(transaction.apply_plan.desired(), 1),
        ),
    ] {
        let (state, receipt) = rollback_after(&restored);
        assert_eq!(state, crate::ApplyTransactionState::Faulted, "{name}");
        assert!(!receipt.is_verified(), "{name}");
    }
}

/// The rule's carrier is the 7-of-8 carrier of Dump0 101 per the layout
/// packing rule: payload 88, carrier `13 + 88 + 7 = 108`, bit 0.
#[test]
fn dump0_101_rule_names_its_7_of_8_carrier() {
    let [rule] = crate::ALLOWED_DEVICE_MOVES;
    let payload = rule.offset - crate::layout::PACKED_PAYLOAD_START;
    assert_eq!(
        rule.carrier,
        (
            crate::layout::PACKED_PAYLOAD_START + 8 * (payload / 8) + 7,
            u8::try_from(payload % 8).unwrap()
        )
    );
    assert_eq!(rule.carrier, (DUMP0_XCUR_FLAG_CARRIER, 0));
    assert_eq!((rule.before, rule.after), (0, 1));
}

/// A baseline whose carrier 108 bit 0 is already set holds Dump0 101 at the
/// logical value 128, not 0. Low bits moving 0 to 1 there take the logical
/// value from 128 to 129, which ruling 69 does not allow. Apply, write verify
/// and rollback all refuse it and report no device move.
#[test]
fn pa_leg_replay_refuses_dump0_101_when_its_carrier_bit_is_set() {
    // Set the carrier bit and keep the Dump0 trailer in balance.
    let base = with_dump0(&linked_baseline(), |frame| {
        let trailer = frame.len() - 2;
        let before = frame[DUMP0_XCUR_FLAG_CARRIER];
        frame[DUMP0_XCUR_FLAG_CARRIER] |= 0x01;
        frame[trailer] = frame[trailer]
            .wrapping_add(before)
            .wrapping_sub(frame[DUMP0_XCUR_FLAG_CARRIER])
            & 0x7f;
    });
    assert_eq!(
        base.frame(crate::SnapshotSection::Dump0)[DUMP0_XCUR_FLAG_CARRIER] & 0x01,
        0x01
    );
    let transaction = pa_leg_transaction(&base);
    let plan = &transaction.apply_plan;
    assert!(plan.admits_device_moves());
    let readback = device_moves_xcur_flag(plan.desired(), 1);
    assert_eq!(
        uncontained_offsets(plan, &readback),
        [(crate::SnapshotSection::Dump0, DUMP0_XCUR_FLAG, 0, 1)]
    );
    assert!(plan.device_moves(&readback).unwrap().is_empty());
    let verification = verify_written_values(plan, &readback).unwrap();
    assert_eq!(verification.status, "inconsistent");
    assert!(verification.device_moves.is_empty());
    let mut apply = ApplyTransactionV1::from_apply_plan(plan).unwrap();
    apply.begin_apply().unwrap();
    let receipt = apply.verify_apply_readback(&readback).unwrap();
    assert!(!receipt.is_verified());
    assert!(receipt.device_moves().is_empty());
    assert_eq!(
        apply.state(),
        crate::ApplyTransactionState::RollbackRequired
    );
    // Rollback with the low bits left at 1 under the set carrier bit faults.
    let mut rollback = ApplyTransactionV1::resume_rollback(&transaction.rollback_plan).unwrap();
    rollback.begin_rollback().unwrap();
    let receipt = rollback
        .verify_rollback_readback(&device_moves_xcur_flag(&base, 1))
        .unwrap();
    assert!(!receipt.is_verified());
    assert!(receipt.device_moves().is_empty());
    assert_eq!(rollback.state(), crate::ApplyTransactionState::Faulted);
}

#[test]
fn captured_filter_curves_combine_only_enabled_bands_and_keep_invalid_banks_unknown() {
    let mut builder = Builder::new();
    for (output, kind) in [(1, 0), (2, 2)] {
        let channel = output_channel(output);
        builder
            .set(channel, EQ_ENABLED_PARAMETER, 1)
            .set(channel, EQ_COUNT_PARAMETER, 2);
        builder.set(channel, band_parameter(1, BandField::Gain), 210);
        builder.set(channel, band_parameter(2, BandField::Kind), kind);
        builder.set(channel, band_parameter(2, BandField::Gain), 90);
        builder.set(channel, band_parameter(3, BandField::Gain), 300);
    }
    let invalid = output_channel(6);
    builder.set(invalid, band_parameter(1, BandField::Kind), 3);
    let snapshot = builder.snapshot();
    let inspection = inspect_outputs(&snapshot).unwrap();
    assert_eq!(inspection.state.snapshot_digest, snapshot.digest());
    let low = inspection.peq_db[0].as_ref().unwrap();
    let high = inspection.peq_db[1].as_ref().unwrap();
    assert!((inspection.frequency_hz[160] - 640.0).abs() < f64::EPSILON);
    for curve in [low, high] {
        assert!((curve[160] - 3.0).abs() < 0.001);
    }
    assert!(low[0] < -5.9 && high[0].abs() < 0.1);
    assert!(high[320] < -5.9 && low[320].abs() < 0.1);
    assert!(
        inspection.peq_db[3]
            .as_ref()
            .unwrap()
            .iter()
            .all(|db| db.abs() < f64::EPSILON)
    );
    assert!(inspection.peq_db[5].is_none());
    assert_eq!(
        inspection.state.outputs[5].fields["peq"]["out_of_domain"],
        true
    );
}

#[test]
fn band_proposal_matches_the_planner_and_reserved_lanes_receive_no_carrier() {
    use crate::eq_proposal::{EqProposal, preview};
    let snapshot = baseline();
    let edit = |output| EqProposal {
        snapshot_digest: snapshot.digest().to_owned(),
        output,
        band: 1,
        codes: crate::peq_bank::BandCodes {
            frequency_code: 160,
            gain_code: 120,
            q_code: 20,
            kind_code: 1,
            slope_code: 0,
        },
        activate: true,
    };
    let result = preview(&snapshot, edit(1)).unwrap();
    let plan = result.write_plan.unwrap();
    assert!(!plan.allow_routing && !plan.allow_unmute && !plan.allow_protection_change);
    let ordinary = plan_writes(&snapshot, &plan, &WritePolicyV1::default()).unwrap();
    assert_eq!(ordinary.writes, result.writes);
    let desired = inspect_outputs(ordinary.apply_plan.desired()).unwrap();
    assert_eq!(&result.predicted_db, desired.peq_db[0].as_ref().unwrap());
    assert!((result.predicted_db[160] + 3.0).abs() < 0.001);
    for reserved in [5, 6] {
        let held = preview(&snapshot, edit(reserved)).unwrap();
        assert!(held.write_plan.is_none() && held.writes.is_empty());
        assert_eq!(result.predicted_db, held.predicted_db);
    }
    let mut bad = edit(1);
    bad.band = 3;
    assert!(preview(&snapshot, bad).is_err());
    let mut boost = edit(2);
    boost.codes.gain_code = 160;
    assert!(preview(&snapshot, boost).is_err());
    let mut stale = edit(3);
    stale.snapshot_digest.clear();
    assert!(preview(&snapshot, stale).is_err());
    let mut unsafe_base = Builder::new();
    unsafe_base.set(output_channel(6), MUTE_PARAMETER, 0);
    let unsafe_base = unsafe_base.snapshot();
    let mut req = edit(1);
    req.snapshot_digest = unsafe_base.digest().to_owned();
    let held = preview(&unsafe_base, req).unwrap();
    assert!(held.write_plan.is_none() && held.writes.is_empty());
}
