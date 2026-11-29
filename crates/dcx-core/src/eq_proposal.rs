//! Read-only, snapshot-bound proposals for one output EQ band.
use serde::{Deserialize, Serialize};

use crate::{
    SnapshotV1, layout,
    peq_bank::{self, BandCodes},
    typed_write::{
        PeqKind, PlannedWriteV1, TypedChange, WRITE_PLAN_SCHEMA, WritePlanV1, WritePolicyV1,
        peq_curve, plan_writes,
    },
};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EqProposal {
    pub snapshot_digest: String,
    pub output: u8,
    pub band: u8,
    pub codes: BandCodes,
    pub activate: bool,
}

#[derive(Debug, Serialize)]
pub struct ProposalDiff {
    pub request: EqProposal,
    pub predicted_db: Vec<f64>,
    pub write_plan: Option<WritePlanV1>,
    pub writes: Vec<PlannedWriteV1>,
    pub reason: String,
}

/// Compare one cut-only band edit with the exact captured bank. Reserved
/// outputs can be modeled here but never receive a typed plan.
///
/// # Errors
///
/// Rejects a different baseline, bad band codes or unsupported activation.
pub fn preview(snapshot: &SnapshotV1, request: EqProposal) -> Result<ProposalDiff, String> {
    if request.snapshot_digest != snapshot.digest() {
        return Err("Proposal refers to another snapshot".into());
    }
    let mut bank =
        peq_bank::decode_peq_bank(snapshot, request.output).map_err(|e| e.to_string())?;
    let codes = request.codes;
    codes
        .actions(request.output, request.band)
        .map_err(|e| e.to_string())?;
    if codes.gain_code > layout::UNITY_GAIN_CODE {
        return Err("Reviewed output EQ proposals support cuts and unity gain".into());
    }
    let activate = request.activate;
    if activate
        && (request.band > bank.eq_count + 1
            || bank.eq_count.max(request.band) > layout::MAX_ACTIVE_PEQ_BANDS)
    {
        return Err(
            "Activation accepts an existing band or the next free band, through band eight".into(),
        );
    }
    let freq = peq_bank::frequency_hz(codes.frequency_code);
    let q = peq_bank::q_value(codes.q_code);
    let db = peq_bank::gain_db(codes.gain_code);
    let filter = PeqKind::from_code(codes.kind_code).ok_or("Invalid filter shape")?;
    let slot = &mut bank.bands[usize::from(request.band - 1)];
    slot.codes = codes;
    slot.frequency_hz = freq;
    slot.q = q;
    slot.gain_db = db;
    let mut changes = vec![TypedChange::PeqBand {
        output: request.output,
        band: request.band,
        frequency_hz: freq,
        q,
        gain_db: db,
        filter,
        shelf_slope_db: Some(if codes.slope_code == 0 { 6 } else { 12 }),
    }];
    if activate && request.band > bank.eq_count {
        changes.push(TypedChange::PeqBandCount {
            output: request.output,
            count: request.band,
        });
        slot.active = true;
    }
    if activate && !bank.eq_enabled {
        changes.push(TypedChange::PeqEnabled {
            output: request.output,
            enabled: true,
        });
        bank.eq_enabled = true;
    }
    let grid: Vec<_> = (0..=layout::MAX_FREQUENCY_CODE)
        .map(peq_bank::frequency_hz)
        .collect();
    let predicted_db = peq_curve(&bank, &grid);
    let mut result = ProposalDiff {
        request,
        predicted_db,
        write_plan: None,
        writes: Vec::new(),
        reason: String::new(),
    };
    if !layout::TYPED_WRITE_OUTPUTS.contains(&result.request.output) {
        result.reason =
            "Reserved output. Offline curve only. The typed write lane excludes O5 and O6.".into();
        return Ok(result);
    }
    let plan = WritePlanV1 {
        schema: WRITE_PLAN_SCHEMA.into(),
        device_id: snapshot.device().get(),
        allow_routing: false,
        allow_unmute: false,
        allow_protection_change: false,
        changes,
    };
    match plan_writes(snapshot, &plan, &WritePolicyV1::default()) {
        Ok(tx) => {
            result.writes = tx.writes;
            result.write_plan = Some(plan);
            result.reason = if result.request.output == 4 {
                "Offline plan. Use Edit O4 Vocal EQ for an eligible single active-band audition."
            } else {
                "Offline plan for a protected speaker output. Live apply requires the attended typed-write lane."
            }.into();
        }
        Err(error) => {
            result.reason =
                format!("Offline curve only. The typed planner refused this edit: {error}");
        }
    }
    Ok(result)
}
