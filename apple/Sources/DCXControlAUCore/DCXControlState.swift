import DCXLogicBridge
import Foundation

/// Staged desired state carried in a Logic project. A v1 desired profile keeps
/// the exact `dcx.logic-project-state/v1` bytes existing projects hold; a v2
/// desired profile is `dcx.logic-project-state/v2` and may carry the notch
/// plan summary it was staged from, so recall can list the planned notches.
public struct StagedProjectStateV1: Codable, Equatable, Sendable {
    public static let schemaVersion = "dcx.logic-project-state/v1"
    public static let v2SchemaVersion = "dcx.logic-project-state/v2"

    public let schemaVersion: String
    public let target: DCXTargetReference
    public let desired: DesiredProfile
    public let notchPlan: NotchPlanSummaryV1?

    public init(target: DCXTargetReference, desired: DesiredProfileV1) {
        self.init(target: target, desired: .v1(desired))
    }

    public init(target: DCXTargetReference, desired: DesiredProfile, notchPlan: NotchPlanSummaryV1? = nil) {
        switch desired {
        case .v1: schemaVersion = Self.schemaVersion
        case .v2: schemaVersion = Self.v2SchemaVersion
        }
        self.target = target
        self.desired = desired
        self.notchPlan = notchPlan
    }

    public func validate() throws {
        try target.validate()
        try desired.validate()
        switch desired {
        case .v1:
            guard schemaVersion == Self.schemaVersion, notchPlan == nil else {
                throw BridgeValidationError.invalidProfile("unsupported Logic project-state schema")
            }
        case let .v2(profile):
            guard schemaVersion == Self.v2SchemaVersion else {
                throw BridgeValidationError.invalidProfile("unsupported Logic project-state schema")
            }
            try notchPlan?.requireStaged(by: profile)
        }
    }

    /// A staged notch plan is valid only against the snapshot it was planned
    /// from; previewing it against any other baseline requires replanning.
    public func admitsBaseline(_ digest: String) -> Bool {
        if case let .v2(profile) = desired, profile.profileID == O4EqualizerBank.profileID {
            return profile.revision == digest
        }
        return notchPlan.map { $0.baselineSnapshotDigest == digest } ?? true
    }
}

/// Complete state persisted in Logic's AU full-state dictionary. Restoring this
/// value is a pure model operation: it never creates an App Group client or
/// contacts the helper, child process, serial device, or render path.
public struct DCXControlPersistedStateV1: Codable, Equatable, Sendable {
    public static let schemaVersion = "dcx.logic-control-state/v1"

    public let schemaVersion: String
    public let projectState: StagedProjectStateV1?
    public let currentSnapshot: SnapshotV1?
    public let diff: SemanticDiff?
    public let transactionID: String?
    public let rollbackBaseline: SnapshotV1?
    public let deviceStateUncertain: Bool

    public init(
        projectState: StagedProjectStateV1?,
        currentSnapshot: SnapshotV1?,
        diff: SemanticDiff?,
        transactionID: String?,
        rollbackBaseline: SnapshotV1?,
        deviceStateUncertain: Bool
    ) {
        schemaVersion = Self.schemaVersion
        self.projectState = projectState
        self.currentSnapshot = currentSnapshot
        self.diff = diff
        self.transactionID = transactionID
        self.rollbackBaseline = rollbackBaseline
        self.deviceStateUncertain = deviceStateUncertain
    }

    public func validate() throws {
        guard schemaVersion == Self.schemaVersion else {
            throw DCXControlStateError.unsupportedSchema
        }
        guard let projectState else {
            guard currentSnapshot == nil, diff == nil, transactionID == nil,
                  rollbackBaseline == nil, !deviceStateUncertain else {
                throw DCXControlStateError.invalidProjectBinding
            }
            return
        }

        try projectState.validate()
        if let currentSnapshot {
            try currentSnapshot.validate()
            guard currentSnapshot.target == projectState.target else {
                throw DCXControlStateError.invalidSnapshotBinding
            }
        }
        if let rollbackBaseline {
            try rollbackBaseline.validate()
            guard rollbackBaseline.target == projectState.target else {
                throw DCXControlStateError.invalidRollbackBinding
            }
        }
        if let diff {
            guard (try? diff.validate(against: projectState.desired)) != nil,
                  projectState.admitsBaseline(diff.baselineSnapshotDigest),
                  currentSnapshot != nil else {
                throw DCXControlStateError.invalidDiffBinding
            }
            if let rollbackBaseline {
                guard diff.baselineSnapshotDigest == rollbackBaseline.digest else {
                    throw DCXControlStateError.invalidDiffBinding
                }
            } else {
                guard transactionID == nil,
                      diff.baselineSnapshotDigest == currentSnapshot?.digest else {
                    throw DCXControlStateError.invalidDiffBinding
                }
            }
        }

        if let transactionID {
            guard let diff, let rollbackBaseline, currentSnapshot != nil,
                  transactionID == diff.applyPlanDigest,
                  rollbackBaseline.digest == diff.baselineSnapshotDigest else {
                throw DCXControlStateError.invalidTransactionBinding
            }
        } else {
            guard rollbackBaseline == nil, !deviceStateUncertain else {
                throw DCXControlStateError.invalidTransactionBinding
            }
            if let diff {
                guard currentSnapshot?.digest == diff.baselineSnapshotDigest else {
                    throw DCXControlStateError.invalidDiffBinding
                }
            }
        }

        if deviceStateUncertain, transactionID == nil {
            throw DCXControlStateError.invalidTransactionBinding
        }
    }
}

/// In-memory AU project and recovery state. Every mutation preserves the same
/// bindings checked during full-state restoration.
public final class DCXControlState: @unchecked Sendable {
    private let lock = NSLock()
    private var projectState: StagedProjectStateV1?
    private var currentSnapshot: SnapshotV1?
    private var currentDiff: SemanticDiff?
    private var lastTransactionID: String?
    private var rollbackBaseline: SnapshotV1?
    private var deviceStateUncertain = false
    // Presentation provenance is local to this instance, never persisted in a
    // Logic document. Ordinary control actions do not advance host recall.
    private var restorationGeneration: UInt64 = 0

    public init() {}

    public func stage(_ state: StagedProjectStateV1?) throws {
        try state?.validate()
        lock.lock()
        defer { lock.unlock() }
        guard !recoveryActiveLocked else {
            throw DCXControlStateError.recoveryInProgress
        }
        projectState = state
        currentSnapshot = nil
        currentDiff = nil
        lastTransactionID = nil
        rollbackBaseline = nil
        deviceStateUncertain = false
    }

    public func reset() throws {
        lock.lock()
        defer { lock.unlock() }
        guard !recoveryActiveLocked else {
            throw DCXControlStateError.recoveryInProgress
        }
        projectState = nil
        currentSnapshot = nil
        currentDiff = nil
        lastTransactionID = nil
        rollbackBaseline = nil
        deviceStateUncertain = false
    }

    /// Stage a planned desired state together with the exact snapshot it was
    /// planned against, so the reviewed diff can follow without a recapture.
    public func stage(_ state: StagedProjectStateV1, baseline: SnapshotV1) throws {
        try state.validate()
        try baseline.validate()
        guard baseline.target == state.target, state.admitsBaseline(baseline.digest) else {
            throw DCXControlStateError.invalidSnapshotBinding
        }
        lock.lock()
        defer { lock.unlock() }
        guard !recoveryActiveLocked else {
            throw DCXControlStateError.recoveryInProgress
        }
        projectState = state
        currentSnapshot = baseline
        currentDiff = nil
        lastTransactionID = nil
        rollbackBaseline = nil
        deviceStateUncertain = false
    }

    public func stagedProjectState() -> StagedProjectStateV1? {
        lock.lock()
        defer { lock.unlock() }
        return projectState
    }

    public func accept(
        snapshot: SnapshotV1,
        validSearchResponses: UInt8,
        expectedRestorationGeneration: UInt64? = nil
    ) throws {
        let snapshot = try snapshot.reporting(validSearchResponses: validSearchResponses)
        lock.lock()
        defer { lock.unlock() }
        try checkReadGenerationLocked(expectedRestorationGeneration)
        guard !recoveryActiveLocked else {
            throw DCXControlStateError.recoveryInProgress
        }
        guard let projectState, snapshot.target == projectState.target else {
            throw DCXControlStateError.invalidSnapshotBinding
        }
        currentSnapshot = snapshot
        currentDiff = nil
        rollbackBaseline = nil
        deviceStateUncertain = false
    }

    public func accept(
        diff: SemanticDiff,
        expectedRestorationGeneration: UInt64? = nil
    ) throws {
        try diff.validate()
        lock.lock()
        defer { lock.unlock() }
        try checkReadGenerationLocked(expectedRestorationGeneration)
        guard let projectState, let currentSnapshot,
              lastTransactionID == nil, rollbackBaseline == nil,
              diff.baselineSnapshotDigest == currentSnapshot.digest,
              projectState.admitsBaseline(diff.baselineSnapshotDigest),
              (try? diff.validate(against: projectState.desired)) != nil else {
            throw DCXControlStateError.invalidDiffBinding
        }
        currentDiff = diff
        lastTransactionID = nil
        rollbackBaseline = nil
        deviceStateUncertain = false
    }

    /// Persist rollback recovery before an apply request crosses IPC. From this
    /// point onward a timeout or lost response is conservatively uncertain.
    public func beginApplyAttempt(transactionID: String, baseline: SnapshotV1) throws {
        try baseline.validate()
        lock.lock()
        defer { lock.unlock() }
        try beginApplyAttemptLocked(transactionID: transactionID, baseline: baseline)
    }

    /// Bind the complete prepared request and retain recovery under one lock.
    /// Host restoration cannot replace the preview between these two steps.
    public func beginApplyAttempt(_ request: ApplyRequest) throws {
        try BridgeRequestBody.apply(request).validate()
        lock.lock()
        defer { lock.unlock() }
        guard let projectState,
              request.target == projectState.target,
              request.plan.desired == projectState.desired,
              request.plan.diff == currentDiff else {
            throw DCXControlStateError.invalidTransactionBinding
        }
        try beginApplyAttemptLocked(
            transactionID: request.plan.diff.applyPlanDigest,
            baseline: request.plan.baseline
        )
    }

    private func beginApplyAttemptLocked(transactionID: String, baseline: SnapshotV1) throws {
        guard let projectState, let currentDiff, let currentSnapshot,
              lastTransactionID == nil, rollbackBaseline == nil,
              baseline.target == projectState.target,
              baseline == currentSnapshot,
              baseline.digest == currentDiff.baselineSnapshotDigest,
              transactionID == currentDiff.applyPlanDigest else {
            throw DCXControlStateError.invalidTransactionBinding
        }
        lastTransactionID = transactionID
        rollbackBaseline = baseline
        deviceStateUncertain = true
    }

    /// A typed helper rejection can prove that Apply never crossed its durable
    /// admission boundary. Only that proof may unwind the conservative local
    /// uncertainty while retaining the reviewed diff for a later retry.
    public func rejectApplyBeforeAdmission(
        transactionID: String,
        baseline: SnapshotV1
    ) throws {
        try baseline.validate()
        lock.lock()
        defer { lock.unlock() }
        guard let currentDiff,
              lastTransactionID == transactionID,
              rollbackBaseline == baseline,
              currentSnapshot == baseline,
              transactionID == currentDiff.applyPlanDigest,
              baseline.digest == currentDiff.baselineSnapshotDigest,
              deviceStateUncertain else {
            throw DCXControlStateError.invalidTransactionBinding
        }
        lastTransactionID = nil
        rollbackBaseline = nil
        deviceStateUncertain = false
    }

    public func acceptApply(
        transactionID: String,
        baseline: SnapshotV1,
        desiredSnapshotDigest: String,
        readback: SnapshotV1?,
        validSearchResponses: UInt8
    ) throws {
        try baseline.validate()
        let readback = try readback?.reporting(validSearchResponses: validSearchResponses)
        lock.lock()
        defer { lock.unlock() }
        guard let projectState, let currentDiff, let currentSnapshot,
              lastTransactionID == transactionID,
              rollbackBaseline == baseline,
              baseline.target == projectState.target,
              baseline == currentSnapshot,
              baseline.digest == currentDiff.baselineSnapshotDigest,
              transactionID == currentDiff.applyPlanDigest,
              desiredSnapshotDigest == currentDiff.desiredSnapshotDigest,
              readback?.target == nil || readback?.target == projectState.target else {
            throw DCXControlStateError.invalidTransactionBinding
        }
        lastTransactionID = transactionID
        rollbackBaseline = baseline
        if let readback { self.currentSnapshot = readback }
        deviceStateUncertain = readback == nil
    }

    public func acceptReadback(
        transactionID: String,
        snapshot: SnapshotV1,
        validSearchResponses: UInt8
    ) throws {
        let snapshot = try snapshot.reporting(validSearchResponses: validSearchResponses)
        lock.lock()
        defer { lock.unlock() }
        guard let projectState, let currentDiff, let rollbackBaseline,
              transactionID == lastTransactionID,
              transactionID == currentDiff.applyPlanDigest,
              rollbackBaseline.digest == currentDiff.baselineSnapshotDigest,
              snapshot.target == projectState.target else {
            throw DCXControlStateError.invalidTransactionBinding
        }
        currentSnapshot = snapshot
        deviceStateUncertain = false
        if snapshot.digest == rollbackBaseline.digest {
            self.currentDiff = nil
            lastTransactionID = nil
            self.rollbackBaseline = nil
        }
    }

    /// A rollback can write before its response crosses IPC. Persist the
    /// unresolved state while retaining the original transaction and baseline.
    public func beginRollbackAttempt(transactionID: String, baseline: SnapshotV1) throws {
        try baseline.validate()
        lock.lock()
        defer { lock.unlock() }
        guard let projectState, let currentDiff,
              transactionID == lastTransactionID,
              rollbackBaseline == baseline,
              baseline.target == projectState.target,
              baseline.digest == currentDiff.baselineSnapshotDigest,
              transactionID == currentDiff.applyPlanDigest else {
            throw DCXControlStateError.invalidRollbackBinding
        }
        deviceStateUncertain = true
    }

    public func acceptRollback(
        transactionID: String,
        baselineDigest: String,
        restored: SnapshotV1?,
        equalsBaseline: Bool,
        validSearchResponses: UInt8
    ) throws {
        let restored = try restored?.reporting(validSearchResponses: validSearchResponses)
        lock.lock()
        defer { lock.unlock() }
        guard let projectState, let currentDiff, let lastTransactionID, let rollbackBaseline,
              transactionID == lastTransactionID,
              transactionID == currentDiff.applyPlanDigest,
              baselineDigest == rollbackBaseline.digest,
              rollbackBaseline.digest == currentDiff.baselineSnapshotDigest,
              restored?.target == nil || restored?.target == projectState.target,
              equalsBaseline == (restored?.digest == rollbackBaseline.digest) else {
            throw DCXControlStateError.invalidRollbackBinding
        }
        if let restored { currentSnapshot = restored }
        deviceStateUncertain = restored == nil
        if equalsBaseline {
            self.currentDiff = nil
            self.lastTransactionID = nil
            self.rollbackBaseline = nil
            deviceStateUncertain = false
        }
    }

    /// Reconcile a terminal helper proof when the direct Readback/Rollback
    /// response was lost. Only the exact locally persisted transaction,
    /// original baseline, desired digest, and rollback carrier may clear it.
    public func acceptRecoveryCompletion(
        _ completion: HelperRecoveryCompletionStatusV1
    ) throws {
        try completion.validate()
        lock.lock()
        defer { lock.unlock() }
        guard recoveryActiveLocked,
              let projectState,
              let currentDiff,
              let rollbackBaseline,
              completion.transactionID == lastTransactionID,
              completion.transactionID == currentDiff.applyPlanDigest,
              completion.target == projectState.target,
              completion.baseline == rollbackBaseline,
              completion.baseline.digest == currentDiff.baselineSnapshotDigest,
              completion.desiredSnapshotDigest == currentDiff.desiredSnapshotDigest,
              completion.rollbackPlanDigest == currentDiff.rollbackPlanDigest,
              completion.keptProfile == nil || completion.keptProfile?.digest == projectState.desired.digest,
              let observed = completion.verifiedDesired ?? completion.verifiedBaseline else {
            throw DCXControlStateError.invalidTransactionBinding
        }
        currentSnapshot = observed
        self.currentDiff = nil
        lastTransactionID = nil
        self.rollbackBaseline = nil
        deviceStateUncertain = false
    }

    public func persistedState() throws -> DCXControlPersistedStateV1 {
        let view = view()
        let state = DCXControlPersistedStateV1(
            projectState: view.projectState,
            currentSnapshot: view.currentSnapshot,
            diff: view.diff,
            transactionID: view.transactionID,
            rollbackBaseline: view.rollbackBaseline,
            deviceStateUncertain: view.deviceStateUncertain
        )
        try state.validate()
        return state
    }

    public func restore(_ state: DCXControlPersistedStateV1) throws {
        try state.validate()
        lock.lock()
        defer { lock.unlock() }
        guard !recoveryActiveLocked else {
            throw DCXControlStateError.recoveryInProgress
        }
        projectState = state.projectState
        currentSnapshot = state.currentSnapshot
        currentDiff = state.diff
        lastTransactionID = state.transactionID
        rollbackBaseline = state.rollbackBaseline
        deviceStateUncertain = state.deviceStateUncertain
        restorationGeneration &+= 1
    }

    public func view() -> DCXControlStateView {
        lock.lock()
        defer { lock.unlock() }
        return .init(
            projectState: projectState,
            currentSnapshot: currentSnapshot,
            diff: currentDiff,
            transactionID: lastTransactionID,
            rollbackBaseline: rollbackBaseline,
            deviceStateUncertain: deviceStateUncertain,
            restorationGeneration: restorationGeneration
        )
    }

    private var recoveryActiveLocked: Bool {
        lastTransactionID != nil || rollbackBaseline != nil || deviceStateUncertain
    }

    private func checkReadGenerationLocked(_ expected: UInt64?) throws {
        if let expected, expected != restorationGeneration {
            throw DCXControlStateError.supersededReadResponse
        }
    }
}

public struct DCXControlStateView: Sendable {
    public let projectState: StagedProjectStateV1?
    public let currentSnapshot: SnapshotV1?
    public let diff: SemanticDiff?
    public let transactionID: String?
    public let rollbackBaseline: SnapshotV1?
    public let deviceStateUncertain: Bool
    public let restorationGeneration: UInt64

    public var recoveryActive: Bool {
        transactionID != nil || rollbackBaseline != nil || deviceStateUncertain
    }
}

public struct DCXControlPresentation {
    public static let unstagedStatus = "No desired profile is staged; helper contact requires an explicit action."
    public static let restoredStatus = "Desired profile restored from Logic project state; no device call occurred."
    public static let restoredRecoveryStatus = "Recovery state restored from Logic project state; reconcile it explicitly before staging or applying. No device call occurred."
    private var observedRestorationGeneration: UInt64 = 0

    public init() {}

    /// Record a new explicit result against the current recall generation so
    /// a delayed host notification cannot erase it as an old-document result.
    public mutating func statusAfterExplicitResult(
        _ message: String,
        state: DCXControlStateView
    ) -> String {
        observedRestorationGeneration = state.restorationGeneration
        return message
    }

    /// Read preparation results belong to the document that requested them,
    /// even if restoration raced with their already accepted model update.
    public mutating func statusAfterReadResult(
        _ message: String,
        requestRestorationGeneration: UInt64,
        state: DCXControlStateView
    ) -> String {
        guard requestRestorationGeneration == state.restorationGeneration else {
            return statusAfterStateRefresh(Self.unstagedStatus, state: state)
        }
        return statusAfterExplicitResult(message, state: state)
    }

    /// A host recall invalidates operation summaries from the previous document,
    /// even when its persisted contents are identical. Ordinary refreshes keep
    /// the latest explicit result. This path performs no helper or device work.
    public mutating func statusAfterStateRefresh(
        _ currentStatus: String,
        state: DCXControlStateView
    ) -> String {
        let restored = state.restorationGeneration != observedRestorationGeneration
        observedRestorationGeneration = state.restorationGeneration
        guard restored || (state.projectState != nil && currentStatus == Self.unstagedStatus) else {
            return currentStatus
        }
        guard state.projectState != nil else { return Self.unstagedStatus }
        return state.recoveryActive ? Self.restoredRecoveryStatus : Self.restoredStatus
    }
}

public enum DCXControlStateError: Error, Equatable, Sendable {
    case supersededReadResponse
    case unsupportedSchema
    case invalidProjectBinding
    case invalidSnapshotBinding
    case invalidDiffBinding
    case invalidTransactionBinding
    case invalidRollbackBinding
    case recoveryInProgress
}

private extension SnapshotV1 {
    func reporting(validSearchResponses: UInt8) throws -> SnapshotV1 {
        let identity = DeviceIdentityV1(
            manufacturer: identity.manufacturer,
            model: identity.model,
            deviceAddress: identity.deviceAddress,
            selectedBaud: identity.selectedBaud,
            validSearchResponses: validSearchResponses
        )
        try identity.validate()
        return try SnapshotV1(
            target: target,
            identity: identity,
            capturedAt: capturedAt,
            digest: digest,
            complete: complete,
            sectionDigests: sectionDigests
        )
    }
}
