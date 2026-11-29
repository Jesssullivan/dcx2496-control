//! Deterministic, versioned DCX snapshot and fail-closed apply planning.
//!
//! Dump payload semantics remain broadly unestablished on the named device.
//! This module preserves exact validated wire frames and exposes only the
//! closed reviewed projections in [`crate::layout`], transcribed from the
//! pinned MIT `DuinoDCX` `00b9d70` layout: PEQ on/off, PEQ band count, and the
//! nine PEQ bands of every output, plus the O4 output mute, and the MVP
//! routing addresses admitted by `dec-autonomous-muted-bench-20261007`
//! (O4/O5/O6 mutes, O3/O4 sources, setup input sum off/A+B), which are
//! pending their first exact device readback. O1/PEQ9 has
//! named-device readback; the O4 mute address is fixture-derived and pending
//! the Legalab WORD-FS-A silent mute-frame rehearsal, O4 PEQ on/off, band
//! count and band 1 frequency/Q/gain/slope have exact device readback
//! (2026-10-08), and every other PEQ address is pending its first exact device
//! readback. Projection preserves the observed modulo-128 balance of the
//! device-maintained Dump0 and Dump1 trailers; every other dump
//! byte remains opaque and unappliable. Apply plans accept only explicit
//! checked direct-parameter actions with cut-only PEQ gains, routing fields in
//! their fixed apply order, and exact inverses; they never accept
//! caller-supplied frames.

use std::{fmt, fmt::Write as _};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use thiserror::Error;

use crate::{
    layout::{
        BandField, EQ_COUNT_PARAMETER, EQ_ENABLED_PARAMETER, LIMITER_ENABLED_PARAMETER,
        LINKED_CROSSOVERS, LINKED_LIMITER_OUTPUTS, LinkEvidence, LinkedCrossover,
        MAX_LEVEL_STEP_CODES, OUTPUT_COUNT, OutputField, PACKED_PAYLOAD_START, PEQ_BANDS,
        ReviewedAddress, UNITY_GAIN_CODE, band_parameter, budgeted_rise, output_channel,
        packing_carrier, reviewed_address, routing_rank,
    },
    protocol::{
        DUMP0_RESPONSE_LEN, DUMP1_RESPONSE_LEN, DecodedMessage, DeviceId, DirectParameterAction,
        DirectParameterCommand, DumpPart, MAX_DIRECT_PARAMETER_ACTIONS, ProtocolError,
        SearchResponse26, decode, parse_frame,
    },
};

/// Wire/schema version of [`SnapshotV1`].
pub const SNAPSHOT_SCHEMA_VERSION: u16 = 1;
/// Wire/schema version of [`SnapshotDiffV1`].
pub const SNAPSHOT_DIFF_SCHEMA_VERSION: u16 = 1;
/// Wire/schema version of [`ApplyPlanV1`] and [`RollbackPlanV1`].
pub const APPLY_PLAN_SCHEMA_VERSION: u16 = 1;
/// Hard input ceiling for one serialized raw snapshot carrier.
pub const MAX_SNAPSHOT_JSON_BYTES: usize = 64 * 1_024;
/// Hard input ceiling for a standalone apply or rollback carrier.
pub const MAX_PLAN_JSON_BYTES: usize = 256 * 1_024;
/// Maximum typed actions in one bounded direct-parameter apply frame.
pub const MAX_APPLY_ACTIONS: usize = MAX_DIRECT_PARAMETER_ACTIONS;

const DIGEST_PREFIX: &str = "sha256/";
const SNAPSHOT_DOMAIN: &[u8] = b"dcx2496.snapshot/v1\0";
const APPLY_PLAN_DOMAIN: &[u8] = b"dcx2496.apply-plan/v1\0";
const ROLLBACK_PLAN_DOMAIN: &[u8] = b"dcx2496.rollback-plan/v1\0";
#[cfg(test)]
const DUMP0_PACKED_PAYLOAD_START: usize = PACKED_PAYLOAD_START;
#[cfg(test)]
const DUMP0_DERIVED_TRAILER_OFFSET: usize = DUMP0_RESPONSE_LEN - 2;

/// One fixed component of a complete DCX snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotSection {
    /// Exact 26-byte Search identity frame.
    Identity,
    /// Exact first dump response frame.
    Dump0,
    /// Exact second dump response frame.
    Dump1,
}

impl SnapshotSection {
    const fn tag(self) -> u8 {
        match self {
            Self::Identity => 0,
            Self::Dump0 => 1,
            Self::Dump1 => 2,
        }
    }
}

/// Exact raw wire image for one snapshot component.
///
/// `Debug` redacts the frame. Serialization intentionally preserves it for a
/// local immutable rollback artifact; callers must not log or commit snapshots
/// captured from hardware.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct SnapshotImage {
    section: SnapshotSection,
    frame: Vec<u8>,
    digest: String,
}

impl SnapshotImage {
    fn new(section: SnapshotSection, frame: &[u8]) -> Self {
        Self {
            section,
            frame: frame.to_vec(),
            digest: digest_bytes(frame),
        }
    }
}

impl fmt::Debug for SnapshotImage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SnapshotImage")
            .field("section", &self.section)
            .field("frame_len", &self.frame.len())
            .field("digest", &self.digest)
            .field("frame", &"[redacted]")
            .finish()
    }
}

/// Complete, versioned, immutable DCX wire snapshot.
///
/// The digest covers a domain separator, schema version, device ID, section
/// tags, lengths, and exact raw frames in identity/Dump0/Dump1 order. It does
/// not depend on JSON key ordering or serializer behavior.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotV1 {
    schema_version: u16,
    device_id: DeviceId,
    identity: SnapshotImage,
    dump0: SnapshotImage,
    dump1: SnapshotImage,
    snapshot_digest: String,
}

impl SnapshotV1 {
    /// Validate three exact response frames and construct a complete snapshot.
    ///
    /// # Errors
    ///
    /// Fails for malformed frames, wrong response functions or parts, or any
    /// identity mismatch across Search, Dump0, and Dump1.
    pub fn from_frames(
        identity_frame: &[u8],
        dump0_frame: &[u8],
        dump1_frame: &[u8],
    ) -> Result<Self, SnapshotError> {
        let identity = SearchResponse26::parse(identity_frame)?;
        let device_id = identity.device();
        validate_dump(dump0_frame, device_id, DumpPart::Part0)?;
        validate_dump(dump1_frame, device_id, DumpPart::Part1)?;

        let identity = SnapshotImage::new(SnapshotSection::Identity, identity_frame);
        let dump0 = SnapshotImage::new(SnapshotSection::Dump0, dump0_frame);
        let dump1 = SnapshotImage::new(SnapshotSection::Dump1, dump1_frame);
        let snapshot_digest = snapshot_digest(device_id, [&identity, &dump0, &dump1]);
        Ok(Self {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            device_id,
            identity,
            dump0,
            dump1,
            snapshot_digest,
        })
    }

    /// Parse a serialized snapshot and revalidate every frame and digest.
    ///
    /// # Errors
    ///
    /// Fails closed for malformed JSON, unknown fields, unsupported schema,
    /// mismatched metadata, invalid frames, or any digest mismatch.
    pub fn from_json(bytes: &[u8]) -> Result<Self, SnapshotError> {
        if bytes.len() > MAX_SNAPSHOT_JSON_BYTES {
            return Err(SnapshotError::JsonTooLarge(bytes.len()));
        }
        let wire: SnapshotWire = serde_json::from_slice(bytes)?;
        if wire.schema_version != SNAPSHOT_SCHEMA_VERSION {
            return Err(SnapshotError::UnsupportedSchema(wire.schema_version));
        }
        validate_wire_image(&wire.identity, SnapshotSection::Identity)?;
        validate_wire_image(&wire.dump0, SnapshotSection::Dump0)?;
        validate_wire_image(&wire.dump1, SnapshotSection::Dump1)?;

        let snapshot =
            Self::from_frames(&wire.identity.frame, &wire.dump0.frame, &wire.dump1.frame)?;
        if snapshot.device_id != wire.device_id {
            return Err(SnapshotError::DeviceMismatch {
                section: SnapshotSection::Identity,
                expected: wire.device_id.get(),
                actual: snapshot.device_id.get(),
            });
        }
        require_digest("identity", &snapshot.identity.digest, &wire.identity.digest)?;
        require_digest("dump0", &snapshot.dump0.digest, &wire.dump0.digest)?;
        require_digest("dump1", &snapshot.dump1.digest, &wire.dump1.digest)?;
        require_digest("snapshot", &snapshot.snapshot_digest, &wire.snapshot_digest)?;
        Ok(snapshot)
    }

    /// Serialize a local snapshot artifact without affecting its digest.
    ///
    /// # Errors
    ///
    /// Returns a serializer error if the in-memory representation cannot be
    /// encoded, which is an invariant failure for this fixed schema.
    pub fn to_json(&self) -> Result<Vec<u8>, SnapshotError> {
        let bytes = serde_json::to_vec(self)?;
        if bytes.len() > MAX_SNAPSHOT_JSON_BYTES {
            return Err(SnapshotError::JsonTooLarge(bytes.len()));
        }
        Ok(bytes)
    }

    /// Snapshot schema version, always one for this type.
    pub const fn schema_version(&self) -> u16 {
        self.schema_version
    }

    /// Exact device address shared by all three responses.
    pub const fn device(&self) -> DeviceId {
        self.device_id
    }

    /// Canonical SHA-256 digest of the complete ordered snapshot.
    pub fn digest(&self) -> &str {
        &self.snapshot_digest
    }

    /// Exact validated raw frame for a section.
    ///
    /// Hardware-derived bytes may contain device-specific material and must
    /// remain in bounded local state rather than logs or repository fixtures.
    pub fn frame(&self, section: SnapshotSection) -> &[u8] {
        &self.image(section).frame
    }

    /// SHA-256 digest of one exact section frame.
    pub fn section_digest(&self, section: SnapshotSection) -> &str {
        &self.image(section).digest
    }

    /// Compare an observed snapshot with an exact desired snapshot.
    ///
    /// # Errors
    ///
    /// Different physical addresses are not a diff; they are a binding error.
    pub fn diff(&self, desired: &Self) -> Result<SnapshotDiffV1, SnapshotDiffError> {
        if self.device_id != desired.device_id {
            return Err(SnapshotDiffError::DeviceMismatch {
                observed: self.device_id.get(),
                desired: desired.device_id.get(),
            });
        }
        let mut changes = Vec::with_capacity(3);
        for section in [
            SnapshotSection::Identity,
            SnapshotSection::Dump0,
            SnapshotSection::Dump1,
        ] {
            let observed = self.image(section);
            let desired = desired.image(section);
            if observed.frame != desired.frame {
                changes.push(SnapshotSectionChange {
                    section,
                    observed_digest: observed.digest.clone(),
                    desired_digest: desired.digest.clone(),
                    observed_len: observed.frame.len(),
                    desired_len: desired.frame.len(),
                });
            }
        }
        Ok(SnapshotDiffV1 {
            schema_version: SNAPSHOT_DIFF_SCHEMA_VERSION,
            device_id: self.device_id,
            observed_snapshot_digest: self.snapshot_digest.clone(),
            desired_snapshot_digest: desired.snapshot_digest.clone(),
            changes,
        })
    }

    /// Project the reviewed direct actions into an exact desired dump.
    ///
    /// This is intentionally not a general dump mapper. It accepts only the
    /// closed allowlist in [`crate::layout::reviewed_address`]: PEQ on/off,
    /// PEQ band count, and the nine PEQ bands on outputs O1 through O6, plus
    /// the O4/O5/O6 output mutes, the O3/O4 output sources, and the setup
    /// input sum (off or A+B only), plus the typed-write lane's O1-O3 mutes,
    /// O1-O4 gain, delay, crossover, limiter and polarity, and input A-C
    /// gains. Each value must lie inside the reviewed domain of its field.
    /// Every other address fails closed. The identity bytes remain unchanged, both dump trailers keep
    /// their baseline modulo-128 balance, and a fresh snapshot digest is
    /// calculated.
    ///
    /// # Errors
    ///
    /// Rejects empty, duplicate, unmapped, or out-of-range projected actions,
    /// plus any invariant failure while rebuilding the exact snapshot.
    pub fn project_direct_actions(
        &self,
        actions: &[DirectParameterAction],
    ) -> Result<Self, SnapshotProjectionError> {
        if actions.is_empty() {
            return Err(SnapshotProjectionError::EmptyActions);
        }
        let mut addresses = std::collections::BTreeSet::new();
        let mut dump0 = self.dump0.frame.clone();
        let mut dump1 = self.dump1.frame.clone();
        for action in actions {
            if !addresses.insert((action.channel(), action.parameter())) {
                return Err(SnapshotProjectionError::DuplicateAction {
                    channel: action.channel(),
                    parameter: action.parameter(),
                });
            }
            let address = require_reviewed(*action)?;
            require_device_domain(*action, address.field, action.value())?;
            let frame = match address.location.part() {
                DumpPart::Part0 => &mut dump0,
                DumpPart::Part1 => &mut dump1,
            };
            address.location.write(frame, action.value()).map_err(|_| {
                SnapshotProjectionError::ValueTooWide {
                    parameter: action.parameter(),
                    value: action.value(),
                }
            })?;
        }
        preserve_trailer_balance(&self.dump0.frame, &mut dump0);
        // DUMP1 TRAILER: the named-device modulo-128 balance is observed for
        // Dump0 and, since the 2026-10-08 O4 round trips, for Dump1 (byte 909
        // read back exactly). A projected Dump1 keeps its baseline balance; an
        // unchanged payload leaves the trailer byte unchanged. Any future
        // inexact readback still only forces the bound rollback.
        preserve_trailer_balance(&self.dump1.frame, &mut dump1);
        Ok(Self::from_frames(&self.identity.frame, &dump0, &dump1)?)
    }

    /// Extract exact inverse values for a reviewed action address set.
    ///
    /// Returned actions preserve caller order but replace each value with the
    /// value decoded from this immutable snapshot at the transcribed location.
    /// A baseline value outside the documented device domain is evidence
    /// against the transcription and fails closed. This supports rollback
    /// derivation without caller-supplied inverse bytes.
    ///
    /// # Errors
    ///
    /// Rejects empty, duplicate, or unreviewed action addresses and baseline
    /// values outside the reviewed device domain.
    pub fn inverse_actions_for(
        &self,
        actions: &[DirectParameterAction],
    ) -> Result<Vec<DirectParameterAction>, SnapshotProjectionError> {
        if actions.is_empty() {
            return Err(SnapshotProjectionError::EmptyActions);
        }
        let mut addresses = std::collections::BTreeSet::new();
        let mut inverse = Vec::with_capacity(actions.len());
        for action in actions {
            if !addresses.insert((action.channel(), action.parameter())) {
                return Err(SnapshotProjectionError::DuplicateAction {
                    channel: action.channel(),
                    parameter: action.parameter(),
                });
            }
            let address = require_reviewed(*action)?;
            let value = self.read_reviewed(address);
            require_device_domain(*action, address.field, value)?;
            inverse.push(DirectParameterAction::new(
                action.channel(),
                action.parameter(),
                value,
            )?);
        }
        Ok(inverse)
    }

    /// Exact rollback actions for an apply action list.
    ///
    /// The inverse values come from [`Self::inverse_actions_for`]; the order
    /// is reversed so a rollback first restores the PEQ enable and band count
    /// and only then restores band values that are again inactive, and
    /// restores routing sources before the input sum and the mutes.
    ///
    /// # Errors
    ///
    /// Same as [`Self::inverse_actions_for`].
    pub fn rollback_actions_for(
        &self,
        actions: &[DirectParameterAction],
    ) -> Result<Vec<DirectParameterAction>, SnapshotProjectionError> {
        let mut inverse = self.inverse_actions_for(actions)?;
        inverse.reverse();
        Ok(inverse)
    }

    /// [`Self::project_direct_actions`] plus every observed linked-crossover
    /// side effect of `actions` on this snapshot (see
    /// [`Self::linked_predictions`]): the exact desired state of an apply.
    ///
    /// OBSERVED LINK: the named device moved the O3 low-pass frequency to the
    /// O4 high-pass code it was sent (2026-10-20). Only observed directions
    /// shape the desired snapshot; inferred ones are reported by containment
    /// and the planner but never predicted here.
    ///
    /// # Errors
    ///
    /// Same as [`Self::project_direct_actions`], plus
    /// [`SnapshotProjectionError::LinkedCrossoverConflict`].
    pub fn project_linked_actions(
        &self,
        actions: &[DirectParameterAction],
    ) -> Result<Self, SnapshotProjectionError> {
        self.require_no_linked_conflict(actions)?;
        let projected = self.project_direct_actions(actions)?;
        let follows: Vec<(ReviewedAddress, u8, u16)> = self
            .linked_predictions(actions)
            .into_iter()
            .filter(|prediction| prediction.link.evidence == LinkEvidence::Observed)
            .map(|prediction| {
                (
                    prediction.follower,
                    prediction.link.follower.1,
                    prediction.code,
                )
            })
            .collect();
        projected.with_follower_codes(&follows)
    }

    /// Patch follower codes (address, parameter, code) onto this snapshot,
    /// keeping both dump trailers' modulo-128 balance.
    fn with_follower_codes(
        &self,
        follows: &[(ReviewedAddress, u8, u16)],
    ) -> Result<Self, SnapshotProjectionError> {
        if follows.is_empty() {
            return Ok(self.clone());
        }
        let mut dump0 = self.dump0.frame.clone();
        let mut dump1 = self.dump1.frame.clone();
        for &(follower, parameter, code) in follows {
            let frame = match follower.location.part() {
                DumpPart::Part0 => &mut dump0,
                DumpPart::Part1 => &mut dump1,
            };
            follower.location.write(frame, code).map_err(|_| {
                SnapshotProjectionError::ValueTooWide {
                    parameter,
                    value: code,
                }
            })?;
        }
        preserve_trailer_balance(&self.dump0.frame, &mut dump0);
        preserve_trailer_balance(&self.dump1.frame, &mut dump1);
        Ok(Self::from_frames(&self.identity.frame, &dump0, &dump1)?)
    }

    /// Linked-crossover side effects of writing `actions` onto this
    /// snapshot, observed and inferred directions alike.
    ///
    /// A direction is predicted only when an action writes its driver, no
    /// action writes its follower, this snapshot holds the follower at the
    /// driver's code (the only available sign that the pair is linked rather
    /// than FREE), and the written code differs from the follower's. The
    /// follower is then predicted to read exactly the written driver code.
    pub fn linked_predictions(&self, actions: &[DirectParameterAction]) -> Vec<LinkedPrediction> {
        let written = |(channel, parameter): (u8, u8)| {
            actions
                .iter()
                .find(|action| action.channel() == channel && action.parameter() == parameter)
                .map(|action| action.value())
        };
        let mut predictions = Vec::new();
        for link in LINKED_CROSSOVERS {
            let (Some(driver), Some(follower)) = (
                reviewed_address(link.driver.0, link.driver.1),
                reviewed_address(link.follower.0, link.follower.1),
            ) else {
                continue;
            };
            let Some(code) = written(link.driver) else {
                continue;
            };
            if written(link.follower).is_some() {
                continue;
            }
            let before = self.read_reviewed(follower);
            if before != self.read_reviewed(driver) || before == code {
                continue;
            }
            predictions.push(LinkedPrediction {
                link,
                driver,
                follower,
                before,
                code,
            });
        }
        predictions
    }

    /// Refuse an action list that writes both fields of a linked pair at two
    /// different codes while this snapshot shows the pair linked: the device
    /// result for that frame depends on the write order and the unknown
    /// adjust mode.
    ///
    /// Both fields written at one code is a linked change named on both
    /// sides. Its result is the same in linked and FREE mode and in either
    /// order: each write leaves both fields at that code, or leaves the other
    /// field for its own write. Its exact inverse writes both back to the one
    /// baseline code they share.
    fn require_no_linked_conflict(
        &self,
        actions: &[DirectParameterAction],
    ) -> Result<(), SnapshotProjectionError> {
        let written = |(channel, parameter): (u8, u8)| {
            actions
                .iter()
                .find(|action| action.channel() == channel && action.parameter() == parameter)
                .map(|action| action.value())
        };
        for link in LINKED_CROSSOVERS {
            let (Some(driver), Some(follower)) = (
                reviewed_address(link.driver.0, link.driver.1),
                reviewed_address(link.follower.0, link.follower.1),
            ) else {
                continue;
            };
            if let (Some(driver_code), Some(follower_code)) =
                (written(link.driver), written(link.follower))
                && driver_code != follower_code
                && self.read_reviewed(driver) == self.read_reviewed(follower)
            {
                return Err(SnapshotProjectionError::LinkedCrossoverConflict {
                    driver_channel: link.driver.0,
                    driver_parameter: link.driver.1,
                    follower_channel: link.follower.0,
                    follower_parameter: link.follower.1,
                });
            }
        }
        Ok(())
    }

    /// Decode one reviewed address from this snapshot without domain checks.
    pub fn read_reviewed(&self, address: ReviewedAddress) -> u16 {
        let frame = match address.location.part() {
            DumpPart::Part0 => &self.dump0.frame,
            DumpPart::Part1 => &self.dump1.frame,
        };
        address.location.read(frame)
    }

    fn image(&self, section: SnapshotSection) -> &SnapshotImage {
        match section {
            SnapshotSection::Identity => &self.identity,
            SnapshotSection::Dump0 => &self.dump0,
            SnapshotSection::Dump1 => &self.dump1,
        }
    }
}

fn require_reviewed(
    action: DirectParameterAction,
) -> Result<ReviewedAddress, SnapshotProjectionError> {
    reviewed_address(action.channel(), action.parameter()).ok_or(
        SnapshotProjectionError::UnmappedAction {
            channel: action.channel(),
            parameter: action.parameter(),
        },
    )
}

fn require_device_domain(
    action: DirectParameterAction,
    field: OutputField,
    value: u16,
) -> Result<(), SnapshotProjectionError> {
    if field.admits(value) {
        Ok(())
    } else if field == OutputField::InputSum {
        Err(SnapshotProjectionError::ValueNotAdmitted {
            channel: action.channel(),
            parameter: action.parameter(),
            value,
        })
    } else if field.is_switch() {
        Err(SnapshotProjectionError::ValueNotOnOff {
            parameter: action.parameter(),
            value,
        })
    } else {
        Err(SnapshotProjectionError::ValueOutOfRange {
            channel: action.channel(),
            parameter: action.parameter(),
            value,
            maximum: field.device_max(),
        })
    }
}

fn preserve_trailer_balance(before: &[u8], after: &mut [u8]) {
    // Named firmware 1.17 evidence and the independent pinned `domenut`
    // `97cdcca` Dump0 establish that the packed payload plus its penultimate
    // trailer preserves one modulo-128 balance across direct edits. Preserve
    // the baseline's own balance rather than assigning meaning to opaque data.
    // Dump1 reuses the rule as the documented hypothesis above.
    let trailer = after.len() - 2;
    let baseline_balance = seven_bit_sum(&before[PACKED_PAYLOAD_START..=trailer]);
    let projected_payload = seven_bit_sum(&after[PACKED_PAYLOAD_START..trailer]);
    after[trailer] = baseline_balance.wrapping_sub(projected_payload) & 0x7f;
}

fn seven_bit_sum(bytes: &[u8]) -> u8 {
    bytes
        .iter()
        .fold(0_u8, |sum, byte| sum.wrapping_add(*byte) & 0x7f)
}

impl fmt::Debug for SnapshotV1 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SnapshotV1")
            .field("schema_version", &self.schema_version)
            .field("device_id", &self.device_id)
            .field("identity", &self.identity)
            .field("dump0", &self.dump0)
            .field("dump1", &self.dump1)
            .field("snapshot_digest", &self.snapshot_digest)
            .finish()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotWire {
    schema_version: u16,
    device_id: DeviceId,
    identity: SnapshotImageWire,
    dump0: SnapshotImageWire,
    dump1: SnapshotImageWire,
    snapshot_digest: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapshotImageWire {
    section: SnapshotSectionWire,
    frame: Vec<u8>,
    digest: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SnapshotSectionWire {
    Identity,
    Dump0,
    Dump1,
}

impl From<SnapshotSectionWire> for SnapshotSection {
    fn from(value: SnapshotSectionWire) -> Self {
        match value {
            SnapshotSectionWire::Identity => Self::Identity,
            SnapshotSectionWire::Dump0 => Self::Dump0,
            SnapshotSectionWire::Dump1 => Self::Dump1,
        }
    }
}

fn validate_wire_image(
    image: &SnapshotImageWire,
    expected: SnapshotSection,
) -> Result<(), SnapshotError> {
    let actual = SnapshotSection::from(image.section);
    if actual == expected {
        Ok(())
    } else {
        Err(SnapshotError::WrongSerializedSection { expected, actual })
    }
}

fn validate_dump(
    frame: &[u8],
    expected_device: DeviceId,
    expected_part: DumpPart,
) -> Result<(), SnapshotError> {
    let expected_len = match expected_part {
        DumpPart::Part0 => DUMP0_RESPONSE_LEN,
        DumpPart::Part1 => DUMP1_RESPONSE_LEN,
    };
    if frame.len() != expected_len {
        return Err(SnapshotError::InvalidDumpLength {
            part: expected_part,
            expected: expected_len,
            actual: frame.len(),
        });
    }
    match decode(parse_frame(frame)?)? {
        DecodedMessage::DumpResponse { device, part, .. } => {
            if device != expected_device {
                return Err(SnapshotError::DeviceMismatch {
                    section: match expected_part {
                        DumpPart::Part0 => SnapshotSection::Dump0,
                        DumpPart::Part1 => SnapshotSection::Dump1,
                    },
                    expected: expected_device.get(),
                    actual: device.get(),
                });
            }
            if part != expected_part {
                return Err(SnapshotError::WrongDumpPart {
                    expected: expected_part,
                    actual: part,
                });
            }
            Ok(())
        }
        other => Err(SnapshotError::UnexpectedMessage {
            section: match expected_part {
                DumpPart::Part0 => SnapshotSection::Dump0,
                DumpPart::Part1 => SnapshotSection::Dump1,
            },
            kind: message_kind(&other),
        }),
    }
}

const fn message_kind(message: &DecodedMessage) -> &'static str {
    match message {
        DecodedMessage::SearchResponse(_) => "search_response",
        DecodedMessage::PingResponse { .. } => "ping_response",
        DecodedMessage::DumpResponse { .. } => "dump_response",
        DecodedMessage::DirectParameters { .. } => "direct_parameters",
        DecodedMessage::Unknown(_) => "unknown",
    }
}

fn digest_bytes(bytes: &[u8]) -> String {
    digest_hasher(Sha256::digest(bytes))
}

fn snapshot_digest(device: DeviceId, images: [&SnapshotImage; 3]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SNAPSHOT_DOMAIN);
    hasher.update(SNAPSHOT_SCHEMA_VERSION.to_be_bytes());
    hasher.update([device.get()]);
    for image in images {
        hasher.update([image.section.tag()]);
        let length = u32::try_from(image.frame.len()).expect("protocol frame length fits u32");
        hasher.update(length.to_be_bytes());
        hasher.update(&image.frame);
    }
    digest_hasher(hasher.finalize())
}

fn digest_hasher(bytes: impl AsRef<[u8]>) -> String {
    let bytes = bytes.as_ref();
    let mut digest = String::with_capacity(DIGEST_PREFIX.len() + bytes.len() * 2);
    digest.push_str(DIGEST_PREFIX);
    for byte in bytes {
        write!(&mut digest, "{byte:02x}").expect("writing to String cannot fail");
    }
    digest
}

fn require_digest(field: &'static str, expected: &str, actual: &str) -> Result<(), SnapshotError> {
    if expected == actual {
        Ok(())
    } else {
        Err(SnapshotError::DigestMismatch {
            field,
            expected: expected.to_owned(),
            actual: actual.to_owned(),
        })
    }
}

/// Snapshot construction and strict decoding failures.
#[derive(Debug, Error)]
pub enum SnapshotError {
    /// A frame failed bounded protocol validation.
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    /// JSON was malformed or outside the strict schema.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// Serialized raw snapshot exceeded its bounded carrier limit.
    #[error("snapshot JSON has {0} bytes; maximum is 65536")]
    JsonTooLarge(usize),
    /// Serialized snapshot schema is not supported.
    #[error("unsupported snapshot schema version {0}")]
    UnsupportedSchema(u16),
    /// A dump response or serialized identity belonged to another device.
    #[error("{section:?} device mismatch: expected {expected}, found {actual}")]
    DeviceMismatch {
        /// Component in which the mismatch occurred.
        section: SnapshotSection,
        /// Bound address.
        expected: u8,
        /// Observed address.
        actual: u8,
    },
    /// A dump response declared the other segment.
    #[error("wrong dump part: expected {expected:?}, found {actual:?}")]
    WrongDumpPart {
        /// Required segment.
        expected: DumpPart,
        /// Received segment.
        actual: DumpPart,
    },
    /// Complete dump segments have fixed part-specific frame lengths.
    #[error("{part:?} dump has {actual} bytes; expected exactly {expected}")]
    InvalidDumpLength {
        /// Expected dump part.
        part: DumpPart,
        /// Exact required total frame length.
        expected: usize,
        /// Received total frame length.
        actual: usize,
    },
    /// A section contained a valid but wrong message class.
    #[error("unexpected {kind} in {section:?} snapshot section")]
    UnexpectedMessage {
        /// Expected section.
        section: SnapshotSection,
        /// Conservative decoded class.
        kind: &'static str,
    },
    /// Serialized section label did not match its fixed position.
    #[error("wrong serialized section: expected {expected:?}, found {actual:?}")]
    WrongSerializedSection {
        /// Required section label.
        expected: SnapshotSection,
        /// Supplied section label.
        actual: SnapshotSection,
    },
    /// A read-only meter reply failed exact typed validation.
    #[error(transparent)]
    Meter(#[from] crate::meter::MeterError),
    /// Serialized digest did not match recomputed exact bytes.
    #[error("{field} digest mismatch: expected {expected}, found {actual}")]
    DigestMismatch {
        /// Digest-bearing field.
        field: &'static str,
        /// Recomputed digest.
        expected: String,
        /// Serialized digest.
        actual: String,
    },
}

/// One deterministic desired-versus-observed section change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotSectionChange {
    section: SnapshotSection,
    observed_digest: String,
    desired_digest: String,
    observed_len: usize,
    desired_len: usize,
}

impl SnapshotSectionChange {
    /// Changed section.
    pub const fn section(&self) -> SnapshotSection {
        self.section
    }

    /// Digest of the observed raw frame.
    pub fn observed_digest(&self) -> &str {
        &self.observed_digest
    }

    /// Digest of the desired raw frame.
    pub fn desired_digest(&self) -> &str {
        &self.desired_digest
    }

    /// Observed frame length.
    pub const fn observed_len(&self) -> usize {
        self.observed_len
    }

    /// Desired frame length.
    pub const fn desired_len(&self) -> usize {
        self.desired_len
    }
}

/// Typed, ordered, deterministic desired-versus-observed snapshot diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotDiffV1 {
    schema_version: u16,
    device_id: DeviceId,
    observed_snapshot_digest: String,
    desired_snapshot_digest: String,
    changes: Vec<SnapshotSectionChange>,
}

impl SnapshotDiffV1 {
    /// Whether observed and desired are byte-for-byte identical.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Ordered section changes: identity, Dump0, then Dump1.
    pub fn changes(&self) -> &[SnapshotSectionChange] {
        &self.changes
    }

    /// Observed complete snapshot digest.
    pub fn observed_snapshot_digest(&self) -> &str {
        &self.observed_snapshot_digest
    }

    /// Desired complete snapshot digest.
    pub fn desired_snapshot_digest(&self) -> &str {
        &self.desired_snapshot_digest
    }
}

/// Snapshot diff binding failures.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SnapshotDiffError {
    /// Desired state was captured from a different device address.
    #[error("snapshot device mismatch: observed {observed}, desired {desired}")]
    DeviceMismatch { observed: u8, desired: u8 },
}

/// Fail-closed errors from the reviewed dump projection.
#[derive(Debug, Error)]
pub enum SnapshotProjectionError {
    /// Projection requires at least one explicit action.
    #[error("snapshot projection action set cannot be empty")]
    EmptyActions,
    /// Address is outside the closed reviewed allowlist.
    #[error("unmapped snapshot action channel {channel}, parameter {parameter:#04x}")]
    UnmappedAction { channel: u8, parameter: u8 },
    /// One opaque address cannot be projected twice.
    #[error("duplicate snapshot action channel {channel}, parameter {parameter:#04x}")]
    DuplicateAction { channel: u8, parameter: u8 },
    /// A low-only field cannot represent a high-bit value.
    #[error("parameter {parameter:#04x} cannot project value {value} into a seven-bit field")]
    ValueTooWide { parameter: u8, value: u16 },
    /// A reviewed on/off field carries only zero or one.
    #[error("parameter {parameter:#04x} reviewed on/off field cannot carry value {value}")]
    ValueNotOnOff { parameter: u8, value: u16 },
    /// A reviewed field value lies outside its documented device domain.
    #[error(
        "channel {channel} parameter {parameter:#04x} value {value} exceeds device maximum {maximum}"
    )]
    ValueOutOfRange {
        channel: u8,
        parameter: u8,
        value: u16,
        maximum: u16,
    },
    /// The input sum admits only off (0) and A+B (4).
    #[error("channel {channel} parameter {parameter:#04x} value {value} is not admitted")]
    ValueNotAdmitted {
        channel: u8,
        parameter: u8,
        value: u16,
    },
    /// One action list writes both fields of a pair the baseline shows
    /// linked, at two different codes.
    #[error(
        "channel {driver_channel} parameter {driver_parameter:#04x} and channel {follower_channel} parameter {follower_parameter:#04x} are a linked crossover pair; write both at one corner"
    )]
    LinkedCrossoverConflict {
        driver_channel: u8,
        driver_parameter: u8,
        follower_channel: u8,
        follower_parameter: u8,
    },
    /// A reconstructed typed inverse could not be represented.
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    /// Reconstructed snapshot failed exact validation.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
}

/// One predicted linked-crossover side effect; see
/// [`SnapshotV1::linked_predictions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkedPrediction {
    /// Modelled direction.
    pub link: LinkedCrossover,
    /// Reviewed driver address the plan writes.
    pub driver: ReviewedAddress,
    /// Reviewed follower address the device is predicted to move.
    pub follower: ReviewedAddress,
    /// Follower code before the write.
    pub before: u16,
    /// Written driver code; the follower is predicted to read it.
    pub code: u16,
}

/// One frame byte that changed outside an apply plan's projected offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ByteChangeV1 {
    /// Snapshot component holding the byte.
    pub section: SnapshotSection,
    /// Frame offset, header included.
    pub offset: usize,
    /// Baseline byte.
    pub before: u8,
    /// Readback byte.
    pub after: u8,
}

/// A readback change classified as a linked-crossover side effect: the
/// follower field moved to exactly the code the plan wrote to its driver, and
/// the readback driver holds that code too. Only an observed direction is
/// expected and contained; an inferred one is reported and stays uncontained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LinkedChangeV1 {
    /// Always `linked`.
    pub classification: &'static str,
    /// `observed` or `inferred_unverified`.
    pub evidence: &'static str,
    /// Output whose written field drives the link.
    pub driver_output: u8,
    /// Driver field label.
    pub driver_field: String,
    /// Output whose field moved.
    pub follower_output: u8,
    /// Follower field label.
    pub follower_field: String,
    /// Follower code in the baseline.
    pub before_code: u16,
    /// Follower code in the readback, equal to the written driver code.
    pub code: u16,
    /// Changed bytes of the follower field; only the field's own bits of a
    /// shared carrier byte count.
    pub changes: Vec<ByteChangeV1>,
    /// Whether these bits count as contained: true only for an observed
    /// direction. An inferred move stays in `uncontained_changes` too.
    pub contained: bool,
}

/// One unplanned frame byte the device itself may move during a typed write,
/// with its exact before and after values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllowedDeviceMove {
    /// Stable rule label, reported in [`DeviceMoveV1::rule`].
    pub rule: &'static str,
    /// Dump holding the byte.
    pub section: SnapshotSection,
    /// Frame offset, header included.
    pub offset: usize,
    /// 7-of-8 carrier byte and bit that hold the high bit of `offset`. The
    /// bit must be clear in both the expected snapshot and the readback, so
    /// the logical value is exactly `before` and then exactly `after`.
    pub carrier: (usize, u8),
    /// The only value the byte may hold before the move.
    pub before: u8,
    /// The only value the device may leave in it.
    pub after: u8,
}

/// The closed set of allowed device moves.
///
/// Dump0 frame byte 101 is an unmapped status byte in the `XCUR` setup
/// header. On 2026-10-20 the device set it from 0 to 1 during a typed write.
/// Legalab ruling 69 (Linear TIN-5385 comment `50be9d3b`, "Yes, value 1
/// only") lets the device make that one move. Any other value, the reverse
/// move, its high bit in carrier byte 108 set or moved, and a move that
/// breaks the Dump0 modulo-128 trailer balance stay refused. The carrier
/// follows the 7-of-8 rule in [`crate::layout`]: offset 101 is payload 88,
/// so its carrier is `13 + 88 + 7 = 108`, bit `88 % 8 = 0`.
pub const ALLOWED_DEVICE_MOVES: [AllowedDeviceMove; 1] = [AllowedDeviceMove {
    rule: "dump0_101_set_by_device",
    section: SnapshotSection::Dump0,
    offset: 101,
    carrier: (108, 0),
    before: 0,
    after: 1,
}];

/// Rule label of the plan-bound O1/O2 limiter link partner move; see
/// [`ApplyPlanV1::limiter_link_moves`]. Legalab ruling 105, and ruling 108 in
/// Linear TIN-5385 comment `15475103`, ask for the limiter to come off by
/// software.
pub const LIMITER_LINK_RULE: &str = "o1_o2_limiter_link_untested";

/// One allowed device move seen in a readback; see [`ALLOWED_DEVICE_MOVES`].
///
/// The dump trailer moved with it so the dump kept its modulo-128 balance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceMoveV1 {
    /// Always `device`.
    pub classification: &'static str,
    /// [`AllowedDeviceMove::rule`].
    pub rule: &'static str,
    /// Dump holding the byte.
    pub section: SnapshotSection,
    /// Frame offset, header included.
    pub offset: usize,
    /// Expected byte.
    pub before: u8,
    /// Readback byte.
    pub after: u8,
}

impl SnapshotV1 {
    /// This readback with every allowed device move against `expected` put
    /// back, and the moves found.
    ///
    /// A move counts only when `expected` holds the rule's `before` value,
    /// this readback holds its `after` value, the rule's carrier bit is clear
    /// in both, and this readback keeps the dump's modulo-128 trailer
    /// balance of `expected`. Putting it back
    /// restores the byte and moves the trailer by the same amount, so the
    /// balance holds. Every other byte is left as read.
    ///
    /// `extra` holds plan-bound rules, such as the O1/O2 limiter link
    /// partner (see [`ApplyPlanV1::limiter_link_moves`]), checked the same
    /// way after the fixed [`ALLOWED_DEVICE_MOVES`].
    fn without_device_moves(
        &self,
        expected: &Self,
        extra: &[AllowedDeviceMove],
    ) -> (Self, Vec<DeviceMoveV1>) {
        let mut dump0 = self.dump0.frame.clone();
        let mut dump1 = self.dump1.frame.clone();
        let mut moves = Vec::new();
        for rule in ALLOWED_DEVICE_MOVES.iter().chain(extra).copied() {
            let (frame, wanted) = match rule.section {
                SnapshotSection::Dump0 => (&mut dump0, &expected.dump0.frame),
                SnapshotSection::Dump1 => (&mut dump1, &expected.dump1.frame),
                SnapshotSection::Identity => continue,
            };
            let trailer = frame.len() - 2;
            let balance = |bytes: &[u8]| seven_bit_sum(&bytes[PACKED_PAYLOAD_START..=trailer]);
            let (carrier, bit) = rule.carrier;
            let high_bit = 1u8 << bit;
            if wanted[rule.offset] != rule.before
                || frame[rule.offset] != rule.after
                || wanted[carrier] & high_bit != 0
                || frame[carrier] & high_bit != 0
                || balance(frame.as_slice()) != balance(wanted.as_slice())
            {
                continue;
            }
            frame[rule.offset] = rule.before;
            frame[trailer] = frame[trailer]
                .wrapping_add(rule.after)
                .wrapping_sub(rule.before)
                & 0x7f;
            moves.push(DeviceMoveV1 {
                classification: "device",
                rule: rule.rule,
                section: rule.section,
                offset: rule.offset,
                before: rule.before,
                after: rule.after,
            });
        }
        if moves.is_empty() {
            return (self.clone(), moves);
        }
        match Self::from_frames(&self.identity.frame, &dump0, &dump1) {
            Ok(restored) => (restored, moves),
            // The frames differ from valid frames in two payload bytes only,
            // so this cannot fail. If it did, nothing is excused.
            Err(_) => (self.clone(), Vec::new()),
        }
    }
}

/// Closed, bounded apply plan bound to exact observed and desired snapshots.
///
/// Actions are explicit opaque wire-level tuples, not inferred semantic
/// mappings. The only outbound representation is [`DirectParameterCommand`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyPlanV1 {
    schema_version: u16,
    device_id: DeviceId,
    baseline: SnapshotV1,
    desired: SnapshotV1,
    baseline_snapshot_digest: String,
    desired_snapshot_digest: String,
    command: Option<DirectParameterCommand>,
    plan_digest: String,
}

impl ApplyPlanV1 {
    /// Bind explicit typed actions to exact baseline and desired snapshots.
    ///
    /// This function does not infer action semantics from opaque dump bytes.
    /// The caller must supply actions from a separately evidenced semantic
    /// mapping. Empty actions are accepted only for exact snapshot equality.
    ///
    /// A plan may never make a PEQ band active (bands 1 through the band
    /// count while PEQ is on) when that band holds a boost (gain code above
    /// 150) and was inactive in the baseline: turning PEQ on or raising the
    /// band count would otherwise apply a stored boost without writing one.
    /// Nor may it move or reshape an active operator boost by writing that
    /// band's other fields. Both rules hold after every ordered action, not
    /// only for the final desired state, because the device passes through
    /// each prefix of the frame. No caller policy (including
    /// `--allow-enable-operator-bands`) relaxes this, because every v1/v2
    /// diff and every durable apply carrier is bound here.
    ///
    /// Level gains (output gain on O1-O4 and the input A-C gains) may fall
    /// freely and rise freely toward unity (0 dB). Above unity they may rise
    /// by at most 30 codes (+3 dB) per plan: an output gain never past code
    /// 180 (+3 dB) and an input gain never past unity. A limiter threshold
    /// may rise by at most 30 codes. A limiter switch may go on or off. These hold for the
    /// apply direction only: a rollback restores the verified baseline. Any
    /// typed-write-lane action also requires O5 and O6 to read muted.
    ///
    /// No action on any lane may write an O5/O6 mute value other than 1, and
    /// the same holds for every rollback carrier (see
    /// [`ApplyPlanError::ReservedUnmute`]), so O5 and O6 are never unmuted.
    ///
    /// # Errors
    ///
    /// Rejects another device, identity changes, missing or surplus actions,
    /// any invalid direct-parameter command, any O5/O6 unmute, any boost
    /// write, and any ordered step that newly activates a stored boost or
    /// changes an active one.
    pub fn new(
        baseline: &SnapshotV1,
        desired: &SnapshotV1,
        actions: Vec<DirectParameterAction>,
    ) -> Result<Self, ApplyPlanError> {
        let diff = baseline.diff(desired)?;
        if diff
            .changes
            .iter()
            .any(|change| change.section == SnapshotSection::Identity)
        {
            return Err(ApplyPlanError::IdentityChangeUnappliable);
        }
        let command = if diff.is_empty() {
            if actions.is_empty() {
                None
            } else {
                return Err(ApplyPlanError::ActionsWithoutChanges(actions.len()));
            }
        } else if actions.is_empty() {
            return Err(ApplyPlanError::MissingActions(
                diff.changes.iter().map(|change| change.section).collect(),
            ));
        } else {
            let command = DirectParameterCommand::new(diff.device_id, actions)?;
            require_reserved_stay_muted(command.actions())?;
            require_device_band_count(command.actions())?;
            require_cut_only(command.actions())?;
            require_protective_levels(baseline, command.actions())?;
            require_typed_lane_reserve(baseline, command.actions())?;
            require_routing_order(command.actions())?;
            let projected = baseline.project_linked_actions(command.actions())?;
            require_no_stored_boost_activation(baseline, command.actions())?;
            if projected != *desired {
                return Err(ApplyPlanError::DesiredProjectionMismatch {
                    projected: projected.digest().to_owned(),
                    desired: desired.digest().to_owned(),
                });
            }
            Some(command)
        };
        let plan_digest = plan_digest(
            APPLY_PLAN_DOMAIN,
            diff.device_id,
            &diff.observed_snapshot_digest,
            &diff.desired_snapshot_digest,
            command.as_ref(),
        );
        Ok(Self {
            schema_version: APPLY_PLAN_SCHEMA_VERSION,
            device_id: diff.device_id,
            baseline: baseline.clone(),
            desired: desired.clone(),
            baseline_snapshot_digest: diff.observed_snapshot_digest.clone(),
            desired_snapshot_digest: diff.desired_snapshot_digest.clone(),
            command,
            plan_digest,
        })
    }

    /// Bound device address.
    pub const fn device(&self) -> DeviceId {
        self.device_id
    }

    /// Complete immutable baseline carried by the plan.
    pub const fn baseline(&self) -> &SnapshotV1 {
        &self.baseline
    }

    /// Complete exact desired readback carried by the plan.
    pub const fn desired(&self) -> &SnapshotV1 {
        &self.desired
    }

    /// Exact baseline digest against which the plan was produced.
    pub fn baseline_snapshot_digest(&self) -> &str {
        &self.baseline_snapshot_digest
    }

    /// Exact desired readback digest.
    pub fn desired_snapshot_digest(&self) -> &str {
        &self.desired_snapshot_digest
    }

    /// Exact checked direct command, or `None` for equality/no-op.
    pub const fn command(&self) -> Option<&DirectParameterCommand> {
        self.command.as_ref()
    }

    /// Number of typed mutation actions.
    pub fn action_count(&self) -> usize {
        self.command
            .as_ref()
            .map_or(0, |command| command.actions().len())
    }

    /// Canonical digest binding snapshots and ordered typed actions.
    pub fn digest(&self) -> &str {
        &self.plan_digest
    }

    /// Every frame bit this plan may change on the device, by byte.
    ///
    /// Each projected location owns its whole low and high bytes but only its
    /// own bit of the shared 7-of-8 carrier byte; the other carrier bits hold
    /// bit seven of neighbouring packed bytes the plan never writes. The
    /// trailer byte of each dump part a projected location lies in may change
    /// wholly. Identity bytes are never included. A no-op plan may change
    /// nothing.
    pub fn projected_masks(&self) -> std::collections::BTreeMap<(SnapshotSection, usize), u8> {
        let mut masks = std::collections::BTreeMap::new();
        let Some(command) = &self.command else {
            return masks;
        };
        let mut allow = |key: (SnapshotSection, usize), mask: u8| {
            *masks.entry(key).or_insert(0) |= mask;
        };
        for action in command.actions() {
            // Every bound action passed the reviewed projection in `new`.
            let Some(address) = reviewed_address(action.channel(), action.parameter()) else {
                continue;
            };
            let location = address.location;
            let section = match location.part() {
                DumpPart::Part0 => SnapshotSection::Dump0,
                DumpPart::Part1 => SnapshotSection::Dump1,
            };
            allow((section, location.low_offset()), 0xff);
            if let Some((carrier, bit)) = location.carrier() {
                allow((section, carrier), 1 << bit);
            }
            if let Some(high) = location.high_offset() {
                allow((section, high), 0xff);
            }
            allow((section, self.baseline.frame(section).len() - 2), 0xff);
        }
        masks
    }

    /// Every frame byte this plan may change at least one bit of; see
    /// [`Self::projected_masks`] for which bits.
    pub fn projected_offsets(&self) -> std::collections::BTreeSet<(SnapshotSection, usize)> {
        self.projected_masks().into_keys().collect()
    }

    /// Bytes that differ between the bound baseline and a complete readback
    /// in any bit outside [`Self::projected_masks`].
    ///
    /// An empty result means every observed change stayed inside the plan's
    /// projected bits and the touched dump trailers; a flipped carrier bit
    /// that belongs to a neighbouring packed byte is uncontained even though
    /// the plan shares its carrier byte. It does not mean the readback equals
    /// the desired state; that is exact readback verification's job.
    ///
    /// # Errors
    ///
    /// Rejects a readback from another device.
    ///
    /// Bits of a matched observed [`Self::linked_changes`] follower field are
    /// not uncontained; any other bit of those bytes, a follower that moved to
    /// any other code, and every inferred-direction move still are.
    ///
    /// In a typed write (see [`Self::admits_device_moves`]) an allowed
    /// device move, listed by [`Self::device_moves`], is put back before the
    /// comparison, so neither its byte nor its trailer step is uncontained.
    pub fn uncontained_changes(
        &self,
        readback: &SnapshotV1,
    ) -> Result<Vec<ByteChangeV1>, SnapshotDiffError> {
        self.require_readback_device(readback)?;
        let normalized;
        let readback = if self.admits_device_moves() {
            normalized = readback
                .without_device_moves(&self.baseline, &self.limiter_link_moves())
                .0;
            &normalized
        } else {
            readback
        };
        let mut allowed = self.projected_masks();
        for (change, masks) in self.matched_linked_changes(readback) {
            // An inferred direction is reported but never contained.
            if !change.contained {
                continue;
            }
            for (key, mask) in masks {
                *allowed.entry(key).or_insert(0) |= mask;
            }
        }
        let mut changes = Vec::new();
        for section in [
            SnapshotSection::Identity,
            SnapshotSection::Dump0,
            SnapshotSection::Dump1,
        ] {
            let before = self.baseline.frame(section);
            let after = readback.frame(section);
            for (offset, (&before, &after)) in before.iter().zip(after).enumerate() {
                let mask = allowed.get(&(section, offset)).copied().unwrap_or(0);
                if (before ^ after) & !mask != 0 {
                    changes.push(ByteChangeV1 {
                        section,
                        offset,
                        before,
                        after,
                    });
                }
            }
        }
        Ok(changes)
    }

    /// Readback changes classified as expected linked-crossover side effects
    /// of this plan (see [`SnapshotV1::linked_predictions`]).
    ///
    /// # Errors
    ///
    /// Rejects a readback from another device.
    pub fn linked_changes(
        &self,
        readback: &SnapshotV1,
    ) -> Result<Vec<LinkedChangeV1>, SnapshotDiffError> {
        self.require_readback_device(readback)?;
        Ok(self
            .matched_linked_changes(readback)
            .into_iter()
            .map(|(change, _)| change)
            .collect())
    }

    /// Whether [`ALLOWED_DEVICE_MOVES`] apply to this plan: true only for a
    /// typed write, a plan with at least one typed-write-lane address (see
    /// [`ReviewedAddress::is_typed_lane`]). PEQ, O4 mute and routing plans
    /// keep exact equality.
    pub fn admits_device_moves(&self) -> bool {
        self.command.as_ref().is_some_and(|command| {
            command.actions().iter().any(|action| {
                reviewed_address(action.channel(), action.parameter())
                    .is_some_and(ReviewedAddress::is_typed_lane)
            })
        })
    }

    /// Allowed device moves a readback shows against the bound baseline;
    /// empty unless [`Self::admits_device_moves`].
    ///
    /// # Errors
    ///
    /// Rejects a readback from another device.
    pub fn device_moves(
        &self,
        readback: &SnapshotV1,
    ) -> Result<Vec<DeviceMoveV1>, SnapshotDiffError> {
        self.require_readback_device(readback)?;
        if !self.admits_device_moves() {
            return Ok(Vec::new());
        }
        Ok(readback
            .without_device_moves(&self.baseline, &self.limiter_link_moves())
            .1)
    }

    /// Allowed device moves a rollback readback shows against the bound
    /// baseline: the fixed [`ALLOWED_DEVICE_MOVES`] only. A limiter link
    /// partner left at the applied value is not a clean rollback.
    ///
    /// # Errors
    ///
    /// Rejects a readback from another device.
    pub fn rollback_device_moves(
        &self,
        readback: &SnapshotV1,
    ) -> Result<Vec<DeviceMoveV1>, SnapshotDiffError> {
        self.require_readback_device(readback)?;
        if !self.admits_device_moves() {
            return Ok(Vec::new());
        }
        Ok(readback.without_device_moves(&self.baseline, &[]).1)
    }

    /// Plan-bound device moves for the O1/O2 limiter switch pair
    /// ([`LINKED_LIMITER_OUTPUTS`]).
    ///
    /// Whether the device links the O1 and O2 limiter switches is untested.
    /// When this plan writes one switch of the pair and not the other, and
    /// the baseline holds both switches at the same value, the partner may
    /// read either its baseline value or the written value. The second is
    /// an allowed move named [`LIMITER_LINK_RULE`], so it is contained and
    /// listed under `device_moves`. It applies to the apply readback only.
    /// The partner byte's carrier bit must be clear in both snapshots, as
    /// for Dump0 101.
    pub fn limiter_link_moves(&self) -> Vec<AllowedDeviceMove> {
        let Some(command) = &self.command else {
            return Vec::new();
        };
        let switch =
            |output: u8| reviewed_address(output_channel(output), LIMITER_ENABLED_PARAMETER);
        let written = |output: u8| {
            command
                .actions()
                .iter()
                .find(|action| {
                    action.channel() == output_channel(output)
                        && action.parameter() == LIMITER_ENABLED_PARAMETER
                })
                .map(|action| action.value())
        };
        let (first, second) = LINKED_LIMITER_OUTPUTS;
        let mut moves = Vec::new();
        for (driver, partner) in [(first, second), (second, first)] {
            let (Some(code), None) = (written(driver), written(partner)) else {
                continue;
            };
            let (Some(driver_address), Some(partner_address)) = (switch(driver), switch(partner))
            else {
                continue;
            };
            let before = self.baseline.read_reviewed(partner_address);
            if before != self.baseline.read_reviewed(driver_address) || before == code {
                continue;
            }
            let location = partner_address.location;
            let (Some(carrier), Ok(before), Ok(after)) = (
                packing_carrier(location.low_offset()),
                u8::try_from(before),
                u8::try_from(code),
            ) else {
                continue;
            };
            moves.push(AllowedDeviceMove {
                rule: LIMITER_LINK_RULE,
                section: match location.part() {
                    DumpPart::Part0 => SnapshotSection::Dump0,
                    DumpPart::Part1 => SnapshotSection::Dump1,
                },
                offset: location.low_offset(),
                carrier,
                before,
                after,
            });
        }
        moves
    }

    /// Compare a complete post-apply readback to the desired snapshot, the
    /// check [`ApplyTransactionV1::verify_apply_readback`] runs.
    ///
    /// # Errors
    ///
    /// Rejects a readback from another device.
    pub fn verify_readback(
        &self,
        readback: &SnapshotV1,
    ) -> Result<ReadbackVerificationV1, SnapshotDiffError> {
        ReadbackVerificationV1::compare(
            &self.desired,
            readback,
            self.admits_device_moves(),
            &self.limiter_link_moves(),
        )
    }

    fn require_readback_device(&self, readback: &SnapshotV1) -> Result<(), SnapshotDiffError> {
        if readback.device() == self.device_id {
            Ok(())
        } else {
            Err(SnapshotDiffError::DeviceMismatch {
                observed: self.device_id.get(),
                desired: readback.device().get(),
            })
        }
    }

    #[allow(clippy::type_complexity)]
    fn matched_linked_changes(
        &self,
        readback: &SnapshotV1,
    ) -> Vec<(LinkedChangeV1, Vec<((SnapshotSection, usize), u8)>)> {
        let Some(command) = &self.command else {
            return Vec::new();
        };
        let mut matched = Vec::new();
        for prediction in self.baseline.linked_predictions(command.actions()) {
            let location = prediction.follower.location;
            if readback.read_reviewed(prediction.follower) != prediction.code
                || readback.read_reviewed(prediction.driver) != prediction.code
            {
                continue;
            }
            let section = match location.part() {
                DumpPart::Part0 => SnapshotSection::Dump0,
                DumpPart::Part1 => SnapshotSection::Dump1,
            };
            let mut masks = vec![(location.low_offset(), 0xff_u8)];
            if let Some((carrier, bit)) = location.carrier() {
                masks.push((carrier, 1 << bit));
            }
            if let Some(high) = location.high_offset() {
                masks.push((high, 0xff));
            }
            let before = self.baseline.frame(section);
            let after = readback.frame(section);
            let changes: Vec<ByteChangeV1> = masks
                .iter()
                .filter(|(offset, mask)| (before[*offset] ^ after[*offset]) & mask != 0)
                .map(|(offset, _)| ByteChangeV1 {
                    section,
                    offset: *offset,
                    before: before[*offset],
                    after: after[*offset],
                })
                .collect();
            if changes.is_empty() {
                continue;
            }
            matched.push((
                LinkedChangeV1 {
                    classification: "linked",
                    evidence: prediction.link.evidence.label(),
                    driver_output: prediction.driver.output,
                    driver_field: prediction.driver.field.label(),
                    follower_output: prediction.follower.output,
                    follower_field: prediction.follower.field.label(),
                    before_code: prediction.before,
                    code: prediction.code,
                    changes,
                    contained: prediction.link.evidence == LinkEvidence::Observed,
                },
                masks
                    .into_iter()
                    .map(|(offset, mask)| ((section, offset), mask))
                    .collect(),
            ));
        }
        matched
    }

    /// Serialize the strict durable apply carrier.
    ///
    /// # Errors
    ///
    /// Returns a JSON encoding error only for an in-memory invariant failure.
    pub fn to_json(&self) -> Result<Vec<u8>, PlanCarrierError> {
        bounded_plan_json(self)
    }

    /// Parse and fully revalidate a durable apply carrier.
    ///
    /// Both complete snapshots are reparsed, every action is reconstructed by
    /// its checked constructor, and all redundant bindings/digests must match a
    /// freshly rebuilt plan.
    ///
    /// # Errors
    ///
    /// Rejects malformed/unknown JSON, unsupported schema, invalid snapshots,
    /// unchecked actions, binding drift, or digest tampering.
    pub fn from_json(bytes: &[u8]) -> Result<Self, PlanCarrierError> {
        require_plan_json_bound(bytes)?;
        let wire: ApplyPlanWire = serde_json::from_slice(bytes)?;
        require_plan_schema("apply", wire.schema_version)?;
        let baseline = snapshot_from_value(&wire.baseline)?;
        let desired = snapshot_from_value(&wire.desired)?;
        let actions = actions_from_wire(wire.command, wire.device_id)?;
        let rebuilt = Self::new(&baseline, &desired, actions)?;
        require_carrier_field(
            "device_id",
            &wire.device_id.get().to_string(),
            &rebuilt.device_id.get().to_string(),
        )?;
        require_carrier_field(
            "baseline_snapshot_digest",
            &wire.baseline_snapshot_digest,
            &rebuilt.baseline_snapshot_digest,
        )?;
        require_carrier_field(
            "desired_snapshot_digest",
            &wire.desired_snapshot_digest,
            &rebuilt.desired_snapshot_digest,
        )?;
        require_carrier_field("plan_digest", &wire.plan_digest, &rebuilt.plan_digest)?;
        Ok(rebuilt)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyPlanWire {
    schema_version: u16,
    device_id: DeviceId,
    baseline: serde_json::Value,
    desired: serde_json::Value,
    baseline_snapshot_digest: String,
    desired_snapshot_digest: String,
    command: Option<DirectCommandWire>,
    plan_digest: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectCommandWire {
    device: DeviceId,
    actions: Vec<DirectActionWire>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectActionWire {
    channel: u8,
    parameter: u8,
    value: u16,
}

fn actions_from_wire(
    command: Option<DirectCommandWire>,
    expected_device: DeviceId,
) -> Result<Vec<DirectParameterAction>, PlanCarrierError> {
    let Some(command) = command else {
        return Ok(Vec::new());
    };
    if command.device != expected_device {
        return Err(PlanCarrierError::CommandDeviceMismatch {
            expected: expected_device.get(),
            actual: command.device.get(),
        });
    }
    let actions = command
        .actions
        .into_iter()
        .map(|action| DirectParameterAction::new(action.channel, action.parameter, action.value))
        .collect::<Result<Vec<_>, _>>()?;
    DirectParameterCommand::new(expected_device, actions.clone())?;
    Ok(actions)
}

fn require_cut_only(actions: &[DirectParameterAction]) -> Result<(), ApplyPlanError> {
    for action in actions {
        let boost = reviewed_address(action.channel(), action.parameter())
            .is_some_and(|address| address.field.is_gain() && action.value() > UNITY_GAIN_CODE);
        if boost {
            return Err(ApplyPlanError::BoostNotAdmitted {
                channel: action.channel(),
                parameter: action.parameter(),
                value: action.value(),
            });
        }
    }
    Ok(())
}

/// Refuse an apply that raises a level too far.
///
/// Compared against the immutable baseline (each address is written at most
/// once per command): a level gain may rise freely toward unity, by at most
/// [`MAX_LEVEL_STEP_CODES`] above it ([`budgeted_rise`]), and never past its
/// [`OutputField::level_ceiling_code`] (+3 dB for output gain, unity for an
/// input gain); a limiter threshold may rise by at most
/// [`MAX_LEVEL_STEP_CODES`]. Decreases are always
/// admitted. A limiter switch is not a level and may go off: Legalab ruling
/// 105, and ruling 108 in Linear TIN-5385 comment `15475103`.
fn require_protective_levels(
    baseline: &SnapshotV1,
    actions: &[DirectParameterAction],
) -> Result<(), ApplyPlanError> {
    for action in actions {
        let Some(address) = reviewed_address(action.channel(), action.parameter()) else {
            continue;
        };
        let before = baseline.read_reviewed(address);
        let after = action.value();
        let rising = after > before;
        let level = address.field.is_level();
        if rising && level && after > address.field.level_ceiling_code() {
            return Err(ApplyPlanError::LevelAboveCeiling {
                channel: action.channel(),
                parameter: action.parameter(),
                before,
                after,
            });
        }
        let spent = if level {
            budgeted_rise(before, after)
        } else if address.field == OutputField::LimiterThreshold && rising {
            after - before
        } else {
            0
        };
        if spent > MAX_LEVEL_STEP_CODES {
            return Err(ApplyPlanError::LevelStepTooLarge {
                channel: action.channel(),
                parameter: action.parameter(),
                before,
                after,
            });
        }
    }
    Ok(())
}

/// Refuse any write that would leave O5 or O6 unmuted.
///
/// O5 and O6 are muted forever (operator ruling; legalab damage invariant).
/// Every apply and every rollback carrier, on every lane, is bound here, so
/// no `control apply|rollback`, `write apply|rollback`, or Apple helper path
/// can send an O5/O6 mute value other than 1. A plan that would mute a live
/// O5/O6 therefore cannot be staged either: its exact rollback would unmute.
fn require_reserved_stay_muted(actions: &[DirectParameterAction]) -> Result<(), ApplyPlanError> {
    for action in actions {
        let reserved =
            (5..=OUTPUT_COUNT).find(|&output| output_channel(output) == action.channel());
        if let Some(output) = reserved
            && action.parameter() == crate::layout::MUTE_PARAMETER
            && action.value() != 1
        {
            return Err(ApplyPlanError::ReservedUnmute {
                output,
                value: action.value(),
            });
        }
    }
    Ok(())
}

/// Refuse any apply that would set a PEQ band count above
/// [`crate::layout::MAX_ACTIVE_PEQ_BANDS`]: the named device refused a count
/// of 9 twice on 2026-10-21 (stored band 9, read back count 8), so such a
/// carrier could only end `rollback_required`. Every apply lane is bound here.
fn require_device_band_count(actions: &[DirectParameterAction]) -> Result<(), ApplyPlanError> {
    for action in actions {
        if reviewed_address(action.channel(), action.parameter())
            .is_some_and(|address| address.field == OutputField::EqCount)
            && action.value() > u16::from(crate::layout::MAX_ACTIVE_PEQ_BANDS)
        {
            return Err(ApplyPlanError::DeviceBandCount {
                channel: action.channel(),
                count: action.value(),
            });
        }
    }
    Ok(())
}

/// Refuse a typed-write-lane apply while O5 or O6 reads unmuted.
///
/// Any action on a typed-write-lane address (see
/// [`ReviewedAddress::is_typed_lane`]) requires both reserved outputs to read
/// muted in the baseline, so no such carrier, however it was built, runs
/// against a state where a reserved output is live.
fn require_typed_lane_reserve(
    baseline: &SnapshotV1,
    actions: &[DirectParameterAction],
) -> Result<(), ApplyPlanError> {
    let typed = actions.iter().any(|action| {
        reviewed_address(action.channel(), action.parameter())
            .is_some_and(ReviewedAddress::is_typed_lane)
    });
    if !typed {
        return Ok(());
    }
    for output in 5..=OUTPUT_COUNT {
        let value = read_output_field(baseline, output, crate::layout::MUTE_PARAMETER)?;
        if value != 1 {
            return Err(ApplyPlanError::TypedLaneReservedUnmuted { output, value });
        }
    }
    Ok(())
}

/// Routing fields must be written mutes first, then the input sum, then the
/// sources (see [`routing_rank`]). Rollback reverses the order.
fn require_routing_order(actions: &[DirectParameterAction]) -> Result<(), ApplyPlanError> {
    let mut previous: Option<u8> = None;
    for action in actions {
        let Some(rank) =
            reviewed_address(action.channel(), action.parameter()).and_then(routing_rank)
        else {
            continue;
        };
        if previous.is_some_and(|previous| rank <= previous) {
            return Err(ApplyPlanError::RoutingOrder {
                channel: action.channel(),
                parameter: action.parameter(),
            });
        }
        previous = Some(rank);
    }
    Ok(())
}

/// Pending direct writes laid over one immutable snapshot.
///
/// Reads go through the reviewed address map without domain checks, exactly
/// like [`SnapshotV1::read_reviewed`], so the guard sees each intermediate
/// device state an ordered command passes through without rebuilding frames.
struct WriteOverlay<'a> {
    base: &'a SnapshotV1,
    writes: std::collections::BTreeMap<(u8, u8), u16>,
}

impl<'a> WriteOverlay<'a> {
    fn new(base: &'a SnapshotV1) -> Self {
        Self {
            base,
            writes: std::collections::BTreeMap::new(),
        }
    }

    fn write(&mut self, action: DirectParameterAction) {
        self.writes
            .insert((action.channel(), action.parameter()), action.value());
    }

    fn read(&self, output: u8, parameter: u8) -> Result<u16, ApplyPlanError> {
        let channel = output_channel(output);
        if let Some(&value) = self.writes.get(&(channel, parameter)) {
            return Ok(value);
        }
        read_output_field(self.base, output, parameter)
    }

    fn active_band_count(&self, output: u8) -> Result<u8, ApplyPlanError> {
        if self.read(output, EQ_ENABLED_PARAMETER)? == 0 {
            return Ok(0);
        }
        let count = self.read(output, EQ_COUNT_PARAMETER)?;
        Ok(u8::try_from(count.min(u16::from(PEQ_BANDS))).unwrap_or(PEQ_BANDS))
    }
}

/// Outputs whose PEQ state an action list can touch.
fn touched_outputs(actions: &[DirectParameterAction]) -> std::collections::BTreeSet<u8> {
    actions
        .iter()
        .filter_map(|action| {
            (1..=OUTPUT_COUNT).find(|&output| output_channel(output) == action.channel())
        })
        .collect()
}

/// Refuse one device state that activates, moves, or reshapes a boost.
///
/// The active PEQ bands of an output form the prefix 1 through the band count
/// while PEQ is on (any non-zero on/off value counts as on, the conservative
/// reading). In `state`, every active band holding a boost (gain code above
/// 150) must have been active in `baseline` with all five band fields
/// unchanged: the operator's untouched boost is the only admitted one.
fn require_no_boost_exposure(
    baseline: &WriteOverlay<'_>,
    state: &WriteOverlay<'_>,
    outputs: &std::collections::BTreeSet<u8>,
) -> Result<(), ApplyPlanError> {
    for &output in outputs {
        let before = baseline.active_band_count(output)?;
        let after = state.active_band_count(output)?;
        for band in 1..=after {
            let gain_code = state.read(output, band_parameter(band, BandField::Gain))?;
            if gain_code <= UNITY_GAIN_CODE {
                continue;
            }
            if band > before {
                return Err(ApplyPlanError::StoredBoostActivation {
                    output,
                    band,
                    gain_code,
                });
            }
            for field in BandField::all() {
                let parameter = band_parameter(band, field);
                if state.read(output, parameter)? != baseline.read(output, parameter)? {
                    return Err(ApplyPlanError::ActiveBoostReshaped {
                        output,
                        band,
                        gain_code,
                    });
                }
            }
        }
    }
    Ok(())
}

/// Refuse an ordered apply command that exposes a boost at any step.
///
/// One direct-parameter frame is processed in order, so every prefix of the
/// action list is a device state the PA feed can sit in (briefly, or for good
/// when the frame is cut short). Each prefix, not only the final desired
/// state, must pass [`require_no_boost_exposure`]: a band holding a stored
/// boost may not become active, and an active operator boost may not be moved
/// or reshaped, before or after its gain is cut. Only outputs the actions
/// address are read, so unrelated opaque output state cannot block a plan.
fn require_no_stored_boost_activation(
    baseline: &SnapshotV1,
    actions: &[DirectParameterAction],
) -> Result<(), ApplyPlanError> {
    let outputs = touched_outputs(actions);
    let reference = WriteOverlay::new(baseline);
    let mut state = WriteOverlay::new(baseline);
    for action in actions {
        state.write(*action);
        require_no_boost_exposure(&reference, &state, &outputs)?;
    }
    Ok(())
}

/// Refuse an ordered rollback command that exposes a boost at any step.
///
/// The rollback may start from the full desired state or from any prefix a
/// cut-short apply frame left behind; every step from each of those starting
/// states must pass [`require_no_boost_exposure`] against the baseline. The
/// reversed inverse of an admitted apply always does, because from any apply
/// prefix its steps retrace the earlier apply prefixes (each address is
/// written once, so restoring an unapplied address is a no-op); only another
/// order needs the full walk.
fn require_rollback_never_exposes_boost(
    baseline: &SnapshotV1,
    apply: &[DirectParameterAction],
    rollback: &[DirectParameterAction],
) -> Result<(), ApplyPlanError> {
    let address = |action: &DirectParameterAction| (action.channel(), action.parameter());
    if apply
        .iter()
        .rev()
        .map(address)
        .eq(rollback.iter().map(address))
    {
        return Ok(());
    }
    let outputs = touched_outputs(apply);
    let reference = WriteOverlay::new(baseline);
    let mut start = WriteOverlay::new(baseline);
    for action in apply {
        start.write(*action);
        let mut state = WriteOverlay {
            base: baseline,
            writes: start.writes.clone(),
        };
        for inverse in rollback {
            state.write(*inverse);
            require_no_boost_exposure(&reference, &state, &outputs)?;
        }
    }
    Ok(())
}

fn read_output_field(
    snapshot: &SnapshotV1,
    output: u8,
    parameter: u8,
) -> Result<u16, ApplyPlanError> {
    let channel = output_channel(output);
    let address = reviewed_address(channel, parameter)
        .ok_or(SnapshotProjectionError::UnmappedAction { channel, parameter })?;
    Ok(snapshot.read_reviewed(address))
}

fn snapshot_from_value(value: &serde_json::Value) -> Result<SnapshotV1, PlanCarrierError> {
    Ok(SnapshotV1::from_json(&serde_json::to_vec(value)?)?)
}

fn bounded_plan_json(value: &impl Serialize) -> Result<Vec<u8>, PlanCarrierError> {
    let bytes = serde_json::to_vec(value)?;
    require_plan_json_bound(&bytes)?;
    Ok(bytes)
}

fn require_plan_json_bound(bytes: &[u8]) -> Result<(), PlanCarrierError> {
    if bytes.len() > MAX_PLAN_JSON_BYTES {
        Err(PlanCarrierError::JsonTooLarge(bytes.len()))
    } else {
        Ok(())
    }
}

fn require_plan_schema(kind: &'static str, schema: u16) -> Result<(), PlanCarrierError> {
    if schema == APPLY_PLAN_SCHEMA_VERSION {
        Ok(())
    } else {
        Err(PlanCarrierError::UnsupportedSchema { kind, schema })
    }
}

fn require_carrier_field(
    field: &'static str,
    actual: &str,
    expected: &str,
) -> Result<(), PlanCarrierError> {
    if actual == expected {
        Ok(())
    } else {
        Err(PlanCarrierError::BindingMismatch {
            field,
            expected: expected.to_owned(),
            actual: actual.to_owned(),
        })
    }
}

/// Fail-closed apply planning errors.
#[derive(Debug, Error)]
pub enum ApplyPlanError {
    /// Snapshot binding failed.
    #[error(transparent)]
    Diff(#[from] SnapshotDiffError),
    /// The Search identity changed and cannot be written by direct parameters.
    #[error("identity changes cannot be applied by direct-parameter actions")]
    IdentityChangeUnappliable,
    /// Opaque dump changes require an explicit externally evidenced mapping.
    #[error("changed sections require explicit typed actions: {0:?}")]
    MissingActions(Vec<SnapshotSection>),
    /// Actions were supplied although desired and baseline are already equal.
    #[error("{0} actions were supplied for an empty snapshot diff")]
    ActionsWithoutChanges(usize),
    /// A checked direct command could not be built.
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    /// Reviewed snapshot projection failed.
    #[error(transparent)]
    Projection(#[from] SnapshotProjectionError),
    /// The apply path admits only PEQ cuts; boosts have no apply lane.
    #[error(
        "channel {channel} parameter {parameter:#04x} gain code {value} is a boost; apply is cut-only"
    )]
    BoostNotAdmitted {
        channel: u8,
        parameter: u8,
        value: u16,
    },
    /// A level gain would rise above its ceiling: +3 dB (code 180) for an
    /// output gain, unity (code 150) for an input gain.
    #[error(
        "channel {channel} parameter {parameter:#04x} level code {before} -> {after} rises above its ceiling; apply never raises an output gain above +3 dB (180) or an input gain above 0 dB (150)"
    )]
    LevelAboveCeiling {
        channel: u8,
        parameter: u8,
        before: u16,
        after: u16,
    },
    /// A level gain would rise by more than +3 dB above unity, or a limiter
    /// threshold by more than +3 dB.
    #[error(
        "channel {channel} parameter {parameter:#04x} code {before} -> {after} rises by more than 30 codes (+3 dB) above unity, or a threshold by more than 30 codes, in one plan"
    )]
    LevelStepTooLarge {
        channel: u8,
        parameter: u8,
        before: u16,
        after: u16,
    },
    /// An apply or rollback action would write an O5/O6 mute value other
    /// than 1 (muted). O5 and O6 are never unmuted by any carrier.
    #[error(
        "O{output} mute would be written {value}, not 1 (muted); no apply or rollback ever unmutes O5 or O6"
    )]
    ReservedUnmute { output: u8, value: u16 },
    /// A typed-write-lane carrier was bound to a baseline with O5 or O6 live.
    #[error(
        "O{output} mute code is {value}, not 1 (muted); typed-write-lane actions need O5 and O6 muted"
    )]
    TypedLaneReservedUnmuted { output: u8, value: u16 },
    /// A PEQ band count above the device's 8.
    #[error(
        "channel {channel} PEQ band count {count} is above 8; the DCX2496 refused a count of 9 on 2026-10-21"
    )]
    DeviceBandCount { channel: u8, count: u16 },
    /// Routing fields were not in mutes, input sum, sources apply order.
    #[error(
        "channel {channel} parameter {parameter:#04x} breaks the routing apply order \
         (mutes, then input sum, then O4 and O3 sources)"
    )]
    RoutingOrder { channel: u8, parameter: u8 },
    /// The desired state would activate a band that holds a stored boost.
    #[error(
        "O{output} band {band} holds stored boost gain code {gain_code} and would become active; apply is cut-only"
    )]
    StoredBoostActivation {
        /// Physical output, 1 through 6.
        output: u8,
        /// Band that would become active.
        band: u8,
        /// Stored gain code above unity (150).
        gain_code: u16,
    },
    /// An ordered step would move or reshape an active operator boost.
    #[error(
        "O{output} band {band} is an active boost (gain code {gain_code}); a plan may not change its other fields while it holds a boost"
    )]
    ActiveBoostReshaped {
        /// Physical output, 1 through 6.
        output: u8,
        /// Active band holding the boost.
        band: u8,
        /// Stored gain code above unity (150).
        gain_code: u16,
    },
    /// Explicit typed actions did not project to the exact desired snapshot.
    #[error("typed action projection {projected} did not match desired snapshot {desired}")]
    DesiredProjectionMismatch { projected: String, desired: String },
    /// Apply and rollback must address exactly the same opaque parameters.
    #[error("rollback parameter addresses do not match apply parameter addresses")]
    RollbackAddressMismatch,
    /// A changing plan must carry explicit inverse actions.
    #[error("non-empty apply plan requires explicit rollback actions")]
    MissingRollbackActions,
    /// A no-op apply cannot carry rollback actions.
    #[error("{0} rollback actions were supplied for a no-op apply")]
    RollbackActionsWithoutApply(usize),
    /// Serialized rollback baseline did not equal the apply baseline.
    #[error("rollback baseline does not match the bound apply baseline")]
    RollbackBaselineMismatch,
    /// Explicit inverse actions did not restore the immutable baseline.
    #[error("typed rollback projection {projected} did not match baseline {baseline}")]
    RollbackProjectionMismatch { projected: String, baseline: String },
}

/// Strict durable apply/rollback carrier failures.
#[derive(Debug, Error)]
pub enum PlanCarrierError {
    /// JSON was malformed or outside the strict schema.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// Serialized plan exceeded its bounded carrier limit.
    #[error("plan JSON has {0} bytes; maximum is 262144")]
    JsonTooLarge(usize),
    /// A carried snapshot failed full frame/digest validation.
    #[error(transparent)]
    Snapshot(#[from] SnapshotError),
    /// A carried plan failed closed construction.
    #[error(transparent)]
    Plan(#[from] ApplyPlanError),
    /// A carried direct action was invalid.
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    /// Apply/rollback carrier schema is unsupported.
    #[error("unsupported {kind} plan schema version {schema}")]
    UnsupportedSchema { kind: &'static str, schema: u16 },
    /// Redundant durable binding did not match reconstruction.
    #[error("{field} binding mismatch: expected {expected}, found {actual}")]
    BindingMismatch {
        /// Mismatched field.
        field: &'static str,
        /// Recomputed value.
        expected: String,
        /// Serialized value.
        actual: String,
    },
    /// Nested command addressed another device.
    #[error("command device mismatch: expected {expected}, found {actual}")]
    CommandDeviceMismatch { expected: u8, actual: u8 },
}

/// Immutable rollback binding retained before any apply begins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RollbackPlanV1 {
    schema_version: u16,
    apply_plan: ApplyPlanV1,
    apply_plan_digest: String,
    command: Option<DirectParameterCommand>,
    plan_digest: String,
}

impl RollbackPlanV1 {
    fn new(
        baseline: &SnapshotV1,
        apply: &ApplyPlanV1,
        actions: Vec<DirectParameterAction>,
    ) -> Result<Self, ApplyPlanError> {
        if baseline != &apply.baseline {
            return Err(ApplyPlanError::RollbackBaselineMismatch);
        }
        let command = match apply.command() {
            None if actions.is_empty() => None,
            None => return Err(ApplyPlanError::RollbackActionsWithoutApply(actions.len())),
            Some(_) if actions.is_empty() => return Err(ApplyPlanError::MissingRollbackActions),
            Some(apply_command) => {
                let rollback = DirectParameterCommand::new(apply.device_id, actions)?;
                require_reserved_stay_muted(rollback.actions())?;
                let mut apply_addresses: Vec<_> = apply_command
                    .actions()
                    .iter()
                    .map(|action| (action.channel(), action.parameter()))
                    .collect();
                let mut rollback_addresses: Vec<_> = rollback
                    .actions()
                    .iter()
                    .map(|action| (action.channel(), action.parameter()))
                    .collect();
                apply_addresses.sort_unstable();
                rollback_addresses.sort_unstable();
                if apply_addresses != rollback_addresses {
                    return Err(ApplyPlanError::RollbackAddressMismatch);
                }
                require_rollback_never_exposes_boost(
                    baseline,
                    apply_command.actions(),
                    rollback.actions(),
                )?;
                // Restoring an observed linked driver moves its follower
                // back to the driver's baseline code, which the link gate
                // required to equal the follower's baseline code.
                let restored_followers: Vec<(ReviewedAddress, u8, u16)> = baseline
                    .linked_predictions(apply_command.actions())
                    .into_iter()
                    .filter(|prediction| prediction.link.evidence == LinkEvidence::Observed)
                    .map(|prediction| {
                        (
                            prediction.follower,
                            prediction.link.follower.1,
                            prediction.before,
                        )
                    })
                    .collect();
                let projected = apply
                    .desired
                    .project_direct_actions(rollback.actions())?
                    .with_follower_codes(&restored_followers)?;
                if projected != *baseline {
                    return Err(ApplyPlanError::RollbackProjectionMismatch {
                        projected: projected.digest().to_owned(),
                        baseline: baseline.digest().to_owned(),
                    });
                }
                Some(rollback)
            }
        };
        let plan_digest = plan_digest(
            ROLLBACK_PLAN_DOMAIN,
            baseline.device_id,
            apply.digest(),
            baseline.digest(),
            command.as_ref(),
        );
        Ok(Self {
            schema_version: APPLY_PLAN_SCHEMA_VERSION,
            apply_plan: apply.clone(),
            apply_plan_digest: apply.digest().to_owned(),
            command,
            plan_digest,
        })
    }

    /// Exact immutable pre-apply snapshot.
    pub const fn baseline(&self) -> &SnapshotV1 {
        self.apply_plan.baseline()
    }

    /// Complete apply plan to which this standalone inverse is bound.
    pub const fn apply_plan(&self) -> &ApplyPlanV1 {
        &self.apply_plan
    }

    /// Exact checked inverse direct command, or `None` for equality/no-op.
    pub const fn command(&self) -> Option<&DirectParameterCommand> {
        self.command.as_ref()
    }

    /// Number of typed inverse actions.
    pub fn action_count(&self) -> usize {
        self.command
            .as_ref()
            .map_or(0, |command| command.actions().len())
    }

    /// Canonical digest binding baseline and ordered inverse actions.
    pub fn digest(&self) -> &str {
        &self.plan_digest
    }

    /// Digest of the exact apply plan this inverse is bound to.
    pub fn apply_plan_digest(&self) -> &str {
        &self.apply_plan_digest
    }

    /// Serialize the strict durable rollback carrier.
    ///
    /// # Errors
    ///
    /// Returns a JSON encoding error only for an in-memory invariant failure.
    pub fn to_json(&self) -> Result<Vec<u8>, PlanCarrierError> {
        bounded_plan_json(self)
    }

    /// Parse and fully revalidate a standalone rollback carrier.
    ///
    /// # Errors
    ///
    /// Rejects malformed/unknown JSON, unsupported schema, invalid baseline,
    /// unchecked inverse actions, address-set drift, or digest tampering.
    pub fn from_json(bytes: &[u8]) -> Result<Self, PlanCarrierError> {
        require_plan_json_bound(bytes)?;
        let wire: RollbackPlanWire = serde_json::from_slice(bytes)?;
        require_plan_schema("rollback", wire.schema_version)?;
        let apply = ApplyPlanV1::from_json(&serde_json::to_vec(&wire.apply_plan)?)?;
        let actions = actions_from_wire(wire.command, apply.device())?;
        let rebuilt = Self::new(apply.baseline(), &apply, actions)?;
        require_carrier_field(
            "apply_plan_digest",
            &wire.apply_plan_digest,
            &rebuilt.apply_plan_digest,
        )?;
        require_carrier_field("plan_digest", &wire.plan_digest, &rebuilt.plan_digest)?;
        Ok(rebuilt)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RollbackPlanWire {
    schema_version: u16,
    apply_plan: serde_json::Value,
    apply_plan_digest: String,
    command: Option<DirectCommandWire>,
    plan_digest: String,
}

fn plan_digest(
    domain: &[u8],
    device: DeviceId,
    from_digest: &str,
    to_digest: &str,
    command: Option<&DirectParameterCommand>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(APPLY_PLAN_SCHEMA_VERSION.to_be_bytes());
    hasher.update([device.get()]);
    hasher.update(from_digest.as_bytes());
    hasher.update(to_digest.as_bytes());
    if let Some(command) = command {
        for action in command.actions() {
            hasher.update([action.channel(), action.parameter()]);
            hasher.update(action.value().to_be_bytes());
        }
    }
    digest_hasher(hasher.finalize())
}

/// Desired/readback comparison receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReadbackVerificationV1 {
    device_id: DeviceId,
    expected_snapshot_digest: String,
    observed_snapshot_digest: String,
    exact: bool,
    /// Allowed device moves seen in the readback; always empty for a plan
    /// that does not admit them.
    device_moves: Vec<DeviceMoveV1>,
    /// `exact`, or equal once the listed device moves are put back.
    verified: bool,
}

impl ReadbackVerificationV1 {
    fn compare(
        expected: &SnapshotV1,
        observed: &SnapshotV1,
        admit_device_moves: bool,
        extra_moves: &[AllowedDeviceMove],
    ) -> Result<Self, SnapshotDiffError> {
        if expected.device_id != observed.device_id {
            return Err(SnapshotDiffError::DeviceMismatch {
                observed: observed.device_id.get(),
                desired: expected.device_id.get(),
            });
        }
        let exact = expected == observed;
        let (device_moves, verified) = if exact || !admit_device_moves {
            (Vec::new(), exact)
        } else {
            let (restored, moves) = observed.without_device_moves(expected, extra_moves);
            let verified = !moves.is_empty() && restored == *expected;
            (moves, verified)
        };
        Ok(Self {
            device_id: expected.device_id,
            expected_snapshot_digest: expected.snapshot_digest.clone(),
            observed_snapshot_digest: observed.snapshot_digest.clone(),
            exact,
            device_moves,
            verified,
        })
    }

    /// Whether every exact identity and dump byte matched.
    pub const fn is_exact(&self) -> bool {
        self.exact
    }

    /// Whether the readback matched exactly, or matched once the allowed
    /// device moves in [`Self::device_moves`] are put back.
    pub const fn is_verified(&self) -> bool {
        self.verified
    }

    /// Allowed device moves seen in the readback; see
    /// [`ALLOWED_DEVICE_MOVES`].
    pub fn device_moves(&self) -> &[DeviceMoveV1] {
        &self.device_moves
    }

    /// Expected complete snapshot digest.
    pub fn expected_snapshot_digest(&self) -> &str {
        &self.expected_snapshot_digest
    }

    /// Observed complete snapshot digest.
    pub fn observed_snapshot_digest(&self) -> &str {
        &self.observed_snapshot_digest
    }
}

/// Lifecycle of one exact-snapshot apply/readback/rollback transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyTransactionState {
    /// Immutable baseline, desired state, and plans are bound.
    Staged,
    /// The caller reports allowlisted steps are being executed.
    Applying,
    /// Apply readback matched desired state exactly, or once the allowed
    /// device moves of a typed write are put back.
    Verified,
    /// Apply readback differed; rollback to the immutable baseline is required.
    RollbackRequired,
    /// The caller reports rollback steps are being executed.
    RollingBack,
    /// Complete rollback readback matched the baseline exactly, or once the
    /// allowed device moves of a typed write are put back (Legalab ruling 89).
    RolledBack,
    /// Rollback readback did not restore exact baseline equality.
    Faulted,
}

/// Pure state holder binding apply and rollback to exact snapshots.
#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyTransactionV1 {
    state: ApplyTransactionState,
    baseline: SnapshotV1,
    desired: SnapshotV1,
    apply_plan: ApplyPlanV1,
    rollback_plan: RollbackPlanV1,
    apply_readback: Option<ReadbackVerificationV1>,
    rollback_readback: Option<ReadbackVerificationV1>,
}

impl ApplyTransactionV1 {
    /// Bind an immutable baseline, exact desired state, and closed plans.
    ///
    /// # Errors
    ///
    /// Fails for another device, an identity change, any changed snapshot
    /// without explicit typed actions/inverses, or invalid action bindings.
    pub fn stage(
        baseline: SnapshotV1,
        desired: SnapshotV1,
        apply_actions: Vec<DirectParameterAction>,
        rollback_actions: Vec<DirectParameterAction>,
    ) -> Result<Self, ApplyTransactionError> {
        let apply_plan = ApplyPlanV1::new(&baseline, &desired, apply_actions)?;
        let rollback_plan = RollbackPlanV1::new(&baseline, &apply_plan, rollback_actions)?;
        Ok(Self {
            state: ApplyTransactionState::Staged,
            baseline,
            desired,
            apply_plan,
            rollback_plan,
            apply_readback: None,
            rollback_readback: None,
        })
    }

    /// Derive desired state and exact inverse values from one immutable baseline.
    ///
    /// This is the coherent reviewed mapping path: apply actions are projected
    /// into the desired snapshot, inverse actions are decoded from the baseline,
    /// and both plans are then bound and validated by [`Self::stage`].
    ///
    /// # Errors
    ///
    /// Rejects empty, duplicate, unreviewed, or invalid actions and any plan
    /// binding failure.
    pub fn stage_projected(
        baseline: SnapshotV1,
        apply_actions: Vec<DirectParameterAction>,
    ) -> Result<Self, ApplyTransactionError> {
        let desired = baseline
            .project_linked_actions(&apply_actions)
            .map_err(ApplyPlanError::from)?;
        let rollback_actions = baseline
            .rollback_actions_for(&apply_actions)
            .map_err(ApplyPlanError::from)?;
        Self::stage(baseline, desired, apply_actions, rollback_actions)
    }

    /// Reconstruct a staged transaction from one fully validated apply plan.
    ///
    /// Exact inverse values are decoded from the immutable carried baseline.
    /// The resulting plan must equal the supplied plan byte-for-byte at the
    /// typed representation level; no caller-provided mutation state is added.
    ///
    /// # Errors
    ///
    /// Rejects a plan whose reviewed actions cannot be inverted or whose
    /// complete reconstruction differs from the supplied plan.
    pub fn from_apply_plan(apply_plan: &ApplyPlanV1) -> Result<Self, ApplyTransactionError> {
        let apply_actions = apply_plan
            .command()
            .map_or_else(Vec::new, |command| command.actions().to_vec());
        let rollback_actions = if apply_actions.is_empty() {
            Vec::new()
        } else {
            apply_plan
                .baseline()
                .rollback_actions_for(&apply_actions)
                .map_err(ApplyPlanError::from)?
        };
        let transaction = Self::stage(
            apply_plan.baseline().clone(),
            apply_plan.desired().clone(),
            apply_actions,
            rollback_actions,
        )?;
        if transaction.apply_plan != *apply_plan {
            return Err(ApplyTransactionError::PlanReconstructionMismatch { kind: "apply" });
        }
        Ok(transaction)
    }

    /// Reconstruct a transaction directly at the rollback-required boundary.
    ///
    /// This consumes no synthetic apply event. Both nested plans are rebuilt
    /// from their complete snapshots and checked actions, then required to
    /// exactly equal the standalone durable rollback carrier before the state
    /// is moved from `Staged` to `RollbackRequired`.
    ///
    /// # Errors
    ///
    /// Rejects any apply or rollback reconstruction mismatch.
    pub fn resume_rollback(rollback_plan: &RollbackPlanV1) -> Result<Self, ApplyTransactionError> {
        let apply_plan = rollback_plan.apply_plan();
        let apply_actions = apply_plan
            .command()
            .map_or_else(Vec::new, |command| command.actions().to_vec());
        let rollback_actions = rollback_plan
            .command()
            .map_or_else(Vec::new, |command| command.actions().to_vec());
        let mut transaction = Self::stage(
            apply_plan.baseline().clone(),
            apply_plan.desired().clone(),
            apply_actions,
            rollback_actions,
        )?;
        if transaction.apply_plan != *apply_plan {
            return Err(ApplyTransactionError::PlanReconstructionMismatch { kind: "apply" });
        }
        if transaction.rollback_plan != *rollback_plan {
            return Err(ApplyTransactionError::PlanReconstructionMismatch { kind: "rollback" });
        }
        transaction.state = ApplyTransactionState::RollbackRequired;
        Ok(transaction)
    }

    /// Current pure transaction state.
    pub const fn state(&self) -> ApplyTransactionState {
        self.state
    }

    /// Closed exact apply plan.
    pub const fn apply_plan(&self) -> &ApplyPlanV1 {
        &self.apply_plan
    }

    /// Immutable rollback plan and baseline.
    pub const fn rollback_plan(&self) -> &RollbackPlanV1 {
        &self.rollback_plan
    }

    /// Mark execution started. State changes only from `Staged`.
    ///
    /// # Errors
    ///
    /// Returns an illegal-transition error otherwise.
    pub fn begin_apply(&mut self) -> Result<(), ApplyTransactionError> {
        self.require_state(ApplyTransactionState::Staged)?;
        self.state = ApplyTransactionState::Applying;
        Ok(())
    }

    /// Compare complete post-apply readback to desired state.
    ///
    /// Exact equality verifies the transaction. In a typed write so does a
    /// readback that differs only by allowed device moves (see
    /// [`ALLOWED_DEVICE_MOVES`]); the receipt lists them. Any other
    /// same-device mismatch moves directly to `RollbackRequired`;
    /// wrong-device evidence is rejected with no state change.
    ///
    /// # Errors
    ///
    /// Returns a binding or lifecycle error.
    pub fn verify_apply_readback(
        &mut self,
        observed: &SnapshotV1,
    ) -> Result<&ReadbackVerificationV1, ApplyTransactionError> {
        self.require_state(ApplyTransactionState::Applying)?;
        let receipt = ReadbackVerificationV1::compare(
            &self.desired,
            observed,
            self.apply_plan.admits_device_moves(),
            &self.apply_plan.limiter_link_moves(),
        )?;
        self.state = if receipt.is_verified() {
            ApplyTransactionState::Verified
        } else {
            ApplyTransactionState::RollbackRequired
        };
        Ok(self.apply_readback.insert(receipt))
    }

    /// Require rollback after an outer-boundary apply/readback failure.
    ///
    /// # Errors
    ///
    /// Returns an illegal-transition error unless apply is in progress.
    pub fn require_rollback_after_error(&mut self) -> Result<(), ApplyTransactionError> {
        self.require_state(ApplyTransactionState::Applying)?;
        self.state = ApplyTransactionState::RollbackRequired;
        Ok(())
    }

    /// Enter rollback execution after an apply mismatch.
    ///
    /// # Errors
    ///
    /// Returns an illegal-transition error unless rollback is required.
    pub fn begin_rollback(&mut self) -> Result<(), ApplyTransactionError> {
        self.require_state(ApplyTransactionState::RollbackRequired)?;
        self.state = ApplyTransactionState::RollingBack;
        Ok(())
    }

    /// Compare complete rollback readback to the immutable baseline.
    ///
    /// In a typed write a readback that differs from the baseline only by
    /// allowed device moves restores it: the device moved the byte, no write
    /// can put it back, and the receipt lists it with `is_exact` false.
    /// Legalab ruling 89 (Linear TIN-5385 comment `38e47c36`, "Yes, and the
    /// receipt says so") allows this for Dump0 101 at 1. Any other
    /// same-device mismatch is terminal `Faulted`; wrong-device evidence is
    /// rejected without changing state.
    ///
    /// # Errors
    ///
    /// Returns a binding or lifecycle error.
    pub fn verify_rollback_readback(
        &mut self,
        observed: &SnapshotV1,
    ) -> Result<&ReadbackVerificationV1, ApplyTransactionError> {
        self.require_state(ApplyTransactionState::RollingBack)?;
        let receipt = ReadbackVerificationV1::compare(
            &self.baseline,
            observed,
            self.apply_plan.admits_device_moves(),
            &[],
        )?;
        self.state = if receipt.is_verified() {
            ApplyTransactionState::RolledBack
        } else {
            ApplyTransactionState::Faulted
        };
        Ok(self.rollback_readback.insert(receipt))
    }

    /// Mark rollback terminally faulted after an outer-boundary failure.
    ///
    /// # Errors
    ///
    /// Returns an illegal-transition error unless rollback is in progress.
    pub fn fault_rollback_after_error(&mut self) -> Result<(), ApplyTransactionError> {
        self.require_state(ApplyTransactionState::RollingBack)?;
        self.state = ApplyTransactionState::Faulted;
        Ok(())
    }

    fn require_state(&self, required: ApplyTransactionState) -> Result<(), ApplyTransactionError> {
        if self.state == required {
            Ok(())
        } else {
            Err(ApplyTransactionError::IllegalTransition {
                state: self.state,
                required,
            })
        }
    }
}

/// Pure apply transaction failures.
#[derive(Debug, Error)]
pub enum ApplyTransactionError {
    /// Snapshot binding failure.
    #[error(transparent)]
    Diff(#[from] SnapshotDiffError),
    /// No closed mutation maps the requested snapshot difference.
    #[error(transparent)]
    Plan(#[from] ApplyPlanError),
    /// A strict durable plan differed from its freshly rebuilt representation.
    #[error("{kind} plan differed from exact transaction reconstruction")]
    PlanReconstructionMismatch {
        /// Plan kind that failed exact reconstruction.
        kind: &'static str,
    },
    /// Operation was attempted out of sequence.
    #[error("illegal apply transition from {state:?}; required {required:?}")]
    IllegalTransition {
        /// Actual state.
        state: ApplyTransactionState,
        /// Required source state.
        required: ApplyTransactionState,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity(device: u8) -> Vec<u8> {
        let mut frame = vec![0xf0, 0x00, 0x20, 0x32, device, 0x0e, 0x00];
        frame.extend_from_slice(b"SYNTHETIC-IDENTITY");
        frame.push(0xf7);
        frame
    }

    fn dump(device: u8, part: u8, marker: u8) -> Vec<u8> {
        let length = match part {
            0 => DUMP0_RESPONSE_LEN,
            1 => DUMP1_RESPONSE_LEN,
            _ => panic!("synthetic test part must be zero or one"),
        };
        let mut frame = vec![0; length];
        frame[..7].copy_from_slice(&[0xf0, 0x00, 0x20, 0x32, device, 0x0e, 0x10]);
        frame[7] = marker;
        frame[12] = part;
        frame[length - 1] = 0xf7;
        frame
    }

    fn snapshot(device: u8, marker0: u8, marker1: u8) -> SnapshotV1 {
        SnapshotV1::from_frames(
            &identity(device),
            &dump(device, 0, marker0),
            &dump(device, 1, marker1),
        )
        .unwrap()
    }

    #[test]
    fn complete_snapshot_preserves_exact_frames_and_round_trips_strict_json() {
        let snapshot = snapshot(0, 1, 2);
        assert_eq!(snapshot.schema_version(), SNAPSHOT_SCHEMA_VERSION);
        assert_eq!(snapshot.device(), DeviceId::new(0).unwrap());
        assert_eq!(snapshot.frame(SnapshotSection::Identity), identity(0));
        assert_eq!(snapshot.frame(SnapshotSection::Dump0), dump(0, 0, 1));
        assert_eq!(snapshot.frame(SnapshotSection::Dump1), dump(0, 1, 2));
        assert!(snapshot.digest().starts_with(DIGEST_PREFIX));
        assert_eq!(snapshot.digest().len(), DIGEST_PREFIX.len() + 64);

        let json = snapshot.to_json().unwrap();
        assert_eq!(SnapshotV1::from_json(&json).unwrap(), snapshot);
    }

    #[test]
    fn snapshot_digest_is_stable_and_domain_separates_ordered_sections() {
        let first = snapshot(0, 1, 2);
        let second = snapshot(0, 1, 2);
        let changed0 = snapshot(0, 3, 2);
        let changed1 = snapshot(0, 1, 3);
        assert_eq!(first.digest(), second.digest());
        assert_ne!(first.digest(), changed0.digest());
        assert_ne!(first.digest(), changed1.digest());
        assert_ne!(changed0.digest(), changed1.digest());
    }

    #[test]
    fn wrong_dump_identity_part_or_message_class_fails_closed() {
        assert!(matches!(
            SnapshotV1::from_frames(&identity(0), &dump(1, 0, 1), &dump(0, 1, 2)),
            Err(SnapshotError::DeviceMismatch {
                section: SnapshotSection::Dump0,
                expected: 0,
                actual: 1,
            })
        ));
        let mut wrong_part = dump(0, 0, 1);
        wrong_part[12] = 1;
        assert!(matches!(
            SnapshotV1::from_frames(&identity(0), &wrong_part, &dump(0, 1, 2)),
            Err(SnapshotError::WrongDumpPart { .. })
        ));
        assert!(matches!(
            SnapshotV1::from_frames(&identity(0), &identity(0), &dump(0, 1, 2)),
            Err(SnapshotError::InvalidDumpLength {
                part: DumpPart::Part0,
                actual: 26,
                ..
            })
        ));

        let mut wrong_kind = vec![0; DUMP0_RESPONSE_LEN];
        wrong_kind[..7].copy_from_slice(&[0xf0, 0, 0x20, 0x32, 0, 0x0e, 0x04]);
        wrong_kind[DUMP0_RESPONSE_LEN - 1] = 0xf7;
        assert!(matches!(
            SnapshotV1::from_frames(&identity(0), &wrong_kind, &dump(0, 1, 2)),
            Err(SnapshotError::UnexpectedMessage {
                section: SnapshotSection::Dump0,
                ..
            })
        ));
    }

    #[test]
    fn serialized_byte_or_digest_tampering_is_detected() {
        let snapshot = snapshot(0, 1, 2);
        let mut value: serde_json::Value =
            serde_json::from_slice(&snapshot.to_json().unwrap()).unwrap();
        value["dump0"]["digest"] =
            serde_json::Value::String(format!("{DIGEST_PREFIX}{}", "0".repeat(64)));
        assert!(matches!(
            SnapshotV1::from_json(&serde_json::to_vec(&value).unwrap()),
            Err(SnapshotError::DigestMismatch { field: "dump0", .. })
        ));

        let mut value: serde_json::Value =
            serde_json::from_slice(&snapshot.to_json().unwrap()).unwrap();
        value["dump0"]["frame"][7] = serde_json::Value::from(7);
        assert!(matches!(
            SnapshotV1::from_json(&serde_json::to_vec(&value).unwrap()),
            Err(SnapshotError::DigestMismatch { field: "dump0", .. })
        ));
    }

    #[test]
    fn diff_order_is_stable_and_changes_require_explicit_typed_actions() {
        let observed = snapshot(0, 1, 2);
        let desired = snapshot(0, 3, 4);
        let diff = observed.diff(&desired).unwrap();
        assert_eq!(
            diff.changes()
                .iter()
                .map(SnapshotSectionChange::section)
                .collect::<Vec<_>>(),
            [SnapshotSection::Dump0, SnapshotSection::Dump1]
        );
        assert!(matches!(
            ApplyPlanV1::new(&observed, &desired, Vec::new()),
            Err(ApplyPlanError::MissingActions(changes))
                if changes == [SnapshotSection::Dump0, SnapshotSection::Dump1]
        ));

        let baseline = snapshot(0, 0, 0);
        let action = DirectParameterAction::new(5, 0x3c, 40).unwrap();
        let desired = baseline.project_direct_actions(&[action]).unwrap();
        let plan = ApplyPlanV1::new(&baseline, &desired, vec![action]).unwrap();
        assert_eq!(plan.action_count(), 1);
        assert_eq!(plan.command().unwrap().actions(), [action]);
        assert!(plan.digest().starts_with(DIGEST_PREFIX));
    }

    #[test]
    fn exact_equality_builds_a_bounded_zero_action_transaction() {
        let baseline = snapshot(0, 1, 2);
        let desired = baseline.clone();
        let mut transaction =
            ApplyTransactionV1::stage(baseline.clone(), desired, Vec::new(), Vec::new()).unwrap();
        assert_eq!(MAX_APPLY_ACTIONS, 127);
        assert_eq!(transaction.apply_plan().action_count(), 0);
        assert_eq!(transaction.rollback_plan().action_count(), 0);
        assert_eq!(transaction.rollback_plan().baseline(), &baseline);
        transaction.begin_apply().unwrap();
        assert!(
            transaction
                .verify_apply_readback(&baseline)
                .unwrap()
                .is_exact()
        );
        assert_eq!(transaction.state(), ApplyTransactionState::Verified);
    }

    #[test]
    fn readback_mismatch_requires_rollback_and_baseline_equality_closes_it() {
        let baseline = snapshot(0, 1, 2);
        let drift = snapshot(0, 1, 3);
        let mut transaction =
            ApplyTransactionV1::stage(baseline.clone(), baseline.clone(), Vec::new(), Vec::new())
                .unwrap();
        transaction.begin_apply().unwrap();
        assert!(
            !transaction
                .verify_apply_readback(&drift)
                .unwrap()
                .is_exact()
        );
        assert_eq!(transaction.state(), ApplyTransactionState::RollbackRequired);
        transaction.begin_rollback().unwrap();
        assert!(
            transaction
                .verify_rollback_readback(&baseline)
                .unwrap()
                .is_exact()
        );
        assert_eq!(transaction.state(), ApplyTransactionState::RolledBack);
    }

    #[test]
    fn failed_rollback_readback_is_terminal() {
        let baseline = snapshot(0, 1, 2);
        let drift = snapshot(0, 1, 3);
        let mut transaction =
            ApplyTransactionV1::stage(baseline.clone(), baseline.clone(), Vec::new(), Vec::new())
                .unwrap();
        transaction.begin_apply().unwrap();
        transaction.verify_apply_readback(&drift).unwrap();
        transaction.begin_rollback().unwrap();
        assert!(
            !transaction
                .verify_rollback_readback(&drift)
                .unwrap()
                .is_exact()
        );
        assert_eq!(transaction.state(), ApplyTransactionState::Faulted);
    }

    #[test]
    fn debug_redacts_all_raw_frames() {
        let debug = format!("{:?}", snapshot(0, 1, 2));
        assert!(debug.contains("[redacted]"));
        assert!(!debug.contains("SYNTHETIC"));
    }

    #[test]
    fn changing_transaction_requires_matching_explicit_inverse_addresses() {
        let baseline = snapshot(0, 0, 0);
        let apply = DirectParameterAction::new(5, 0x3c, 40).unwrap();
        let inverse = DirectParameterAction::new(5, 0x3c, 0).unwrap();
        let desired = baseline.project_direct_actions(&[apply]).unwrap();
        let transaction = ApplyTransactionV1::stage(
            baseline.clone(),
            desired.clone(),
            vec![apply],
            vec![inverse],
        )
        .unwrap();
        assert_eq!(
            transaction.apply_plan().command().unwrap().actions(),
            [apply]
        );
        assert_eq!(
            transaction.rollback_plan().command().unwrap().actions(),
            [inverse]
        );
        assert_eq!(transaction.rollback_plan().baseline(), &baseline);

        assert!(matches!(
            ApplyTransactionV1::stage(baseline.clone(), desired.clone(), vec![apply], Vec::new()),
            Err(ApplyTransactionError::Plan(
                ApplyPlanError::MissingRollbackActions
            ))
        ));
        assert!(matches!(
            ApplyTransactionV1::stage(
                baseline,
                desired,
                vec![apply],
                vec![DirectParameterAction::new(5, 0x3d, 0).unwrap()],
            ),
            Err(ApplyTransactionError::Plan(
                ApplyPlanError::RollbackAddressMismatch
            ))
        ));

        let projected = ApplyTransactionV1::stage_projected(
            snapshot(0, 0, 0),
            vec![DirectParameterAction::new(5, 0x3c, 40).unwrap()],
        )
        .unwrap();
        assert_eq!(
            projected.rollback_plan().command().unwrap().actions(),
            [DirectParameterAction::new(5, 0x3c, 0).unwrap()]
        );
    }

    #[test]
    fn reviewed_o1_peq9_projection_patches_only_exact_dump0_locations() {
        let baseline = snapshot(0, 0, 0);
        // 300 = 0x12c: low 0x2c, carrier bit clear, high 1.
        // 150 = 0x096: low 0x16, carrier bit set, high 0.
        let actions = [
            DirectParameterAction::new(5, 0x3b, 300).unwrap(),
            DirectParameterAction::new(5, 0x3c, 40).unwrap(),
            DirectParameterAction::new(5, 0x3d, 150).unwrap(),
            DirectParameterAction::new(5, 0x3e, 1).unwrap(),
        ];
        let desired = baseline.project_direct_actions(&actions).unwrap();
        let before = baseline.frame(SnapshotSection::Dump0);
        let after = desired.frame(SnapshotSection::Dump0);

        assert_eq!(after[843], 0x2c);
        assert_eq!(after[844] & (1 << 6), 0);
        assert_eq!(after[845], 1);
        assert_eq!(after[846], 40);
        assert_eq!(after[848], 0x16);
        assert_eq!(after[852] & (1 << 3), 1 << 3);
        assert_eq!(after[849], 0);
        assert_eq!(after[850], 1);
        assert_eq!(
            seven_bit_sum(&after[DUMP0_PACKED_PAYLOAD_START..=DUMP0_DERIVED_TRAILER_OFFSET]),
            seven_bit_sum(&before[DUMP0_PACKED_PAYLOAD_START..=DUMP0_DERIVED_TRAILER_OFFSET])
        );
        for index in 0..DUMP0_RESPONSE_LEN {
            if ![
                843,
                844,
                845,
                846,
                848,
                849,
                850,
                852,
                DUMP0_DERIVED_TRAILER_OFFSET,
            ]
            .contains(&index)
            {
                assert_eq!(after[index], before[index], "unexpected patch at {index}");
            }
        }
        assert_eq!(
            desired.frame(SnapshotSection::Identity),
            baseline.frame(SnapshotSection::Identity)
        );
        assert_eq!(
            desired.frame(SnapshotSection::Dump1),
            baseline.frame(SnapshotSection::Dump1)
        );
        assert_ne!(desired.digest(), baseline.digest());

        let inverse = [
            DirectParameterAction::new(5, 0x3b, 0).unwrap(),
            DirectParameterAction::new(5, 0x3c, 0).unwrap(),
            DirectParameterAction::new(5, 0x3d, 0).unwrap(),
            DirectParameterAction::new(5, 0x3e, 0).unwrap(),
        ];
        assert_eq!(desired.project_direct_actions(&inverse).unwrap(), baseline);
    }

    #[test]
    fn named_o1_peq9_projection_updates_the_observed_dump0_trailer_exactly() {
        let mut baseline_dump0 = dump(0, 0, 0);
        // Carry the omitted opaque body's sanitized residue so this minimized
        // fixture retains the named and independent Dump0 balance of 23.
        baseline_dump0[DUMP0_PACKED_PAYLOAD_START] = 104;
        baseline_dump0[843] = 52;
        baseline_dump0[844] = 65;
        baseline_dump0[846] = 20;
        baseline_dump0[848] = 22;
        baseline_dump0[850] = 1;
        baseline_dump0[852] = 8;
        baseline_dump0[DUMP0_DERIVED_TRAILER_OFFSET] = 7;
        let baseline =
            SnapshotV1::from_frames(&identity(0), &baseline_dump0, &dump(0, 1, 0)).unwrap();
        let actions = [
            DirectParameterAction::new(5, 0x3b, 53).unwrap(),
            DirectParameterAction::new(5, 0x3c, 32).unwrap(),
            DirectParameterAction::new(5, 0x3d, 118).unwrap(),
        ];

        let desired = baseline.project_direct_actions(&actions).unwrap();
        let after = desired.frame(SnapshotSection::Dump0);
        assert_eq!(after[843], 53);
        assert_eq!(after[844], 1);
        assert_eq!(after[846], 32);
        assert_eq!(after[848], 118);
        assert_eq!(after[852], 0);
        assert_eq!(after[DUMP0_DERIVED_TRAILER_OFFSET], 98);
        assert_eq!(
            seven_bit_sum(&after[DUMP0_PACKED_PAYLOAD_START..=DUMP0_DERIVED_TRAILER_OFFSET]),
            23
        );

        let inverse = baseline.inverse_actions_for(&actions).unwrap();
        assert_eq!(desired.project_direct_actions(&inverse).unwrap(), baseline);
    }

    #[test]
    fn snapshot_projection_rejects_every_unreviewed_address_and_wide_low_field() {
        let baseline = snapshot(0, 0, 0);
        // Input SUM channel, PEQ editor index, dynamic EQ, output name,
        // phase, O5/O6 level and crossover, O1/O2 source, input mute and
        // input PEQ, and other setup addresses all fail closed.
        for (channel, parameter) in [
            (4, 0x3b),
            (4, 0x02),
            (5, 0x08),
            (5, 0x09),
            (5, 0x12),
            (5, 0x40),
            (5, 0x41),
            (5, 0x4a),
            (9, 0x02),
            (10, 0x42),
            (10, 0x49),
            (0, 0x04),
            (0, 0x06),
            (0, 0x15),
            (1, 0x03),
            (1, 0x13),
        ] {
            let action = DirectParameterAction::new(channel, parameter, 1).unwrap();
            assert!(matches!(
                baseline.project_direct_actions(&[action]),
                Err(SnapshotProjectionError::UnmappedAction { .. })
            ));
        }
        let wide_q = DirectParameterAction::new(5, 0x3c, 128).unwrap();
        assert!(matches!(
            baseline.project_direct_actions(&[wide_q]),
            Err(SnapshotProjectionError::ValueOutOfRange {
                parameter: 0x3c,
                value: 128,
                maximum: 40,
                ..
            })
        ));
        for (parameter, maximum) in [(0x3b, 320), (0x3d, 300), (0x3e, 2), (0x3f, 1), (0x07, 9)] {
            let action = DirectParameterAction::new(6, parameter, maximum + 1).unwrap();
            assert!(matches!(
                baseline.project_direct_actions(&[action]),
                Err(SnapshotProjectionError::ValueOutOfRange { .. })
            ));
            let action = DirectParameterAction::new(6, parameter, maximum).unwrap();
            assert!(baseline.project_direct_actions(&[action]).is_ok());
        }
    }

    // The O4 output-mute address (channel 8, parameter 0x03, Dump1 byte 223)
    // is fixture-derived from the pinned references and remains pending
    // hardware confirmation by the Legalab WORD-FS-A silent mute-frame
    // rehearsal. These tests establish the offline shape only.

    fn muted_o4_baseline() -> SnapshotV1 {
        let mut baseline_dump1 = dump(0, 1, 0);
        // O4 mute value 1 = muted at the transcribed Dump1 location.
        baseline_dump1[223] = 1;
        SnapshotV1::from_frames(&identity(0), &dump(0, 0, 0), &baseline_dump1).unwrap()
    }

    #[test]
    fn reviewed_o4_mute_projection_patches_only_the_exact_dump1_byte() {
        let baseline = muted_o4_baseline();
        let unmute = DirectParameterAction::new(8, 0x03, 0).unwrap();
        let desired = baseline.project_direct_actions(&[unmute]).unwrap();

        let before = baseline.frame(SnapshotSection::Dump1);
        let after = desired.frame(SnapshotSection::Dump1);
        assert_eq!(after[223], 0);
        for index in 0..DUMP1_RESPONSE_LEN - 2 {
            if index != 223 {
                assert_eq!(after[index], before[index], "unexpected patch at {index}");
            }
        }
        // Dump1 trailer (named-device observed 2026-10-08): the trailer keeps
        // the baseline modulo-128 balance, so lowering byte 223 by one raises
        // the trailer by one.
        assert_eq!(
            after[DUMP1_RESPONSE_LEN - 2],
            (before[DUMP1_RESPONSE_LEN - 2] + 1) & 0x7f
        );
        assert_eq!(
            seven_bit_sum(&after[PACKED_PAYLOAD_START..=DUMP1_RESPONSE_LEN - 2]),
            seven_bit_sum(&before[PACKED_PAYLOAD_START..=DUMP1_RESPONSE_LEN - 2])
        );
        assert_eq!(
            desired.frame(SnapshotSection::Identity),
            baseline.frame(SnapshotSection::Identity)
        );
        assert_eq!(
            desired.frame(SnapshotSection::Dump0),
            baseline.frame(SnapshotSection::Dump0)
        );
        assert_ne!(desired.digest(), baseline.digest());

        let inverse = baseline.inverse_actions_for(&[unmute]).unwrap();
        assert_eq!(inverse, [DirectParameterAction::new(8, 0x03, 1).unwrap()]);
        assert_eq!(desired.project_direct_actions(&inverse).unwrap(), baseline);
    }

    #[test]
    fn one_change_o4_unmute_plan_diffs_to_exactly_one_field() {
        let baseline = muted_o4_baseline();
        let unmute = DirectParameterAction::new(8, 0x03, 0).unwrap();
        let desired = baseline.project_direct_actions(&[unmute]).unwrap();

        // Section-level semantic diff: exactly one changed section, Dump1.
        let diff = baseline.diff(&desired).unwrap();
        assert_eq!(diff.changes().len(), 1);
        assert_eq!(diff.changes()[0].section, SnapshotSection::Dump1);

        // Byte-level: the mute byte and the balanced Dump1 trailer differ.
        let mut changed = 0_usize;
        for section in [
            SnapshotSection::Identity,
            SnapshotSection::Dump0,
            SnapshotSection::Dump1,
        ] {
            let before = baseline.frame(section);
            let after = desired.frame(section);
            assert_eq!(before.len(), after.len());
            changed += before
                .iter()
                .zip(after.iter())
                .filter(|(before_byte, after_byte)| before_byte != after_byte)
                .count();
        }
        assert_eq!(changed, 2);

        // Plan-level: one typed action out, exact mute=1 inverse back.
        let transaction =
            ApplyTransactionV1::stage_projected(baseline.clone(), vec![unmute]).unwrap();
        assert_eq!(transaction.apply_plan().action_count(), 1);
        assert_eq!(
            transaction.apply_plan().command().unwrap().actions(),
            [unmute]
        );
        assert_eq!(transaction.apply_plan().desired(), &desired);
        assert_eq!(
            transaction.rollback_plan().command().unwrap().actions(),
            [DirectParameterAction::new(8, 0x03, 1).unwrap()]
        );
    }

    #[test]
    fn o4_mute_projection_rejects_other_channels_unreviewed_params_and_wide_values() {
        let baseline = muted_o4_baseline();
        // The setup and input mutes fail closed, as do the O5/O6 neighbours
        // of mute and the O5/O6 crossover, and the O4 phase and PEQ editor
        // index. The O1-O3 mutes and O1-O4 gain, delay and crossover belong to
        // the typed-write lane; the O5/O6 mutes are reviewed under
        // dec-autonomous-muted-bench-20261007.
        for (channel, parameter) in [
            (0, 0x03),
            (1, 0x03),
            (4, 0x03),
            (9, 0x02),
            (9, 0x04),
            (10, 0x42),
            (8, 0x08),
            (8, 0x4a),
        ] {
            let action = DirectParameterAction::new(channel, parameter, 1).unwrap();
            assert!(matches!(
                baseline.project_direct_actions(&[action]),
                Err(SnapshotProjectionError::UnmappedAction { .. })
            ));
            assert!(matches!(
                baseline.inverse_actions_for(&[action]),
                Err(SnapshotProjectionError::UnmappedAction { .. })
            ));
        }
        // The on/off domain is closed: 2 is not a mute state.
        let wide = DirectParameterAction::new(8, 0x03, 2).unwrap();
        assert!(matches!(
            baseline.project_direct_actions(&[wide]),
            Err(SnapshotProjectionError::ValueNotOnOff {
                parameter: 0x03,
                value: 2,
            })
        ));
        // A baseline byte outside the on/off domain refutes the transcription
        // and must fail closed on inverse derivation.
        let mut suspect_dump1 = dump(0, 1, 0);
        suspect_dump1[223] = 5;
        let suspect =
            SnapshotV1::from_frames(&identity(0), &dump(0, 0, 0), &suspect_dump1).unwrap();
        assert!(matches!(
            suspect.inverse_actions_for(&[DirectParameterAction::new(8, 0x03, 0).unwrap()]),
            Err(SnapshotProjectionError::ValueNotOnOff {
                parameter: 0x03,
                value: 5,
            })
        ));
    }

    #[test]
    fn durable_apply_and_rollback_carriers_round_trip_only_after_revalidation() {
        let baseline = snapshot(0, 0, 0);
        let apply = DirectParameterAction::new(5, 0x3c, 40).unwrap();
        let inverse = DirectParameterAction::new(5, 0x3c, 0).unwrap();
        let desired = baseline.project_direct_actions(&[apply]).unwrap();
        let transaction =
            ApplyTransactionV1::stage(baseline, desired, vec![apply], vec![inverse]).unwrap();

        let apply_json = transaction.apply_plan().to_json().unwrap();
        let decoded_apply = ApplyPlanV1::from_json(&apply_json).unwrap();
        assert_eq!(&decoded_apply, transaction.apply_plan());
        let reconstructed = ApplyTransactionV1::from_apply_plan(&decoded_apply).unwrap();
        assert_eq!(reconstructed.state(), ApplyTransactionState::Staged);
        assert_eq!(reconstructed.apply_plan(), &decoded_apply);

        let rollback_json = transaction.rollback_plan().to_json().unwrap();
        let decoded_rollback = RollbackPlanV1::from_json(&rollback_json).unwrap();
        assert_eq!(&decoded_rollback, transaction.rollback_plan());
        let resumed = ApplyTransactionV1::resume_rollback(&decoded_rollback).unwrap();
        assert_eq!(resumed.state(), ApplyTransactionState::RollbackRequired);
        assert_eq!(resumed.apply_plan(), decoded_rollback.apply_plan());
        assert_eq!(resumed.rollback_plan(), &decoded_rollback);
    }

    #[test]
    fn durable_plan_tampering_and_unknown_fields_fail_closed() {
        let baseline = snapshot(0, 0, 0);
        let apply = DirectParameterAction::new(5, 0x3c, 40).unwrap();
        let inverse = DirectParameterAction::new(5, 0x3c, 0).unwrap();
        let desired = baseline.project_direct_actions(&[apply]).unwrap();
        let transaction =
            ApplyTransactionV1::stage(baseline, desired, vec![apply], vec![inverse]).unwrap();

        let mut wire: serde_json::Value =
            serde_json::from_slice(&transaction.apply_plan().to_json().unwrap()).unwrap();
        wire["plan_digest"] =
            serde_json::Value::String(format!("{DIGEST_PREFIX}{}", "0".repeat(64)));
        assert!(matches!(
            ApplyPlanV1::from_json(&serde_json::to_vec(&wire).unwrap()),
            Err(PlanCarrierError::BindingMismatch {
                field: "plan_digest",
                ..
            })
        ));

        let mut wire: serde_json::Value =
            serde_json::from_slice(&transaction.rollback_plan().to_json().unwrap()).unwrap();
        wire["unexpected"] = serde_json::Value::Bool(true);
        assert!(matches!(
            RollbackPlanV1::from_json(&serde_json::to_vec(&wire).unwrap()),
            Err(PlanCarrierError::Json(_))
        ));
    }
}
