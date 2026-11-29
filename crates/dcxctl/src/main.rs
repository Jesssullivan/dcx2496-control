//! Offline-by-default operator CLI. The explicit Darwin `live-control`
//! feature adds fixed-38400 discovery and complete typed control transactions.

#[cfg(all(feature = "live-control", target_os = "macos"))]
mod live_discovery;
#[cfg(all(feature = "live-control", target_os = "macos"))]
mod live_meter;

mod feedback_cli;
mod live_control;
mod profile_cli;
mod routing_cli;
mod write_cli;

use std::{
    error::Error,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use clap::{Args, Parser, Subcommand, ValueEnum};
use dcx_core::{
    LabProfileV1,
    discovery::QueryOnlyDiscovery,
    meter::MeterReadingV1,
    protocol::{self, DeviceId, DumpPart, MAX_FRAME_LEN, Query},
    rew::{self, MAX_REW_BYTES},
    routing::{InputSum, OutputSource},
};

const MAX_DECODE_FILE_BYTES: usize = MAX_FRAME_LEN * 4;
const MAX_PROFILE_FILE_BYTES: usize = 128 * 1024;

#[derive(Debug, Parser)]
#[command(name = "dcxctl", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Decode one complete offline frame into strict JSON.
    Decode(DecodeArgs),
    /// Construct a read-only query frame and print uppercase hexadecimal.
    Query {
        #[command(subcommand)]
        command: QueryCommand,
    },
    /// Inspect or validate the pure query-only discovery plan.
    Discovery {
        #[command(subcommand)]
        command: DiscoveryCommand,
    },
    /// Validate or compare strict versioned profiles; plan and verify a
    /// Legalab output profile chain (offline); live chain apply needs the
    /// non-default `typed-write-live` feature.
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
    /// Translate an offline Room EQ Wizard text export.
    Rew {
        #[command(subcommand)]
        command: RewCommand,
    },
    /// Snapshot, diff, explicitly apply, read back, or roll back complete state.
    Control {
        #[command(subcommand)]
        command: ControlCommand,
    },
    /// Offline static feedback suppression: import, inspect, plan O4 notches.
    Feedback {
        #[command(subcommand)]
        command: FeedbackCommand,
    },
    /// Offline closed MVP routing: O4/O5/O6 mutes, O3/O4 sources, input sum.
    Routing {
        #[command(subcommand)]
        command: RoutingCommand,
    },
    /// Typed parameter writes: show, dry-run plan, verify (offline); live
    /// apply/rollback need the non-default `typed-write-live` feature, which
    /// unattended builds never enable (attended use only).
    Write {
        #[command(subcommand)]
        command: WriteCommand,
    },
}

/// Write-policy limits. Each flag can only tighten its default.
#[derive(Debug, Args)]
struct WritePolicyArgs {
    /// Consent to an O3/O4 source change (the plan must also set `allow_routing`).
    #[arg(long)]
    allow_routing: bool,
    /// Consent to unmuting O1-O4 (the plan must also set `allow_unmute`).
    #[arg(long)]
    allow_unmute: bool,
    /// Consent to loosening an active high-pass: type change, off, or a lower
    /// corner (the plan must also set `allow_protection_change`).
    #[arg(long)]
    allow_protection_change: bool,
    /// Absolute output and input gain ceiling in dB, -15 through 0.
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    gain_ceiling_db: f64,
    /// Largest summed level rise per plan in dB (level gains, limiter
    /// thresholds, effective PEQ band gains), 0 through 3.
    #[arg(long, default_value_t = 3.0)]
    max_gain_step_db: f64,
    /// Largest number of direct-parameter actions in the one apply frame, 1 through 32.
    #[arg(long, default_value_t = 16)]
    max_actions: usize,
}

impl WritePolicyArgs {
    const fn to_policy(&self) -> write_cli::PolicyArgs {
        write_cli::PolicyArgs {
            allow_routing: self.allow_routing,
            allow_unmute: self.allow_unmute,
            allow_protection_change: self.allow_protection_change,
            gain_ceiling_db: self.gain_ceiling_db,
            max_gain_step_db: self.max_gain_step_db,
            max_actions: self.max_actions,
        }
    }
}

#[derive(Debug, Subcommand)]
enum WriteCommand {
    /// Model one captured output band and report the ordinary typed planner's diff without hardware.
    EqPreview {
        #[arg(long)]
        snapshot: PathBuf,
        #[arg(long)]
        proposal: PathBuf,
    },
    /// Decode every reviewed typed field of a saved snapshot (read-only).
    Show {
        /// Include the estimated PEQ curve for each captured output.
        #[arg(long)]
        eq_curves: bool,
        /// Complete raw `SnapshotV1` produced by `control snapshot`.
        #[arg(long)]
        snapshot: PathBuf,
    },
    /// Dry run: encode, check, and order a `dcx.write-plan/v1`; print the
    /// exact frame bytes plus the apply and rollback carriers. Opens no device.
    Plan {
        /// Baseline `SnapshotV1` the plan is computed against.
        #[arg(long)]
        snapshot: PathBuf,
        /// Strict `dcx.write-plan/v1` document.
        #[arg(long)]
        plan: PathBuf,
        #[command(flatten)]
        policy: WritePolicyArgs,
    },
    /// Offline gate: exit non-zero unless every written value appears at its
    /// dump location, nothing else changed, and the readback equals desired.
    Verify {
        /// Strict raw `ApplyPlanV1` (the `apply_plan` of `write plan`).
        #[arg(long)]
        plan: PathBuf,
        /// Complete `SnapshotV1` read back after the apply.
        #[arg(long)]
        readback: PathBuf,
    },
    /// Rebuild the carrier from its write plan under the same policy flags,
    /// require it to match exactly, then run the `control apply` transaction
    /// (fresh baseline, one frame, readback). Exits non-zero unless verified.
    /// Not in any shipped binary: needs the `typed-write-live` feature.
    #[cfg(all(feature = "typed-write-live", target_os = "macos"))]
    Apply {
        /// Exact Darwin FTDI callout node; ports are never enumerated.
        #[arg(long)]
        tty: PathBuf,
        /// Expected DCX device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
        /// The strict `dcx.write-plan/v1` document the carrier was planned from.
        #[arg(long)]
        write_plan: PathBuf,
        /// Strict raw `ApplyPlanV1` (the `apply_plan` of `write plan`).
        #[arg(long)]
        plan: PathBuf,
        #[command(flatten)]
        policy: WritePolicyArgs,
    },
    /// Re-check one rollback carrier (exact reverse, never O5/O6), then run
    /// `control rollback`. Restores baseline mutes and levels without
    /// consent flags. Exits non-zero unless the baseline is restored.
    /// Not in any shipped binary: needs the `typed-write-live` feature.
    #[cfg(all(feature = "typed-write-live", target_os = "macos"))]
    Rollback {
        /// Exact Darwin FTDI callout node; ports are never enumerated.
        #[arg(long)]
        tty: PathBuf,
        /// Expected DCX device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
        /// Strict `RollbackPlanV1` (the `rollback_plan` of `write plan`).
        #[arg(long)]
        plan: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Switch {
    On,
    Off,
}

impl Switch {
    const fn muted(self) -> bool {
        matches!(self, Self::On)
    }
}

/// The reserved O5/O6 mutes accept only `on`; the core carrier refuses any
/// O5/O6 unmute on every lane as well.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum ReserveMute {
    On,
}

impl ReserveMute {
    const fn muted(self) -> bool {
        matches!(self, Self::On)
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum InputSumArg {
    Off,
    APlusB,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum SourceArg {
    A,
    B,
    C,
    Sum,
}

impl SourceArg {
    const fn source(self) -> OutputSource {
        match self {
            Self::A => OutputSource::A,
            Self::B => OutputSource::B,
            Self::C => OutputSource::C,
            Self::Sum => OutputSource::Sum,
        }
    }
}

#[derive(Debug, Subcommand)]
enum RoutingCommand {
    /// Bind routing targets into a staged `dcx.desired-routing/v1` for `control diff`.
    ///
    /// Actions are ordered mutes, input sum, then O4 and O3 sources; rollback
    /// is the exact reverse. Unset targets are left untouched.
    DesiredProfile {
        /// Stable operator-facing profile identity.
        #[arg(long)]
        profile_id: String,
        /// Stable operator-facing profile revision.
        #[arg(long)]
        revision: String,
        /// The ruling's MVP routing: O5/O6 muted, input sum A+B, O4 from C, O3 from SUM.
        #[arg(
            long,
            conflicts_with_all = ["o4_mute", "o5_mute", "o6_mute", "input_sum", "o4_source", "o3_source"]
        )]
        mvp: bool,
        /// O4 mute.
        #[arg(long, value_enum)]
        o4_mute: Option<Switch>,
        /// O5 mute: `on` only. O5 and O6 are never unmuted.
        #[arg(long, value_enum)]
        o5_mute: Option<ReserveMute>,
        /// O6 mute: `on` only. O5 and O6 are never unmuted.
        #[arg(long, value_enum)]
        o6_mute: Option<ReserveMute>,
        /// Setup input sum: off or A+B only.
        #[arg(long, value_enum)]
        input_sum: Option<InputSumArg>,
        /// O4 source.
        #[arg(long, value_enum)]
        o4_source: Option<SourceArg>,
        /// O3 source.
        #[arg(long, value_enum)]
        o3_source: Option<SourceArg>,
    },
    /// Decode the reviewed routing fields from a saved snapshot (read-only).
    Inspect {
        /// Complete raw `SnapshotV1` produced by `control snapshot`.
        #[arg(long)]
        snapshot: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum FeedbackCommand {
    /// Import a ring-out frequency list or REW Generic EQ export as a measurement.
    Import {
        /// Ring-out list: one `<frequency_hz>[,<level_db>]` per line.
        #[arg(long, conflicts_with = "rew", required_unless_present = "rew")]
        frequency_list: Option<PathBuf>,
        /// REW Generic EQ export whose enabled peaking cuts are the peaks.
        #[arg(
            long,
            conflicts_with = "frequency_list",
            required_unless_present = "frequency_list"
        )]
        rew: Option<PathBuf>,
        /// Explicit physical DCX output; the planner accepts only O4.
        #[arg(long)]
        target_output: u8,
    },
    /// Decode one output's PEQ bank from a saved snapshot (read-only).
    Inspect {
        /// Complete raw `SnapshotV1` produced by `control snapshot`.
        #[arg(long)]
        snapshot: PathBuf,
        /// Physical DCX output, 1 through 6.
        #[arg(long)]
        target_output: u8,
    },
    /// Plan bounded static O4 notches above the operator's active bands.
    Plan {
        /// Measurement produced by `feedback import`.
        #[arg(long)]
        measurement: PathBuf,
        /// Baseline `SnapshotV1` the plan is computed against.
        #[arg(long)]
        snapshot: PathBuf,
        /// Receipt of the plan last applied to O4, so its bands are reused.
        #[arg(long)]
        prior_plan: Option<PathBuf>,
        /// Maximum notches, 1 through 9.
        #[arg(long, default_value_t = 4)]
        max_notches: u8,
        /// Deepest cut in dB, -15 through -1.
        #[arg(long, default_value_t = -12.0, allow_negative_numbers = true)]
        max_cut_db: f64,
        /// Permit enabling PEQ while operator bands exist but PEQ is off.
        #[arg(long)]
        allow_enable_operator_bands: bool,
    },
    /// Bind a notch plan into a staged `dcx.desired-profile/v2` for `control diff`.
    DesiredProfile {
        /// Notch plan produced by `feedback plan`.
        #[arg(long)]
        plan: PathBuf,
        /// Stable operator-facing profile identity.
        #[arg(long)]
        profile_id: String,
        /// Stable operator-facing profile revision.
        #[arg(long)]
        revision: String,
    },
}

#[derive(Debug, Args)]
struct DecodeArgs {
    /// Hexadecimal frame. Whitespace, `_`, `:`, and `-` separators are ignored.
    #[arg(long, conflicts_with = "file", required_unless_present = "file")]
    hex: Option<String>,
    /// Raw binary or ASCII-hex fixture file.
    #[arg(long, conflicts_with = "hex", required_unless_present = "hex")]
    file: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, Subcommand)]
enum QueryCommand {
    /// Construct the broadcast discovery query.
    Search,
    /// Construct a single-device ping query.
    Ping { device: u8 },
    /// Construct a request for one state-dump part.
    Dump {
        device: u8,
        #[arg(value_enum)]
        part: PartArg,
    },
}

#[derive(Debug, Subcommand)]
enum DiscoveryCommand {
    /// Print the exact offline 115200-then-38400 search plan.
    Plan {
        /// Reviewed DCX profile device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
    },
    /// Validate one offline 26-byte response against an expected address.
    ValidateResponse {
        file: PathBuf,
        /// Reviewed DCX profile device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
    },
    /// Validate and decode one offline 25-byte meter reply.
    ValidateMeter {
        file: PathBuf,
        /// Reviewed DCX profile device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
    },
    /// Run one DCX Search and nine repeats at the MVP 38400 binding.
    #[cfg(all(feature = "live-control", target_os = "macos"))]
    LiveSearch {
        /// Exact Darwin FTDI callout node; ports are never enumerated.
        #[arg(long)]
        tty: PathBuf,
        /// Expected DCX device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
    },
    /// Read-only: one Search identity, then ten meter queries 500 ms apart.
    ///
    /// Issues no remote-mode, parameter, or other write besides the fixed
    /// Search and meter query frames.
    #[cfg(all(feature = "live-control", target_os = "macos"))]
    LiveMeter {
        /// Exact Darwin FTDI callout node; ports are never enumerated.
        #[arg(long)]
        tty: PathBuf,
        /// Expected DCX device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PartArg {
    Part0,
    Part1,
}

/// Chain policy. The level limits can only tighten their hard bounds (3 dB
/// step, 0 dB ceiling, 32 actions); `--allow-protection-change` is the one
/// consent.
#[derive(Debug, Args)]
struct ChainPolicyFlags {
    /// Consent to loosening an active high-pass or low-pass: type change,
    /// off, or a corner moved outward (set in every step's write plan too).
    #[arg(long)]
    allow_protection_change: bool,
    /// Output gain ceiling in dB, -15 through 0.
    #[arg(long, default_value_t = 0.0, allow_negative_numbers = true)]
    gain_ceiling_db: f64,
    /// Largest summed level rise per transaction in dB, 0 through 3.
    #[arg(long, default_value_t = 3.0)]
    max_gain_step_db: f64,
    /// Largest number of direct-parameter actions per frame, 1 through 32.
    #[arg(long, default_value_t = 16)]
    max_actions: usize,
}

impl ChainPolicyFlags {
    const fn to_policy(&self) -> profile_cli::ChainPolicyArgs {
        profile_cli::ChainPolicyArgs {
            allow_protection_change: self.allow_protection_change,
            gain_ceiling_db: self.gain_ceiling_db,
            max_gain_step_db: self.max_gain_step_db,
            max_actions: self.max_actions,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum VocalPeqChoice {
    Room,
    Neutral,
}

#[derive(Debug, Subcommand)]
enum ProfileCommand {
    /// List reviewed controls by DCX input or shared output bus. Offline.
    Capabilities {
        /// Filter to Setup, A, B, C, SUM or O1 through O6.
        #[arg(long)]
        lane: Option<String>,
    },
    /// Full bulk read for an independently approved exact target. No parameter writes.
    #[cfg(all(feature = "live-control", target_os = "macos"))]
    RoomRefresh {
        #[arg(long)]
        expectation: PathBuf,
        /// SHA-256 binding of the exact independently approved expectation bytes.
        #[arg(long)]
        expectation_digest: String,
        /// Exact configured callout; no port enumeration.
        #[arg(long)]
        tty: PathBuf,
        #[arg(long)]
        expected_device: u8,
    },
    /// Strictly validate an approved room expectation without a device read.
    RoomValidate {
        #[arg(long)]
        expectation: PathBuf,
    },
    /// Compare O4 vocal PEQ offline against a complete saved practice-room snapshot.
    RoomCompareVocal {
        /// Approved Legalab practice-room expectation.
        #[arg(long)]
        expectation: PathBuf,
        /// Complete snapshot matching that expectation.
        #[arg(long)]
        snapshot: PathBuf,
        /// Original room PEQ or an unqualified neutral rehearsal comparison.
        #[arg(long, value_enum)]
        target: VocalPeqChoice,
    },
    /// Offline room gate against an explicitly approved whole-device image.
    RoomVerify {
        /// Strict dcx.room-expectation/v1 or v2 document, never generated by
        /// capture. A v1 file is approved by its binding. A v2 file validates
        /// for a helper binding only when it is marked approved.
        #[arg(long)]
        expectation: PathBuf,
        /// Complete current snapshot.
        #[arg(long)]
        snapshot: PathBuf,
    },
    /// Parse and validate a strict complete-sink profile.
    Validate { file: PathBuf },
    /// Emit a stable semantic diff between two valid profiles.
    Diff { baseline: PathBuf, desired: PathBuf },
    /// Prove the profile can cross the offline apply-readiness gate.
    ApplyReady {
        file: PathBuf,
        /// SHA-256 of the exact reviewed profile representation.
        #[arg(long)]
        profile_digest: String,
    },
    /// Dry run: the ordered chain of budgeted `write apply` transactions that
    /// moves one output from a snapshot to a Legalab `DcxOutputProfileV1`
    /// (PEQ, gain and crossover only), each with its predicted digest and
    /// exact rollback. Opens no device.
    Plan {
        /// Strict `legalab.dcx-output-profile/v1` document.
        #[arg(long)]
        profile: PathBuf,
        /// Baseline `SnapshotV1` the chain starts from.
        #[arg(long)]
        snapshot: PathBuf,
        #[command(flatten)]
        policy: ChainPolicyFlags,
    },
    /// Offline gate: exit non-zero unless every reviewed profiled field of
    /// the snapshot matches the profile.
    Verify {
        /// Strict `legalab.dcx-output-profile/v1` document.
        #[arg(long)]
        profile: PathBuf,
        /// Complete `SnapshotV1` (a snapshot or a readback).
        #[arg(long)]
        snapshot: PathBuf,
    },
    /// Re-plan the chain, require the reviewed chain id, then run each step
    /// as one `write apply` transaction, stopping at the first step that does
    /// not verify. Exits non-zero unless every run step verified.
    /// Not in any shipped binary: needs the `typed-write-live` feature.
    #[cfg(all(feature = "typed-write-live", target_os = "macos"))]
    Apply {
        /// Exact Darwin FTDI callout node; ports are never enumerated.
        #[arg(long)]
        tty: PathBuf,
        /// Expected DCX device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
        /// Strict `legalab.dcx-output-profile/v1` document.
        #[arg(long)]
        profile: PathBuf,
        /// The baseline `SnapshotV1` the reviewed chain was planned from.
        #[arg(long)]
        snapshot: PathBuf,
        /// The reviewed `chain_id` of `profile plan`.
        #[arg(long)]
        chain_id: String,
        /// First step to run (1-based); its baseline must be the live state.
        #[arg(long, default_value_t = 1)]
        from_step: usize,
        /// Last step to run; default the chain's last.
        #[arg(long)]
        to_step: Option<usize>,
        #[command(flatten)]
        policy: ChainPolicyFlags,
    },
}

#[derive(Debug, Subcommand)]
enum RewCommand {
    /// Parse and quantize one REW Generic EQ text export.
    Import {
        file: PathBuf,
        /// Explicit physical DCX output, 1 through 6.
        #[arg(long)]
        target_output: u8,
    },
    /// Map one enabled REW filter into one explicit DCX output PEQ slot.
    PlanSlot {
        file: PathBuf,
        /// Explicit physical DCX output, 1 through 6.
        #[arg(long)]
        target_output: u8,
        /// Original enabled REW filter index.
        #[arg(long)]
        filter_index: u8,
        /// Explicit destination PEQ slot, 1 through 9.
        #[arg(long)]
        peq_slot: u8,
    },
    /// Emit one digest-bound desired profile for Logic staging and control diff.
    DesiredProfile {
        file: PathBuf,
        /// Stable operator-facing profile identity.
        #[arg(long)]
        profile_id: String,
        /// Stable operator-facing profile revision.
        #[arg(long)]
        revision: String,
        /// Explicit physical DCX output; the current vertical slice requires O1.
        #[arg(long)]
        target_output: u8,
        /// Original enabled REW filter index.
        #[arg(long)]
        filter_index: u8,
        /// Explicit destination slot; the current vertical slice requires PEQ9.
        #[arg(long)]
        peq_slot: u8,
    },
}

#[derive(Debug, Subcommand)]
enum ControlCommand {
    /// Discard pending input and issue one typed `ReceiveDirect` recovery command.
    #[cfg(all(feature = "live-control", target_os = "macos"))]
    RecoverReceiveDirect {
        /// Exact Darwin FTDI callout node; ports are never enumerated.
        #[arg(long)]
        tty: PathBuf,
        /// Expected DCX device address encoded into the recovery command.
        #[arg(long)]
        expected_device: u8,
    },
    /// Capture ten validated identities plus exact Dump0 and Dump1.
    #[cfg(all(feature = "live-control", target_os = "macos"))]
    Snapshot {
        /// Exact Darwin FTDI callout node; ports are never enumerated.
        #[arg(long)]
        tty: PathBuf,
        /// Expected DCX device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
    },
    /// Bind one strict desired profile to snapshot, apply, and rollback plans.
    Diff {
        /// Complete raw `SnapshotV1` produced by `control snapshot`.
        #[arg(long)]
        snapshot: PathBuf,
        /// Staged `dcx.desired-profile/v1` (O1/PEQ9), `/v2` (one output's PEQ
        /// bank), or `dcx.desired-routing/v1` (closed MVP routing).
        #[arg(long)]
        profile: PathBuf,
    },
    /// Offline gate: exit non-zero if a readback changed any byte outside the
    /// plan's projected addresses and touched dump trailers.
    VerifyContainment {
        /// Strict raw `ApplyPlanV1` produced by `control diff`.
        #[arg(long)]
        plan: PathBuf,
        /// Complete `SnapshotV1` read back after `control apply`.
        #[arg(long)]
        readback: PathBuf,
    },
    /// Verify the live baseline, apply one strict plan, and read back completely.
    #[cfg(all(feature = "live-control", target_os = "macos"))]
    Apply {
        /// Exact Darwin FTDI callout node; ports are never enumerated.
        #[arg(long)]
        tty: PathBuf,
        /// Expected DCX device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
        /// Strict raw `ApplyPlanV1` produced by `control diff`.
        #[arg(long)]
        plan: PathBuf,
    },
    /// Capture a fresh complete state document for explicit readback.
    #[cfg(all(feature = "live-control", target_os = "macos"))]
    Readback {
        /// Exact Darwin FTDI callout node; ports are never enumerated.
        #[arg(long)]
        tty: PathBuf,
        /// Expected DCX device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
    },
    /// Execute one strict inverse plan and verify complete baseline equality.
    #[cfg(all(feature = "live-control", target_os = "macos"))]
    Rollback {
        /// Exact Darwin FTDI callout node; ports are never enumerated.
        #[arg(long)]
        tty: PathBuf,
        /// Expected DCX device address, 0 through 15.
        #[arg(long)]
        expected_device: u8,
        /// Strict standalone `RollbackPlanV1` produced by `control diff`.
        #[arg(long)]
        plan: PathBuf,
    },
}

fn main() -> Result<(), Box<dyn Error>> {
    match Cli::parse().command {
        Command::Decode(args) => decode(args)?,
        Command::Query { command } => query(command)?,
        Command::Discovery { command } => discovery(command)?,
        Command::Profile { command } => profile(command)?,
        Command::Rew { command } => rew(command)?,
        Command::Control { command } => control(command)?,
        Command::Feedback { command } => feedback(command)?,
        Command::Routing { command } => routing(command)?,
        Command::Write { command } => write(command)?,
    }
    Ok(())
}

fn write(command: WriteCommand) -> Result<(), Box<dyn Error>> {
    match command {
        WriteCommand::EqPreview { snapshot, proposal } => {
            write_cli::eq_preview(&snapshot, &proposal)
        }
        WriteCommand::Show {
            snapshot,
            eq_curves,
        } => write_cli::show(&snapshot, eq_curves),
        WriteCommand::Plan {
            snapshot,
            plan,
            policy,
        } => write_cli::plan(&snapshot, &plan, &policy.to_policy()),
        WriteCommand::Verify { plan, readback } => {
            if write_cli::verify(&plan, &readback)? {
                Ok(())
            } else {
                std::process::exit(1)
            }
        }
        #[cfg(all(feature = "typed-write-live", target_os = "macos"))]
        WriteCommand::Apply {
            tty,
            expected_device,
            write_plan,
            plan,
            policy,
        } => write_cli::apply(
            tty,
            expected_device,
            &write_plan,
            &plan,
            &policy.to_policy(),
        ),
        #[cfg(all(feature = "typed-write-live", target_os = "macos"))]
        WriteCommand::Rollback {
            tty,
            expected_device,
            plan,
        } => write_cli::rollback(tty, expected_device, &plan),
    }
}

fn routing(command: RoutingCommand) -> Result<(), Box<dyn Error>> {
    match command {
        RoutingCommand::DesiredProfile {
            profile_id,
            revision,
            mvp,
            o4_mute,
            o5_mute,
            o6_mute,
            input_sum,
            o4_source,
            o3_source,
        } => routing_cli::desired_profile(
            &routing_cli::Targets {
                mvp,
                o4_mute: o4_mute.map(Switch::muted),
                o5_mute: o5_mute.map(ReserveMute::muted),
                o6_mute: o6_mute.map(ReserveMute::muted),
                input_sum: input_sum.map(|sum| match sum {
                    InputSumArg::Off => InputSum::Off,
                    InputSumArg::APlusB => InputSum::APlusB,
                }),
                o4_source: o4_source.map(SourceArg::source),
                o3_source: o3_source.map(SourceArg::source),
            },
            profile_id,
            revision,
        ),
        RoutingCommand::Inspect { snapshot } => routing_cli::inspect(&snapshot),
    }
}

fn feedback(command: FeedbackCommand) -> Result<(), Box<dyn Error>> {
    match command {
        FeedbackCommand::Import {
            frequency_list,
            rew,
            target_output,
        } => {
            let input = match (&frequency_list, &rew) {
                (Some(path), None) => feedback_cli::MeasurementInput::FrequencyList(path),
                (None, Some(path)) => feedback_cli::MeasurementInput::Rew(path),
                _ => unreachable!("clap enforces exactly one input"),
            };
            feedback_cli::import(&input, target_output)
        }
        FeedbackCommand::Inspect {
            snapshot,
            target_output,
        } => feedback_cli::inspect(&snapshot, target_output),
        FeedbackCommand::Plan {
            measurement,
            snapshot,
            prior_plan,
            max_notches,
            max_cut_db,
            allow_enable_operator_bands,
        } => feedback_cli::plan(&feedback_cli::PlanOptions {
            measurement: &measurement,
            snapshot: &snapshot,
            prior_plan: prior_plan.as_deref(),
            max_notches,
            max_cut_db,
            allow_enable_operator_bands,
        }),
        FeedbackCommand::DesiredProfile {
            plan,
            profile_id,
            revision,
        } => feedback_cli::desired_profile(&plan, profile_id, revision),
    }
}

fn control(command: ControlCommand) -> Result<(), Box<dyn Error>> {
    match command {
        #[cfg(all(feature = "live-control", target_os = "macos"))]
        ControlCommand::RecoverReceiveDirect {
            tty,
            expected_device,
        } => live_control::recover_receive_direct(tty, expected_device),
        #[cfg(all(feature = "live-control", target_os = "macos"))]
        ControlCommand::Snapshot {
            tty,
            expected_device,
        }
        | ControlCommand::Readback {
            tty,
            expected_device,
        } => live_control::capture(tty, expected_device),
        ControlCommand::Diff { snapshot, profile } => live_control::diff(&snapshot, &profile),
        ControlCommand::VerifyContainment { plan, readback } => {
            if live_control::verify_containment(&plan, &readback)? {
                Ok(())
            } else {
                std::process::exit(1)
            }
        }
        #[cfg(all(feature = "live-control", target_os = "macos"))]
        ControlCommand::Apply {
            tty,
            expected_device,
            plan,
        } => live_control::apply(tty, expected_device, &plan),
        #[cfg(all(feature = "live-control", target_os = "macos"))]
        ControlCommand::Rollback {
            tty,
            expected_device,
            plan,
        } => live_control::rollback(tty, expected_device, &plan),
    }
}

fn discovery(command: DiscoveryCommand) -> Result<(), Box<dyn Error>> {
    match command {
        DiscoveryCommand::Plan { expected_device } => {
            let expected_device = DeviceId::new(expected_device)?;
            let mut discovery = QueryOnlyDiscovery::new(expected_device);
            let primary = discovery.current_attempt().expect("new plan has primary");
            discovery.timeout_current()?;
            let fallback = discovery
                .current_attempt()
                .expect("primary timeout has one fallback");
            let receipt = serde_json::json!({
                "mode": "offline_query_only",
                "expected_device": expected_device,
                "attempts": [
                    {
                        "kind": primary.kind(),
                        "settings": primary.settings(),
                        "query_hex": hex::encode_upper(primary.query().encode()?),
                    },
                    {
                        "kind": fallback.kind(),
                        "settings": fallback.settings(),
                        "query_hex": hex::encode_upper(fallback.query().encode()?),
                    },
                ],
                "transport_opened": false,
            });
            println!("{}", serde_json::to_string_pretty(&receipt)?);
        }
        DiscoveryCommand::ValidateResponse {
            file,
            expected_device,
        } => {
            let bytes = decode_fixture(&read_bounded(
                &file,
                MAX_DECODE_FILE_BYTES,
                "search response fixture",
            )?)?;
            let mut discovery = QueryOnlyDiscovery::new(DeviceId::new(expected_device)?);
            let response = discovery.accept_candidates(&[&bytes])?;
            println!("{}", serde_json::to_string_pretty(&response)?);
        }
        DiscoveryCommand::ValidateMeter {
            file,
            expected_device,
        } => {
            let bytes = decode_fixture(&read_bounded(
                &file,
                MAX_DECODE_FILE_BYTES,
                "meter response fixture",
            )?)?;
            let reading = MeterReadingV1::parse(&bytes, DeviceId::new(expected_device)?)?;
            println!("{}", serde_json::to_string_pretty(&reading)?);
        }
        #[cfg(all(feature = "live-control", target_os = "macos"))]
        DiscoveryCommand::LiveSearch {
            tty,
            expected_device,
        } => live_discovery::run(tty, expected_device)?,
        #[cfg(all(feature = "live-control", target_os = "macos"))]
        DiscoveryCommand::LiveMeter {
            tty,
            expected_device,
        } => live_meter::run(tty, expected_device)?,
    }
    Ok(())
}

fn decode(args: DecodeArgs) -> Result<(), Box<dyn Error>> {
    let bytes = match (args.hex, args.file) {
        (Some(text), None) => decode_hex(&text)?,
        (None, Some(path)) => decode_fixture(&read_bounded(
            &path,
            MAX_DECODE_FILE_BYTES,
            "decode fixture",
        )?)?,
        _ => unreachable!("clap enforces exactly one input"),
    };
    let message = protocol::parse_frame(&bytes)?;
    let decoded = protocol::decode(message)?;
    println!("{}", serde_json::to_string_pretty(&decoded)?);
    Ok(())
}

fn query(command: QueryCommand) -> Result<(), Box<dyn Error>> {
    let query = match command {
        QueryCommand::Search => Query::Search,
        QueryCommand::Ping { device } => Query::Ping(DeviceId::new(device)?),
        QueryCommand::Dump { device, part } => Query::Dump {
            device: DeviceId::new(device)?,
            part: match part {
                PartArg::Part0 => DumpPart::Part0,
                PartArg::Part1 => DumpPart::Part1,
            },
        },
    };
    println!("{}", hex::encode_upper(query.encode()?));
    Ok(())
}

fn profile(command: ProfileCommand) -> Result<(), Box<dyn Error>> {
    match command {
        ProfileCommand::Capabilities { lane } => {
            let mut catalog = dcx_core::channel_capabilities::catalog();
            if let Some(lane) = lane {
                catalog
                    .channels
                    .retain(|channel| channel.lane.eq_ignore_ascii_case(&lane));
                if catalog.channels.is_empty() {
                    return Err(format!("unknown DCX lane {lane}").into());
                }
            }
            println!("{}", serde_json::to_string_pretty(&catalog)?);
        }
        #[cfg(all(feature = "live-control", target_os = "macos"))]
        ProfileCommand::RoomRefresh {
            expectation,
            expectation_digest,
            tty,
            expected_device,
        } => {
            if !profile_cli::refresh_room(&expectation, &expectation_digest, tty, expected_device)?
            {
                std::process::exit(1)
            }
        }
        ProfileCommand::RoomValidate { expectation } => profile_cli::validate_room(&expectation)?,
        ProfileCommand::RoomCompareVocal {
            expectation,
            snapshot,
            target,
        } => profile_cli::compare_vocal(&expectation, &snapshot, target)?,
        ProfileCommand::RoomVerify {
            expectation,
            snapshot,
        } => {
            if !profile_cli::verify_room(&expectation, &snapshot)? {
                std::process::exit(1)
            }
        }
        ProfileCommand::Validate { file } => {
            let profile = load_profile(&file)?;
            println!("{}", serde_json::to_string_pretty(&profile)?);
        }
        ProfileCommand::Diff { baseline, desired } => {
            let baseline = load_profile(&baseline)?;
            let desired = load_profile(&desired)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&baseline.diff(&desired)?)?
            );
        }
        ProfileCommand::ApplyReady {
            file,
            profile_digest,
        } => {
            let profile = load_profile(&file)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&profile.binding_for_apply(&profile_digest)?)?
            );
        }
        ProfileCommand::Plan {
            profile,
            snapshot,
            policy,
        } => profile_cli::plan(&profile, &snapshot, &policy.to_policy())?,
        ProfileCommand::Verify { profile, snapshot } => {
            if !profile_cli::verify(&profile, &snapshot)? {
                std::process::exit(1)
            }
        }
        #[cfg(all(feature = "typed-write-live", target_os = "macos"))]
        ProfileCommand::Apply {
            tty,
            expected_device,
            profile,
            snapshot,
            chain_id,
            from_step,
            to_step,
            policy,
        } => profile_cli::apply(
            &profile_cli::ApplyArgs {
                tty,
                expected_device,
                profile: &profile,
                snapshot: &snapshot,
                chain_id: &chain_id,
                from_step,
                to_step,
            },
            &policy.to_policy(),
        )?,
    }
    Ok(())
}

fn rew(command: RewCommand) -> Result<(), Box<dyn Error>> {
    match command {
        RewCommand::Import {
            file,
            target_output,
        } => {
            let report = load_rew_report(&file, target_output)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        RewCommand::PlanSlot {
            file,
            target_output,
            filter_index,
            peq_slot,
        } => {
            let report = load_rew_report(&file, target_output)?;
            let plan = report.map_filter_to_slot(filter_index, peq_slot)?;
            println!("{}", serde_json::to_string_pretty(&plan)?);
        }
        RewCommand::DesiredProfile {
            file,
            profile_id,
            revision,
            target_output,
            filter_index,
            peq_slot,
        } => {
            let report = load_rew_report(&file, target_output)?;
            let document = report.map_filter_to_slot(filter_index, peq_slot)?;
            let profile = rew::DesiredPeqProfileV1::new(profile_id, revision, document)?;
            println!("{}", serde_json::to_string_pretty(&profile)?);
        }
    }
    Ok(())
}

fn load_rew_report(
    path: &Path,
    target_output: u8,
) -> Result<rew::RewImportReportV1, Box<dyn Error>> {
    let bytes = read_bounded(path, MAX_REW_BYTES, "REW export")?;
    Ok(rew::import_rew(
        std::str::from_utf8(&bytes)?,
        target_output,
    )?)
}

fn load_profile(path: &Path) -> Result<LabProfileV1, Box<dyn Error>> {
    Ok(LabProfileV1::from_json(&read_bounded(
        path,
        MAX_PROFILE_FILE_BYTES,
        "profile",
    )?)?)
}

fn decode_fixture(bytes: &[u8]) -> Result<Vec<u8>, Box<dyn Error>> {
    if bytes
        .iter()
        .all(|byte| byte.is_ascii_hexdigit() || byte.is_ascii_whitespace() || b"_:-".contains(byte))
    {
        Ok(decode_hex(std::str::from_utf8(bytes)?)?)
    } else {
        if bytes.len() > MAX_FRAME_LEN {
            return Err(input_too_large("binary frame", bytes.len(), MAX_FRAME_LEN).into());
        }
        Ok(bytes.to_vec())
    }
}

fn decode_hex(text: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    if text.len() > MAX_DECODE_FILE_BYTES {
        return Err(input_too_large("hex frame", text.len(), MAX_DECODE_FILE_BYTES).into());
    }
    let compact: String = text
        .chars()
        .filter(|character| !character.is_ascii_whitespace() && !"_:-".contains(*character))
        .collect();
    let bytes = hex::decode(compact)?;
    if bytes.len() > MAX_FRAME_LEN {
        return Err(input_too_large("decoded frame", bytes.len(), MAX_FRAME_LEN).into());
    }
    Ok(bytes)
}

fn read_bounded(path: &Path, maximum: usize, kind: &str) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    if file.metadata()?.len() > maximum as u64 {
        return Err(input_too_large(kind, maximum.saturating_add(1), maximum));
    }
    let mut bytes = Vec::new();
    file.take(maximum as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > maximum {
        return Err(input_too_large(kind, bytes.len(), maximum));
    }
    Ok(bytes)
}

fn input_too_large(kind: &str, actual: usize, maximum: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{kind} has {actual} bytes; maximum is {maximum}"),
    )
}
