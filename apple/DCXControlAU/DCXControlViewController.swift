import AppKit
import AudioToolbox
import CoreAudioKit
import DCXControlAUCore
import DCXLogicBridge
import UniformTypeIdentifiers

public final class DCXControlViewController: AUViewController, AUAudioUnitFactory {
    private var dcxAudioUnit: DCXControlAudioUnit?
    private var stateObservation: NSKeyValueObservation?
    private var presentation = DCXControlPresentation()
    private let statusLabel = NSTextField(labelWithString: DCXControlPresentation.unstagedStatus)
    private let identityLabel = NSTextField(labelWithString: "Device: not identified")
    private let currentLabel = NSTextField(labelWithString: "Current: not captured")
    private let desiredLabel = NSTextField(labelWithString: "Desired: not staged")
    private let diffTextView = NSTextView()
    private let notchTextView = NSTextView()
    private let measurementKindPopup = NSPopUpButton(frame: .zero, pullsDown: false)
    private let recurrenceCheckbox = NSButton(
        checkboxWithTitle: "Recurrence: staged plan is on the device",
        target: nil,
        action: nil
    )
    private var stageNotchButton: NSButton?
    private var inspectOutputsButton: NSButton?
    private var editO4Button: NSButton?
    private var keepO4Button: NSButton?
    /// Read-only capture taken while nothing is staged, with the recall
    /// generation it belongs to. Once a profile is staged, the model's current
    /// snapshot (updated by capture, Apply readback, rollback, and recovery)
    /// is the only planning baseline. It never leaves this view instance.
    private var readOnlySnapshot: (snapshot: SnapshotV1, generation: UInt64)?
    /// A computed but unstaged plan, kept with the exact baseline, target,
    /// recall generation, and staged profile it was requested under. It is
    /// dropped as soon as any of them moves on.
    private var pendingNotchPlan: PendingNotchPlan?
    private let workQueue = DispatchQueue(label: "io.tinyland.dcx2496.logic.au-ui", qos: .userInitiated)
    private var configuredTarget: DCXTargetReference?
    private var helperCapabilities: Set<BridgeOperation> = []
    private var helperForeground = false
    private var helperRecovery: HelperRecoveryStatusV1?
    private var helperRecoveryUnavailable = false
    private var cachedMutationTarget: DCXTargetReference?
    private var bridgeRequestInFlight = false
    private var actionButtons: [NSButton] = []
    private var capabilityButtons: [BridgeOperation: NSButton] = [:]
    private var localActionButtons: [NSButton] = []

    private struct PendingNotchPlan {
        let response: FeedbackPlanResponse
        let baseline: SnapshotV1
        let target: DCXTargetReference
        let generation: UInt64
        let projectDigest: String?
    }

    private static let measurementKinds: [(title: String, kind: FeedbackMeasurementInputV1.Kind)] = [
        ("Ring-out list", .frequencyList),
        ("REW Generic EQ", .rewGenericEq),
        ("Measurement JSON", .measurement),
    ]

    private struct ReadResponseContext {
        let audioUnit: DCXControlAudioUnit
        let restorationGeneration: UInt64
    }

    public override func loadView() {
        // Logic's remote ViewBridge initially asks the extension for a view at
        // zero size. Give the host a usable presentation size and leave the
        // root view under host autoresizing; Auto Layout owns only its content.
        let contentSize = NSSize(width: 760, height: 640)
        preferredContentSize = contentSize
        let root = NSView(frame: NSRect(origin: .zero, size: contentSize))
        root.autoresizingMask = [.width, .height]

        let title = NSTextField(labelWithString: "DCX2496 Control")
        title.font = .systemFont(ofSize: 20, weight: .semibold)
        statusLabel.maximumNumberOfLines = 2
        statusLabel.textColor = .secondaryLabelColor
        identityLabel.maximumNumberOfLines = 2
        currentLabel.maximumNumberOfLines = 2
        desiredLabel.maximumNumberOfLines = 2

        diffTextView.isEditable = false
        diffTextView.isSelectable = true
        diffTextView.isRichText = false
        diffTextView.drawsBackground = false
        diffTextView.font = .monospacedSystemFont(ofSize: NSFont.smallSystemFontSize, weight: .regular)
        diffTextView.textContainerInset = NSSize(width: 6, height: 6)
        diffTextView.isHorizontallyResizable = false
        diffTextView.isVerticallyResizable = true
        diffTextView.textContainer?.widthTracksTextView = true
        diffTextView.string = "Diff: not previewed"
        let diffScrollView = NSScrollView()
        diffScrollView.documentView = diffTextView
        diffScrollView.hasVerticalScroller = true
        diffScrollView.hasHorizontalScroller = false
        diffScrollView.autohidesScrollers = true
        diffScrollView.borderType = .bezelBorder

        notchTextView.isEditable = false
        notchTextView.isSelectable = true
        notchTextView.isRichText = false
        notchTextView.drawsBackground = false
        notchTextView.font = .monospacedSystemFont(ofSize: NSFont.smallSystemFontSize, weight: .regular)
        notchTextView.textContainerInset = NSSize(width: 6, height: 6)
        notchTextView.isHorizontallyResizable = false
        notchTextView.isVerticallyResizable = true
        notchTextView.textContainer?.widthTracksTextView = true
        notchTextView.string = "O4 notches: none planned"
        let notchScrollView = NSScrollView()
        notchScrollView.documentView = notchTextView
        notchScrollView.hasVerticalScroller = true
        notchScrollView.hasHorizontalScroller = false
        notchScrollView.autohidesScrollers = true
        notchScrollView.borderType = .bezelBorder
        let notchTitle = NSTextField(labelWithString: "O4 feedback notches (static, offline plan)")
        notchTitle.font = .systemFont(ofSize: NSFont.systemFontSize, weight: .semibold)
        measurementKindPopup.addItems(withTitles: Self.measurementKinds.map(\.title))
        recurrenceCheckbox.state = .off

        let refresh = button("Helper Status", action: #selector(helperStatus))
        let identify = button("Identify", action: #selector(identifyDevice))
        let stage = button("Stage Desired Profile…", action: #selector(stageDesiredProfile))
        let snapshot = button("Snapshot", action: #selector(captureSnapshot))
        let preview = button("Preview Diff", action: #selector(previewDiff))
        let apply = button("Apply", action: #selector(applyDesired))
        let readback = button("Readback", action: #selector(readback))
        let rollback = button("Rollback", action: #selector(rollback))
        let planNotches = button("Plan Notches…", action: #selector(planNotches))
        let stageNotches = button("Stage Notch Plan", action: #selector(stageNotchPlan))
        stageNotchButton = stageNotches
        let notchControls = NSStackView(views: [
            measurementKindPopup, recurrenceCheckbox, planNotches, stageNotches,
        ])
        notchControls.orientation = .horizontal
        notchControls.spacing = 8
        let preparation = NSStackView(views: [refresh, identify, stage, snapshot, preview])
        preparation.orientation = .horizontal
        preparation.spacing = 8
        let editO4 = button("Edit O4 Vocal EQ…", action: #selector(editO4EQ))
        editO4Button = editO4
        let keepO4 = button("Keep O4 Edit", action: #selector(keepO4EQ))
        keepO4Button = keepO4
        let mutation = NSStackView(views: [editO4, apply, readback, keepO4, rollback])
        mutation.orientation = .horizontal
        mutation.spacing = 8
        actionButtons = [
            refresh, identify, stage, snapshot, preview, apply, readback, rollback,
            planNotches, stageNotches, editO4, keepO4,
        ]
        capabilityButtons = [
            .helperStatus: refresh,
            .identitySearch: identify,
            .snapshotCapture: snapshot,
            .diffPreview: preview,
            .apply: apply,
            .readback: readback,
            .rollback: rollback,
            .feedbackPlan: planNotches,
        ]
        localActionButtons = [stage]

        let inspect = button("Inspect channel EQ…", action: #selector(inspectOutputs))
        inspectOutputsButton = inspect
        actionButtons.append(inspect)
        let heading = NSStackView(views: [title, ChannelCapabilityMenu.make(bundle: Bundle(for: Self.self)), inspect])
        heading.orientation = .horizontal
        heading.spacing = 12
        let stack = NSStackView(views: [
            heading,
            statusLabel,
            identityLabel,
            currentLabel,
            desiredLabel,
            diffScrollView,
            preparation,
            mutation,
            notchTitle,
            notchControls,
            notchScrollView,
        ])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 12
        stack.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(stack)
        NSLayoutConstraint.activate([
            diffScrollView.widthAnchor.constraint(equalTo: stack.widthAnchor),
            diffScrollView.heightAnchor.constraint(equalToConstant: 132),
            notchScrollView.widthAnchor.constraint(equalTo: stack.widthAnchor),
            notchScrollView.heightAnchor.constraint(equalToConstant: 132),
            stack.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 20),
            stack.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -20),
            stack.topAnchor.constraint(equalTo: root.topAnchor, constant: 20),
            stack.bottomAnchor.constraint(lessThanOrEqualTo: root.bottomAnchor, constant: -20),
        ])
        view = root
        refreshLabels()
        refreshActionAvailability()
    }

    public func createAudioUnit(
        with componentDescription: AudioComponentDescription
    ) throws -> AUAudioUnit {
        let audioUnit = try DCXControlAudioUnit(componentDescription: componentDescription)
        dcxAudioUnit = audioUnit
        presentation = DCXControlPresentation()
        stateObservation?.invalidate()
        stateObservation = audioUnit.observe(\.allParameterValues, options: [.initial, .new]) {
            [weak self, weak audioUnit] observed, _ in
            DispatchQueue.main.async {
                guard let self, let audioUnit,
                      self.dcxAudioUnit === audioUnit,
                      observed === audioUnit else { return }
                self.refreshLabels()
            }
        }
        return audioUnit
    }

    private func button(_ title: String, action: Selector) -> NSButton {
        let button = NSButton(title: title, target: self, action: action)
        button.bezelStyle = .rounded
        return button
    }

    @objc private func helperStatus() {
        send(.helperStatus(.init())) { [weak self] body in
            guard let self, case let .helperStatus(status) = body else { return }
            helperForeground = status.foreground
            helperCapabilities = Set(status.capabilities)
            helperRecoveryUnavailable = status.recoveryUnavailable
            if BridgeOperation.mutationCapabilities.isSubset(of: helperCapabilities),
               let target = status.target {
                cachedMutationTarget = target
            }
            if !status.recoveryUnavailable {
                helperRecovery = status.recovery
            }
            let targetChanged = configuredTarget != status.target
            configuredTarget = status.target
            if targetChanged {
                identityLabel.stringValue = "Device: not identified"
                readOnlySnapshot = nil
                pendingNotchPlan = nil
            }
            var acceptedCompletion = false
            var rejectedCompletion = false
            if !status.recoveryUnavailable,
               status.recovery == nil,
               let completion = status.completion,
               dcxAudioUnit?.controlState.view().recoveryActive == true {
                if let audioUnit = dcxAudioUnit {
                    do {
                        try audioUnit.performControlStateMutation {
                            try $0.acceptRecoveryCompletion(completion)
                        }
                        acceptedCompletion = true
                    } catch {
                        rejectedCompletion = true
                    }
                } else {
                    rejectedCompletion = true
                }
            }
            refreshLabels()
            if status.recoveryUnavailable {
                report("Helper recovery authority is temporarily unavailable; no device operation is authorized")
            } else if let recovery = status.recovery {
                report(status.foreground
                    ? "Helper reachable; mutation recovery \(recovery.transactionID) is pinned"
                    : "Helper is not foreground; mutation recovery remains pinned")
            } else if acceptedCompletion {
                report(status.completion?.keptProfile == nil ? "Recovery complete. Original baseline verified." : "O4 edit kept. Desired image verified and original rollback archived.")
            } else if rejectedCompletion {
                report("Helper terminal proof does not match the local recovery transaction")
            } else if let completion = status.completion {
                report(completion.keptProfile == nil ? "Original baseline verified: \(completion.transactionID)" : "Kept O4 audition: \(completion.transactionID)")
            } else {
                report(status.foreground
                    ? "Helper reachable; \(status.capabilities.count) capability entries"
                    : "Helper is not foreground")
            }
        }
    }

    @objc private func identifyDevice() {
        guard let target = configuredTarget else {
            report("Request Helper Status before identifying the configured DCX target")
            return
        }
        send(.identitySearch(.init(target: target))) { [weak self] body in
            guard let self, case let .identitySearch(result) = body else { return }
            guard configuredTarget == target else {
                report("Helper target changed while identity search was in progress")
                return
            }
            let identity = result.identity
            identityLabel.stringValue = "Device: \(identity.manufacturer) \(identity.model) · address \(identity.deviceAddress) · \(identity.selectedBaud) baud · \(identity.validSearchResponses) responses"
            report("Named DCX identity confirmed")
        }
    }

    @objc private func stageDesiredProfile() {
        guard dcxAudioUnit?.controlState.view().recoveryActive != true,
              helperRecovery == nil,
              !helperRecoveryUnavailable else {
            report("Staging is blocked until the active mutation recovery reaches its baseline")
            return
        }
        guard let target = configuredTarget else {
            report("Request Helper Status before staging the configured DCX target")
            return
        }
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.json]
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = false
        panel.canChooseFiles = true
        panel.begin { [weak self] response in
            guard response == .OK, let url = panel.url else { return }
            guard self?.helperRecovery == nil,
                  self?.helperRecoveryUnavailable == false else {
                self?.report("Staging is blocked until the helper's mutation recovery completes")
                return
            }
            do {
                let values = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
                guard values.isRegularFile == true,
                      let size = values.fileSize,
                      size <= 1_048_576 else {
                    self?.report("Desired profile must be one regular JSON file no larger than 1 MiB")
                    return
                }
                let profile = try BridgeJSONCodec.decoder().decode(
                    DesiredProfile.self,
                    from: Data(contentsOf: url)
                )
                try profile.validate()
                let staged = StagedProjectStateV1(target: target, desired: profile)
                try staged.validate()
                try self?.dcxAudioUnit?.performControlStateMutation {
                    try $0.stage(staged)
                }
                self?.pendingNotchPlan = nil
                self?.report("Desired profile staged in Logic project state; no device call occurred")
                self?.refreshLabels()
            } catch DCXControlStateError.recoveryInProgress {
                self?.report("Staging is blocked until mutation recovery reaches its baseline")
                self?.refreshLabels()
            } catch {
                self?.report("Selected file is not a valid bounded desired profile")
            }
        }
    }

    @objc private func inspectOutputs() { captureOutputInspection(selectedLane: 3) }

    private func captureOutputInspection(selectedLane: Int) {
        guard let unit = dcxAudioUnit, let target = configuredTarget, let window = view.window else { return }
        let state = unit.controlState.view()
        guard !state.recoveryActive, helperRecovery == nil,
              state.projectState == nil || state.projectState?.target == target else {
            report("Resolve the active transaction or staged target before capturing output EQ")
            return
        }
        let context = ReadResponseContext(audioUnit: unit, restorationGeneration: state.restorationGeneration)
        send(.snapshotCapture(.init(target: target, includeOutputInspection: true)), readContext: context) { [weak self] body in
            guard let self, self.configuredTarget == target,
                  case let .snapshotCapture(result) = body, let inspection = result.outputInspection else { return }
            let panel = NSAlert()
            panel.messageText = "Captured DCX channels"
            panel.informativeText = "Estimated PEQ magnitude from captured filter settings. Room response, crossover, delay, gain and limiter effects are outside this graph."
            let inspector = OutputInspectionView(snapshot: inspection, selectedLane: selectedLane)
            if isOperationAvailable(.diffPreview) {
                inspector.requestPreview = { [weak self] proposal, display in
                    guard let self, self.configuredTarget == target,
                          unit.controlState.view().restorationGeneration == context.restorationGeneration else { return }
                    guard !self.bridgeRequestInFlight, self.isOperationAvailable(.diffPreview) else {
                        display(nil, "The helper is busy or profile diff preview is unavailable.")
                        return
                    }
                    self.send(.eqPreview(.init(target: target, proposal: proposal)), onError: { display(nil, $0.message) }, readContext: context) { body in
                        if case let .eqPreview(result) = body { display(result.proposalDiff, nil) }
                    }
                }
            }
            panel.accessoryView = inspector
            panel.addButton(withTitle: "Close")
            panel.addButton(withTitle: "Capture again")
            let audition = panel.addButton(withTitle: "Open O4 audition…")
            audition.isEnabled = false
            inspector.auditionAvailability = { [weak audition] in audition?.isEnabled = $0 }
            panel.beginSheetModal(for: window) { [weak self] choice in
                guard let self, dcxAudioUnit === unit,
                      unit.controlState.view().restorationGeneration == context.restorationGeneration,
                      configuredTarget == target else { return }
                if choice == .alertSecondButtonReturn {
                    captureOutputInspection(selectedLane: inspector.selectedLane)
                } else if choice == .alertThirdButtonReturn, let proposal = inspector.auditionProposal {
                    openO4Editor(proposal: proposal)
                }
            }
        }
    }

    @objc private func editO4EQ() { openO4Editor(proposal: nil) }

    private func openO4Editor(proposal: OutputEQProposal?) {
        guard let unit = dcxAudioUnit, let target = configuredTarget, let window = view.window else { return }
        let state = unit.controlState.view()
        guard !state.recoveryActive, !state.deviceStateUncertain, helperRecovery == nil,
              state.projectState == nil || state.projectState?.target == target else {
            report("Resolve the current transaction and target before editing O4")
            return
        }
        let context = ReadResponseContext(audioUnit: unit, restorationGeneration: state.restorationGeneration)
        send(.snapshotCapture(.init(target: target, includeO4EQ: true)), readContext: context) { [weak self] body in
            guard let self, case let .snapshotCapture(result) = body, let bank = result.o4EQ else { return }
            guard bank.enabled, !bank.bands.isEmpty else {
                report("O4 has no enabled EQ bands to edit", for: context)
                return
            }
            if let proposal {
                guard proposal.output == 4, proposal.snapshot_digest == result.snapshot.digest else {
                    report("The O4 baseline changed. Inspect the current channels before auditioning.", for: context)
                    return
                }
                do {
                    _ = try bank.desiredProfile(slot: proposal.band - 1, proposed: proposal.o4Band)
                } catch {
                    report("This proposal is outside the bounded single-band O4 audition policy.", for: context)
                    return
                }
            }
            let panel = NSAlert()
            panel.messageText = "O4 vocal bus EQ"
            panel.informativeText = "Estimated PEQ response. Gray shows the captured bank. The colored line shows your edit."
            let editor = O4EqualizerEditor(bank: bank, proposal: proposal)
            panel.accessoryView = editor
            let stage = panel.addButton(withTitle: "Stage Edit")
            panel.addButton(withTitle: "Discard")
            editor.validEdit = { [weak stage] valid in stage?.isEnabled = valid }
            panel.beginSheetModal(for: window) { [weak self] response in
                guard response == .alertFirstButtonReturn, let self else { return }
                let current = unit.controlState.view()
                guard dcxAudioUnit === unit, current.restorationGeneration == context.restorationGeneration,
                      current.projectState == state.projectState, current.currentSnapshot == state.currentSnapshot,
                      !current.recoveryActive, !current.deviceStateUncertain, !bridgeRequestInFlight,
                      helperRecovery == nil, !helperRecoveryUnavailable, configuredTarget == target else {
                    report("The target or project changed. Capture O4 again.")
                    return
                }
                do {
                    let desired = try editor.desiredProfile()
                    let project = StagedProjectStateV1(target: target, desired: .v2(desired))
                    try unit.performControlStateMutation { try $0.stage(project, baseline: result.snapshot) }
                    pendingNotchPlan = nil
                    refreshLabels()
                    previewDiff()
                } catch BridgeValidationError.invalidProfile(let reason) {
                    report(reason)
                } catch {
                    report("O4 staging failed. Capture O4 again.")
                }
            }
        }
    }

    @objc private func captureSnapshot() {
        guard let audioUnit = dcxAudioUnit else { return }
        let state = audioUnit.controlState.view()
        let context = ReadResponseContext(
            audioUnit: audioUnit, restorationGeneration: state.restorationGeneration
        )
        guard let target = state.projectState?.target ?? configuredTarget else {
            report("Request Helper Status before capturing the configured DCX target")
            return
        }
        send(.snapshotCapture(.init(target: target)), readContext: context) { [weak self] body in
            guard let self, case let .snapshotCapture(result) = body else { return }
            do {
                if let project = audioUnit.controlState.view().projectState {
                    guard project.target == target else {
                        report("Staged target changed while snapshot capture was in progress", for: context)
                        return
                    }
                    try audioUnit.performControlStateMutation {
                        try $0.accept(
                            snapshot: result.snapshot,
                            validSearchResponses: 10,
                            expectedRestorationGeneration: context.restorationGeneration
                        )
                    }
                    report("Complete snapshot captured and bound to the staged profile", for: context)
                    refreshLabels()
                } else {
                    guard configuredTarget == target else {
                        report("Helper target changed while snapshot capture was in progress", for: context)
                        return
                    }
                    readOnlySnapshot = (result.snapshot, context.restorationGeneration)
                    refreshLabels()
                    currentLabel.stringValue = "Current: \(result.snapshot.digest) (read-only; not stored in project state)"
                    report("Complete read-only snapshot captured; stage a profile before previewing a diff", for: context)
                }
                let identity = result.snapshot.identity
                identityLabel.stringValue = "Device: \(identity.manufacturer) \(identity.model) · address \(identity.deviceAddress) · \(identity.selectedBaud) baud · \(identity.validSearchResponses) responses"
            } catch DCXControlStateError.supersededReadResponse {
                refreshLabels()
            } catch {
                report("Snapshot no longer matches the staged project target", for: context)
            }
        }
    }

    @objc private func previewDiff() {
        guard let audioUnit = dcxAudioUnit else { return }
        let state = audioUnit.controlState.view()
        let context = ReadResponseContext(
            audioUnit: audioUnit, restorationGeneration: state.restorationGeneration
        )
        guard let project = state.projectState,
              let baseline = state.currentSnapshot else {
            report("A staged desired state and complete snapshot are required")
            return
        }
        send(.diffPreview(.init(target: project.target, baseline: baseline, desired: project.desired)),
             readContext: context) {
            [weak self] body in
            guard case let .diffPreview(result) = body else { return }
            do {
                try audioUnit.performControlStateMutation {
                    try $0.accept(diff: result.diff,
                                  expectedRestorationGeneration: context.restorationGeneration)
                }
                self?.report("Semantic diff previewed", for: context)
                self?.refreshLabels()
            } catch DCXControlStateError.supersededReadResponse {
                self?.refreshLabels()
            } catch {
                self?.report("Diff no longer matches the staged profile and snapshot", for: context)
            }
        }
    }

    @objc private func applyDesired() {
        guard helperRecovery == nil else {
            report("The helper already has a pinned mutation recovery transaction")
            return
        }
        guard let state = dcxAudioUnit?.controlState.view(),
              let project = state.projectState,
              let baseline = state.currentSnapshot,
              let diff = state.diff else {
            report("Snapshot and preview the exact diff before Apply")
            return
        }
        do {
            let plan = try ApplyPlanV1(
                baseline: baseline,
                desired: project.desired,
                diff: diff
            )
            send(
                .apply(.init(target: project.target, plan: plan)),
                onError: { [weak self] error in
                    guard let self else { return }
                    guard error.code == .mutationNotAdmitted else {
                        report(error.message)
                        return
                    }
                    do {
                        try dcxAudioUnit?.performControlStateMutation {
                            try $0.rejectApplyBeforeAdmission(
                                transactionID: diff.applyPlanDigest,
                                baseline: baseline
                            )
                        }
                        report("Apply was rejected before mutation admission; the reviewed diff remains staged")
                        refreshLabels()
                    } catch {
                        report("Apply admission rejection no longer matches the local transaction")
                    }
                }
            ) { [weak self] body in
                guard case let .apply(result) = body else { return }
                do {
                    try self?.dcxAudioUnit?.performControlStateMutation {
                        try $0.acceptApply(
                            transactionID: result.transactionID,
                            baseline: baseline,
                            desiredSnapshotDigest: result.desiredSnapshotDigest,
                            readback: result.readback,
                            validSearchResponses: 1
                        )
                    }
                    self?.report(result.readback == nil
                        ? "Apply may have written; device state is unknown and rollback is required"
                        : result.rollbackRequired
                            ? "Apply readback mismatch; rollback is required"
                            : "Apply readback matched the desired digest")
                    self?.refreshLabels()
                } catch {
                    self?.report("Apply result did not match the previewed transaction")
                }
            }
        } catch {
            report("An exact snapshot-bound diff is required")
        }
    }

    /// Read one operator-selected measurement in the UI (never in render) and
    /// ask the helper for an offline O4 notch plan against the latest complete
    /// snapshot. The helper owns every child process and stored file.
    @objc private func planNotches() {
        guard dcxAudioUnit?.controlState.view().recoveryActive != true,
              helperRecovery == nil,
              !helperRecoveryUnavailable else {
            report("Notch planning is blocked until the active mutation recovery reaches its baseline")
            return
        }
        guard let target = configuredTarget else {
            report("Request Helper Status before planning notches for the configured DCX target")
            return
        }
        guard let audioUnit = dcxAudioUnit else { return }
        let state = audioUnit.controlState.view()
        let context = ReadResponseContext(
            audioUnit: audioUnit, restorationGeneration: state.restorationGeneration
        )
        if let project = state.projectState, project.target != target {
            report("The staged project targets another DCX binding than the helper's configured target")
            return
        }
        guard let baseline = currentPlanningBaseline(for: target, state: state) else {
            report("Capture a complete snapshot before planning notches")
            return
        }
        let projectDigest = state.projectState?.desired.digest
        // The request is built under this binding and re-checked when the
        // file panel closes and when the reply arrives.
        let binding = { (response: FeedbackPlanResponse) in
            PendingNotchPlan(
                response: response, baseline: baseline, target: target,
                generation: context.restorationGeneration, projectDigest: projectDigest
            )
        }
        let index = max(0, measurementKindPopup.indexOfSelectedItem)
        let kind = Self.measurementKinds[min(index, Self.measurementKinds.count - 1)].kind
        var priorPlanDigest: String?
        if recurrenceCheckbox.state == .on {
            guard let staged = state.projectState?.notchPlan else {
                report("Recurrence needs a staged notch plan; stage and apply a plan first")
                return
            }
            priorPlanDigest = staged.planDigest
        }
        let panel = NSOpenPanel()
        panel.allowedContentTypes = kind == .measurement ? [.json] : [.plainText, .commaSeparatedText, .text]
        panel.allowsMultipleSelection = false
        panel.canChooseDirectories = false
        panel.canChooseFiles = true
        panel.begin { [weak self] response in
            guard let self, response == .OK, let url = panel.url else { return }
            guard isCurrent(context),
                  currentPlanningBaseline(for: target, state: audioUnit.controlState.view())?.digest
                    == baseline.digest,
                  audioUnit.controlState.view().projectState?.desired.digest == projectDigest,
                  helperRecovery == nil,
                  !audioUnit.controlState.view().recoveryActive else {
                report("State changed while choosing the measurement; plan again", for: context)
                return
            }
            let limit = kind == .measurement
                ? FeedbackNotchContract.maximumDocumentBytes
                : FeedbackNotchContract.maximumSourceBytes
            do {
                let values = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
                guard values.isRegularFile == true, let size = values.fileSize, size <= limit else {
                    report("Measurement must be one regular file no larger than \(limit / 1_024) KiB")
                    return
                }
                let data = try Data(contentsOf: url)
                // Exact file bytes, BOM included, so dcxctl's source digest
                // is the digest of this file.
                let input = try FeedbackMeasurementInputV1.file(kind, bytes: data)
                let request = try FeedbackPlanRequest(
                    target: target,
                    baseline: baseline,
                    measurement: input,
                    priorPlanDigest: priorPlanDigest,
                    profileID: "o4-feedback",
                    revision: Self.revisionStamp()
                )
                send(
                    .feedbackPlan(request),
                    onError: { [weak self] error in
                        self?.report(error.message, for: context)
                    },
                    readContext: context
                ) { [weak self] body in
                    guard let self, case let .feedbackPlan(result) = body else { return }
                    let candidate = binding(result)
                    guard isStillCurrent(candidate, state: audioUnit.controlState.view()) else {
                        report("Target, snapshot, or staged profile changed while planning; replan", for: context)
                        return
                    }
                    pendingNotchPlan = candidate
                    let dropped = result.plan.dropped.count
                    report("Offline plan: \(result.plan.notches.count) O4 notch(es), \(dropped) dropped; stage it to preview the diff", for: context)
                    refreshLabels()
                }
            } catch {
                report("Selected file is not a valid bounded O4 measurement (UTF-8 text, or measurement JSON)")
            }
        }
    }

    /// Stage the computed v2 desired profile with its plan and baseline. This
    /// is a pure model update; previewing and applying stay explicit.
    @objc private func stageNotchPlan() {
        guard let audioUnit = dcxAudioUnit,
              let pending = validPendingNotchPlan(audioUnit.controlState.view()) else {
            pendingNotchPlan = nil
            refreshLabels()
            report("No current notch plan: plan again against the latest snapshot of this document")
            return
        }
        guard helperRecovery == nil, !helperRecoveryUnavailable,
              configuredTarget == pending.target else {
            report("Staging is blocked until the helper target and recovery state allow it")
            return
        }
        do {
            let staged = StagedProjectStateV1(
                target: pending.target,
                desired: .v2(pending.response.desired),
                notchPlan: pending.response.plan
            )
            try audioUnit.performControlStateMutation {
                try $0.stage(staged, baseline: pending.baseline)
            }
            pendingNotchPlan = nil
            report("Notch plan staged with its planning snapshot; preview the diff before Apply. No device call occurred")
            refreshLabels()
        } catch DCXControlStateError.recoveryInProgress {
            report("Staging is blocked until mutation recovery reaches its baseline")
        } catch {
            report("Planned profile no longer matches its plan or snapshot")
        }
    }

    /// The snapshot a new plan would use now: the staged state's current
    /// snapshot (never while the device state is unresolved), else this
    /// document's read-only capture.
    private func currentPlanningBaseline(
        for target: DCXTargetReference,
        state: DCXControlStateView
    ) -> SnapshotV1? {
        if let project = state.projectState {
            guard project.target == target, !state.deviceStateUncertain else { return nil }
            return state.currentSnapshot
        }
        guard let capture = readOnlySnapshot,
              capture.generation == state.restorationGeneration,
              capture.snapshot.target == target else {
            return nil
        }
        return capture.snapshot
    }

    /// A pending plan stays usable only for the same document generation,
    /// target, and planning snapshot it was computed for.
    private func validPendingNotchPlan(_ state: DCXControlStateView?) -> PendingNotchPlan? {
        guard let pending = pendingNotchPlan, let state, isStillCurrent(pending, state: state) else {
            return nil
        }
        return pending
    }

    /// The one binding rule for a plan request, its reply, and staging: same
    /// recall generation, target, staged profile, and planning snapshot, with
    /// no recovery in progress.
    private func isStillCurrent(_ pending: PendingNotchPlan, state: DCXControlStateView) -> Bool {
        pending.generation == state.restorationGeneration
            && pending.target == configuredTarget
            && !state.recoveryActive
            && helperRecovery == nil
            && state.projectState?.desired.digest == pending.projectDigest
            && currentPlanningBaseline(for: pending.target, state: state)?.digest == pending.baseline.digest
    }

    private static func revisionStamp(_ date: Date = Date()) -> String {
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = TimeZone(secondsFromGMT: 0)
        formatter.dateFormat = "yyyyMMdd'T'HHmmss'Z'"
        return "logic-" + formatter.string(from: date)
    }

    @objc private func readback() { performReadback(keepO4: false) }

    @objc private func keepO4EQ() { performReadback(keepO4: true) }

    private func performReadback(keepO4: Bool) {
        do {
            let state = dcxAudioUnit?.controlState.view()
            let request: ReadbackRequest
            let baselineDigest: String
            let updatesLocalState: Bool
            if let project = state?.projectState,
               let transactionID = state?.transactionID,
               let diff = state?.diff,
               let baseline = state?.rollbackBaseline {
                request = try ReadbackRequest(
                    target: project.target,
                    transactionID: transactionID,
                    expectedDesiredDigest: diff.desiredSnapshotDigest, keepO4Audition: keepO4 ? true : nil
                )
                baselineDigest = baseline.digest
                updatesLocalState = true
            } else if let recovery = helperRecovery, !keepO4 {
                request = try ReadbackRequest(
                    target: recovery.target,
                    transactionID: recovery.transactionID,
                    expectedDesiredDigest: recovery.desiredSnapshotDigest
                )
                baselineDigest = recovery.baseline.digest
                updatesLocalState = false
            } else {
                report("No bounded apply transaction is available for readback")
                return
            }
            send(.readback(request)) { [weak self] body in
                guard case let .readback(result) = body else { return }
                if keepO4 {
                    // Only durable terminal proof clears the local transaction,
                    // including after a lost response or a helper restart.
                    self?.helperStatus()
                    return
                }
                do {
                    if updatesLocalState {
                        try self?.dcxAudioUnit?.performControlStateMutation {
                            try $0.acceptReadback(
                                transactionID: result.transactionID,
                                snapshot: result.snapshot,
                                validSearchResponses: 10
                            )
                        }
                    } else {
                        guard result.transactionID == request.transactionID,
                              result.snapshot.target == request.target else {
                            throw DCXControlStateError.invalidTransactionBinding
                        }
                    }
                    if result.snapshot.digest == baselineDigest {
                        self?.helperRecovery = nil
                        self?.report("Readback equals the immutable baseline; recovery is complete")
                    } else {
                        self?.report(result.matchesDesired ? "Readback matches desired" : "Readback mismatch")
                    }
                    self?.refreshLabels()
                } catch {
                    self?.report("Readback no longer matches the active transaction")
                }
            }
        } catch {
            report("Readback binding is invalid")
        }
    }

    @objc private func rollback() {
        do {
            let state = dcxAudioUnit?.controlState.view()
            let target: DCXTargetReference
            let transactionID: String
            let baseline: SnapshotV1
            let rollbackPlanDigest: String
            let updatesLocalState: Bool
            if let project = state?.projectState,
               let localTransactionID = state?.transactionID,
               let localBaseline = state?.rollbackBaseline,
               let diff = state?.diff {
                target = project.target
                transactionID = localTransactionID
                baseline = localBaseline
                rollbackPlanDigest = diff.rollbackPlanDigest
                updatesLocalState = true
            } else if let recovery = helperRecovery {
                target = recovery.target
                transactionID = recovery.transactionID
                baseline = recovery.baseline
                rollbackPlanDigest = recovery.rollbackPlanDigest
                updatesLocalState = false
            } else {
                report("No immutable rollback baseline is available")
                return
            }
            let plan = try RollbackPlanV1(
                transactionID: transactionID,
                baseline: baseline,
                rollbackPlanDigest: rollbackPlanDigest
            )
            if updatesLocalState {
                try dcxAudioUnit?.performControlStateMutation {
                    try $0.beginRollbackAttempt(
                        transactionID: transactionID,
                        baseline: baseline
                    )
                }
            }
            refreshLabels()
            send(.rollback(.init(target: target, plan: plan))) { [weak self] body in
                guard case let .rollback(result) = body else { return }
                do {
                    if updatesLocalState {
                        try self?.dcxAudioUnit?.performControlStateMutation {
                            try $0.acceptRollback(
                                transactionID: result.transactionID,
                                baselineDigest: result.baselineDigest,
                                restored: result.restored,
                                equalsBaseline: result.equalsBaseline,
                                validSearchResponses: 1
                            )
                        }
                    } else {
                        guard result.transactionID == transactionID,
                              result.baselineDigest == baseline.digest,
                              result.equalsBaseline == (result.restored?.digest == baseline.digest) else {
                            throw DCXControlStateError.invalidRollbackBinding
                        }
                    }
                    if result.equalsBaseline {
                        self?.helperRecovery = nil
                    }
                    self?.report(result.restored == nil
                        ? "Rollback may have written; device state remains unknown"
                        : result.equalsBaseline
                            ? "Rollback readback equals the immutable baseline"
                            : "Rollback readback mismatch; device state remains unresolved")
                    self?.refreshLabels()
                } catch {
                    self?.report("Rollback result did not match the active transaction")
                }
            }
        } catch {
            report("The immutable rollback binding is invalid")
        }
    }

    private func send(
        _ body: BridgeRequestBody,
        // This callback is for a dispatched request's typed helper rejection.
        // Local preflight failure cannot clear an earlier recovery attempt.
        onError: (@MainActor (BridgeErrorPayload) -> Void)? = nil,
        readContext: ReadResponseContext? = nil,
        accept: @escaping @MainActor (BridgeResponseBody) -> Void
    ) {
        guard isOperationAvailable(body.operation) else {
            let error = BridgeErrorPayload(
                code: body.operation == .apply ? .mutationNotAdmitted : .operationUnavailable,
                message: "\(body.operation.rawValue) is not available from the foreground helper",
                retryable: false
            )
            if let readContext {
                report(error.message, for: readContext)
            } else {
                report(error.message)
            }
            return
        }
        guard !bridgeRequestInFlight else {
            let error = BridgeErrorPayload(
                code: body.operation == .apply ? .mutationNotAdmitted : .operationInFlight,
                message: "One bounded helper request is already in progress",
                retryable: true
            )
            if let readContext {
                report(error.message, for: readContext)
            } else {
                report(error.message)
            }
            return
        }
        if let readContext, !isCurrent(readContext) {
            refreshLabels()
            return
        }
        let request: BridgeRequest
        let client: AppGroupSocketClient
        do {
            request = try BridgeRequest(body: body)
            let locations = try AppGroupLocations()
            client = try AppGroupSocketClient(socketURL: locations.socketURL)
        } catch {
            let error = BridgeErrorPayload(
                code: body.operation == .apply ? .mutationNotAdmitted : .ipcUnavailable,
                message: "The bounded helper request could not be prepared",
                retryable: true
            )
            if let readContext {
                report(error.message, for: readContext)
            } else {
                report(error.message)
            }
            return
        }
        if case let .apply(apply) = body {
            do {
                guard let audioUnit = dcxAudioUnit else {
                    throw DCXControlStateError.invalidTransactionBinding
                }
                try audioUnit.performControlStateMutation { state in
                    try DCXApplyRequestAdmission.prepare(apply, state: state) {
                        self.isOperationAvailable(.apply)
                    }
                }
                refreshLabels()
            } catch {
                let error = BridgeErrorPayload(
                    code: .mutationNotAdmitted,
                    message: "Apply no longer matches the authorized staged transaction",
                    retryable: false
                )
                report(error.message)
                return
            }
        }
        bridgeRequestInFlight = true
        actionButtons.forEach { $0.isEnabled = false }
        if let readContext {
            report("Request in progress", for: readContext)
        } else {
            report("Request in progress")
        }
        workQueue.async { [weak self] in
            do {
                let response = try client.exchange(request)
                DispatchQueue.main.async {
                    self?.completeBridgeRequest()
                    if response.error?.code == .helperNotForeground
                        || response.error?.code == .mutationNotAdmitted {
                        self?.invalidateVolatileHelperState()
                    }
                    // Only Snapshot/Preview carry this context. Mutation replies
                    // still reconcile their conservatively retained recovery.
                    if let readContext, self?.isCurrent(readContext) != true {
                        self?.refreshLabels()
                        return
                    }
                    if let error = response.error {
                        if let onError {
                            onError(error)
                        } else {
                            if let readContext {
                                self?.report(error.message, for: readContext)
                            } else {
                                self?.report(error.message)
                            }
                        }
                    } else if let body = response.body {
                        accept(body)
                    } else {
                        if let readContext {
                            self?.report("Helper returned an empty response", for: readContext)
                        } else {
                            self?.report("Helper returned an empty response")
                        }
                    }
                }
            } catch {
                DispatchQueue.main.async {
                    self?.completeBridgeRequest()
                    self?.invalidateVolatileHelperState()
                    if let readContext {
                        self?.report("Foreground helper is unavailable", for: readContext)
                    } else {
                        self?.report("Foreground helper is unavailable")
                    }
                }
            }
        }
    }

    @MainActor
    private func completeBridgeRequest() {
        bridgeRequestInFlight = false
        refreshActionAvailability()
    }

    @MainActor
    private func invalidateVolatileHelperState() {
        helperForeground = false
        helperCapabilities = []
        refreshActionAvailability()
    }

    @MainActor
    private func isOperationAvailable(_ operation: BridgeOperation) -> Bool {
        if operation == .helperStatus { return true }
        guard helperForeground else { return false }
        guard !helperRecoveryUnavailable else { return false }
        if BridgeOperation.mutationCapabilities.contains(operation) {
            return hasMutationAuthorization(
                operation,
                for: dcxAudioUnit?.controlState.view()
            )
        }
        return configuredTarget != nil && helperCapabilities.contains(operation)
    }

    @MainActor
    private func hasMutationAuthorization(
        _ operation: BridgeOperation,
        for state: DCXControlStateView?
    ) -> Bool {
        let localRecoveryActive = state?.recoveryActive == true
        if let helperRecovery {
            guard !localRecoveryActive
                    || (helperRecovery.transactionID == state?.transactionID
                        && helperRecovery.target == state?.projectState?.target) else {
                return false
            }
            return Set(helperRecovery.capabilities).contains(operation)
        }
        if localRecoveryActive {
            return operation != .apply
                && cachedMutationTarget == state?.projectState?.target
        }
        let requiredTarget = state?.projectState?.target ?? configuredTarget
        return configuredTarget == requiredTarget
            && requiredTarget != nil
            && BridgeOperation.mutationCapabilities.isSubset(of: helperCapabilities)
    }

    @MainActor
    private func refreshActionAvailability() {
        let state = dcxAudioUnit?.controlState.view()
        let localRecoveryActive = state?.recoveryActive == true
        let advertisedRecoveryActive = helperRecovery != nil
        let recoveryAuthorityMatches = !localRecoveryActive
            || helperRecovery == nil
            || (helperRecovery?.transactionID == state?.transactionID
                && helperRecovery?.target == state?.projectState?.target)
        let recoveryActive = localRecoveryActive
            || advertisedRecoveryActive
            || helperRecoveryUnavailable
        for (operation, button) in capabilityButtons {
            let phaseAllows: Bool
            switch operation {
            case .helperStatus:
                phaseAllows = true
            case .readback, .rollback:
                phaseAllows = recoveryActive && recoveryAuthorityMatches
            case .identitySearch, .snapshotCapture, .diffPreview, .apply, .feedbackPlan:
                phaseAllows = !recoveryActive
            }
            button.isEnabled = !bridgeRequestInFlight
                && phaseAllows
                && isOperationAvailable(operation)
            if BridgeOperation.mutationCapabilities.contains(operation) {
                button.isHidden = !hasMutationAuthorization(operation, for: state)
            }
        }
        localActionButtons.forEach {
            $0.isEnabled = !bridgeRequestInFlight
                && !recoveryActive
                && configuredTarget != nil
        }
        let activeAudition = localRecoveryActive && state?.projectState?.desired.profileID == O4EqualizerBank.profileID
        capabilityButtons[.rollback]?.title = activeAudition ? "Undo O4 Edit" : "Rollback"
        keepO4Button?.isHidden = !activeAudition
        keepO4Button?.isEnabled = !bridgeRequestInFlight && !helperRecoveryUnavailable
            && recoveryAuthorityMatches && isOperationAvailable(.readback)
            && state?.deviceStateUncertain == false && state?.currentSnapshot?.digest == state?.diff?.desiredSnapshotDigest
        inspectOutputsButton?.isEnabled = !bridgeRequestInFlight && !recoveryActive && isOperationAvailable(.snapshotCapture)
        editO4Button?.isEnabled = !bridgeRequestInFlight && !recoveryActive && isOperationAvailable(.snapshotCapture)
        stageNotchButton?.isEnabled = !bridgeRequestInFlight
            && !recoveryActive
            && validPendingNotchPlan(state) != nil
        // A prior plan can only be on the device in a snapshot taken after the
        // one it was planned from.
        let canRecur: Bool = {
            guard let state, let plan = state.projectState?.notchPlan, let target = configuredTarget,
                  let baseline = currentPlanningBaseline(for: target, state: state) else { return false }
            return baseline.digest != plan.baselineSnapshotDigest
        }()
        if !canRecur { recurrenceCheckbox.state = .off }
        recurrenceCheckbox.isEnabled = canRecur && !bridgeRequestInFlight && !recoveryActive
    }

    @MainActor
    private func isCurrent(_ context: ReadResponseContext) -> Bool {
        dcxAudioUnit === context.audioUnit
            && context.audioUnit.controlState.view().restorationGeneration == context.restorationGeneration
    }

    @MainActor
    private func report(_ message: String, for context: ReadResponseContext) {
        guard dcxAudioUnit === context.audioUnit else {
            refreshLabels()
            return
        }
        statusLabel.stringValue = presentation.statusAfterReadResult(
            message,
            requestRestorationGeneration: context.restorationGeneration,
            state: context.audioUnit.controlState.view()
        )
    }

    @MainActor
    private func report(_ message: String) {
        guard let state = dcxAudioUnit?.controlState.view() else {
            statusLabel.stringValue = message
            return
        }
        statusLabel.stringValue = presentation.statusAfterExplicitResult(message, state: state)
    }

    @MainActor
    private func refreshLabels() {
        guard let state = dcxAudioUnit?.controlState.view() else {
            refreshActionAvailability()
            return
        }
        statusLabel.stringValue = presentation.statusAfterStateRefresh(
            statusLabel.stringValue,
            state: state
        )
        currentLabel.stringValue = state.deviceStateUncertain
            ? "Current: unresolved after a device write"
            : "Current: " + (state.currentSnapshot?.digest ?? "not captured")
        desiredLabel.stringValue = state.projectState.map {
            "Desired: \($0.desired.schemaVersion) \($0.desired.digest)"
        } ?? "Desired: not staged"
        diffTextView.string = render(diff: state.diff)
        if validPendingNotchPlan(state) == nil { pendingNotchPlan = nil }
        notchTextView.string = renderNotches(state: state)
        refreshActionAvailability()
    }

    private func render(diff: SemanticDiff?) -> String {
        guard let diff else { return "Diff: not previewed" }
        guard !diff.changes.isEmpty else { return "Diff: no semantic changes" }
        let changes = diff.changes.enumerated().map { index, change in
            switch change {
            case let .peqSlot(slot):
                return "\(index + 1). \(slot.path)\n   \(render(slot.before)) → \(render(slot.after))"
            case let .field(field):
                return "\(index + 1). O\(field.output) \(field.field) (channel \(field.channel), parameter \(field.parameter)): \(field.before) → \(field.after)"
            }
        }
        return (["Diff: \(diff.changes.count) semantic change\(diff.changes.count == 1 ? "" : "s")"] + changes)
            .joined(separator: "\n")
    }

    /// Read-only list: the pending (unstaged) plan when one exists, else the
    /// plan staged in the Logic project.
    private func renderNotches(state: DCXControlStateView) -> String {
        let pending = pendingNotchPlan.map { ($0.response.plan, "planned, not staged") }
        let staged = state.projectState?.notchPlan.map { ($0, "staged in project") }
        guard let entry = pending ?? staged else { return "O4 notches: none planned" }
        let (plan, phase) = entry
        var lines = [
            "O4 notches (\(phase)): \(plan.notches.count) planned, \(plan.dropped.count) dropped",
            "  plan \(plan.planDigest)",
            "  baseline \(plan.baselineSnapshotDigest)",
            "  operator bands kept: "
                + (plan.operatorBandCount == 0 ? "none" : "1...\(plan.operatorBandCount)")
                + " (PEQ was \(plan.eqEnabledBefore ? "on" : "off"), count \(plan.eqCountBefore))",
        ]
        if let current = state.currentSnapshot?.digest, current != plan.baselineSnapshotDigest,
           staged != nil, pending == nil {
            lines.append("  current snapshot differs from the plan baseline; replan before previewing")
        }
        for notch in plan.notches {
            let level = notch.levelDb.map { String(format: ", level %.1f", $0) } ?? ""
            lines.append(String(
                format: "  band %d  %8.1f Hz  cut %5.1f dB  Q %.1f  (measured %.1f Hz, seen %d×%@)",
                Int(notch.band), notch.encodedFrequencyHz, notch.encodedGainDb, notch.encodedQ,
                notch.frequencyHz, Int(notch.occurrences), level
            ))
        }
        for peak in plan.dropped {
            lines.append(String(format: "  dropped %8.1f Hz  (%@)", peak.frequencyHz, peak.reason.rawValue))
        }
        return lines.joined(separator: "\n")
    }

    private func render(_ value: JSONValue) -> String {
        guard let data = try? BridgeJSONCodec.encoder().encode(value),
              let text = String(data: data, encoding: .utf8) else {
            return "<unrenderable JSON>"
        }
        return text
    }
}
