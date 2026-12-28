//! Pure, deterministic building blocks for DCX2496 control.
//!
//! This crate deliberately performs no serial, MIDI, filesystem, network, or
//! clock I/O. Callers must supply bytes, profiles, timestamps, and entropy.

pub mod channel_capabilities;
pub mod discovery;
pub mod eq_proposal;
pub mod feedback;
pub mod layout;
pub mod meter;
pub mod output_profile;
pub mod peq_bank;
pub mod profile;
pub mod protocol;
pub mod rew;
pub mod room_verification;
pub mod routing;
pub mod snapshot;
pub mod typed_write;

pub use profile::{LabProfileV1, ProfileBinding, ProfileDiff, ProfileError};
pub use protocol::{
    DecodedMessage, DirectParameterAction, DirectParameterCommand, Message, ProtocolError, Query,
    RemoteMode, RemoteModeCommand, SearchResponse26,
};
pub use rew::{
    DirectPeqSlotPlanV1, RewImportReportV1, RewMappingError, RewParseError,
    map_filter_to_output_slot,
};
pub use snapshot::{
    ALLOWED_DEVICE_MOVES, AllowedDeviceMove, ApplyPlanError, ApplyPlanV1, ApplyTransactionError,
    ApplyTransactionState, ApplyTransactionV1, ByteChangeV1, DeviceMoveV1, LIMITER_LINK_RULE,
    LinkedChangeV1, LinkedPrediction, PlanCarrierError, ReadbackVerificationV1, RollbackPlanV1,
    SnapshotDiffError, SnapshotDiffV1, SnapshotError, SnapshotProjectionError, SnapshotSection,
    SnapshotSectionChange, SnapshotV1,
};
