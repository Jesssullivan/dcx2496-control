import AppKit
import DCXLogicBridge

@MainActor
final class OutputInspectionView: NSView, NSTextFieldDelegate {
    let snapshot: OutputInspection
    private let lanes = NSPopUpButton(frame: .zero, pullsDown: false)
    private let graph = OutputResponsePlot()
    private let details = NSTextView()

    private let slot = NSPopUpButton(frame: .zero, pullsDown: false)
    private let shape = NSPopUpButton(frame: .zero, pullsDown: false)
    private let slope = NSPopUpButton(frame: .zero, pullsDown: false)
    private let frequency = NSTextField(), gain = NSTextField(), q = NSTextField()
    private let activate = NSButton(checkboxWithTitle: "Activate band", target: nil, action: nil)
    private let preview = NSButton(title: "Preview proposal", target: nil, action: nil)
    private let copyProposal = NSButton(title: "Copy proposal", target: nil, action: nil)
    private let feedback = NSTextField(wrappingLabelWithString: "")
    private let editor = NSStackView()
    private var accepted: OutputEQProposal?
    var auditionProposal: OutputEQProposal? { accepted?.output == 4 ? accepted : nil }
    var auditionAvailability: ((Bool) -> Void)?
    private var revision = 0
    var requestPreview: ((OutputEQProposal, @escaping (OutputEQDiff?, String?) -> Void) -> Void)?
    var selectedLane: Int { lanes.indexOfSelectedItem }

    init(snapshot: OutputInspection, selectedLane: Int) {
        self.snapshot = snapshot
        super.init(frame: NSRect(x: 0, y: 0, width: 560, height: 530))
        lanes.addItems(withTitles: snapshot.state.outputs.map { "O\($0.output) · shared output bus" })
        lanes.addItems(withTitles: ["Input A", "Input B", "Input C", "Input SUM"])
        lanes.selectItem(at: selectedLane)
        lanes.target = self
        lanes.action = #selector(selectLane)
        details.isEditable = false
        details.font = .monospacedSystemFont(ofSize: 12, weight: .regular)
        let scroll = NSScrollView()
        scroll.hasVerticalScroller = true
        scroll.documentView = details
        details.isVerticallyResizable = true
        details.autoresizingMask = [.width]
        details.textContainer?.widthTracksTextView = true
        slot.addItems(withTitles: (1...9).map { "Band " + String($0) })
        shape.addItems(withTitles: ["Low shelf", "Bell", "High shelf"])
        slope.addItems(withTitles: ["6 dB/oct", "12 dB/oct"])
        for field in [frequency, gain, q] {
            field.delegate = self
            field.widthAnchor.constraint(equalToConstant: 64).isActive = true
        }
        slot.target = self
        slot.action = #selector(loadBand)
        for control: NSControl in [shape, slope, activate] {
            control.target = self
            control.action = #selector(clearPreview)
        }
        preview.target = self
        preview.action = #selector(plan)
        copyProposal.target = self
        copyProposal.action = #selector(copyDocument)
        let filters = NSStackView(views: [slot, shape, slope, activate])
        let values = NSStackView(views: [NSTextField(labelWithString: "Hz"), frequency,
                                         NSTextField(labelWithString: "dB"), gain, NSTextField(labelWithString: "Q"), q])
        let actions = NSStackView(views: [preview, copyProposal])
        editor.orientation = .vertical
        editor.alignment = .leading
        for row in [filters, values, actions] { row.orientation = .horizontal; editor.addArrangedSubview(row) }
        editor.addArrangedSubview(feedback)
        let stack = NSStackView(views: [lanes, graph, editor, scroll])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: topAnchor), stack.bottomAnchor.constraint(equalTo: bottomAnchor),
            stack.leadingAnchor.constraint(equalTo: leadingAnchor), stack.trailingAnchor.constraint(equalTo: trailingAnchor),
            graph.widthAnchor.constraint(equalTo: widthAnchor), graph.heightAnchor.constraint(equalToConstant: 155),
            scroll.widthAnchor.constraint(equalTo: widthAnchor),
        ])
        selectLane()
    }

    required init?(coder: NSCoder) { nil }

    @objc private func selectLane() {
        let index = lanes.indexOfSelectedItem
        editor.isHidden = !snapshot.state.outputs.indices.contains(index) || snapshot.peq_db[index] == nil
        slot.selectItem(at: 0)
        loadBand()
        let summary: String
        if snapshot.state.outputs.indices.contains(index) {
            let output = snapshot.state.outputs[index]
            graph.samples = snapshot.peq_db[index]
            var lines: [String] = []
            let eqFields = ["eq_enabled", "eq_count", "peq"]
            for name in eqFields + output.fields.keys.filter({ !eqFields.contains($0) }).sorted() {
                guard let field = output.fields[name] else { continue }
                if name == "peq", case let .array(bands) = field {
                    for case let .object(band) in bands where band["active"] == .bool(true) {
                        let kind = Self.format(band["kind"]).replacingOccurrences(of: "_", with: " ")
                        let gain = Self.format(band["gain_db"])
                        let hz = Self.format(band["frequency_hz"])
                        var shape = "Q \(Self.format(band["q"]))"
                        if kind != "bell", case let .object(codes) = band["codes"],
                           case let .number(slope) = codes["slope_code"] {
                            shape = slope == 0 ? "6 dB/octave" : "12 dB/octave"
                        }
                        lines.append("Band \(Self.format(band["band"]))   \(kind)   \(hz) Hz   \(gain) dB   \(shape)")
                    }
                } else {
                    let label = name.replacingOccurrences(of: "_", with: " ").replacingOccurrences(of: ".", with: " ").capitalized
                    lines.append("\(label)   \(Self.format(field))")
                }
            }
            if output.fields["limiter.enabled"] == nil {
                lines.append("Crossover, delay and limiter readouts unavailable on O\(output.output).")
            }
            summary = lines.joined(separator: "\n")
        } else {
            graph.samples = nil
            let inputs = ["a", "b", "c", "sum"]
            let inputIndex = index - snapshot.state.outputs.count
            guard inputs.indices.contains(inputIndex) else { return }
            let name = inputs[inputIndex]
            let gain = snapshot.state.inputs["input_\(name).gain"]
            summary = "Input gain   \(Self.format(gain))\nInput EQ and dynamics readouts unavailable."
        }
        graph.needsDisplay = true
        details.string = summary + "\nDynamic EQ and compressor readouts unavailable."
        details.scrollToBeginningOfDocument(nil)
    }

    func controlTextDidChange(_ obj: Notification) { clearPreview() }

    @objc private func clearPreview() {
        revision += 1
        accepted = nil
        auditionAvailability?(false)
        copyProposal.isEnabled = false
        graph.proposed = nil
        graph.needsDisplay = true
        slope.isEnabled = shape.indexOfSelectedItem != 1
        q.isEnabled = shape.indexOfSelectedItem == 1
        feedback.stringValue = ""
    }

    @objc private func loadBand() {
        clearPreview()
        let index = selectedLane
        guard snapshot.state.outputs.indices.contains(index),
              case let .array(bands) = snapshot.state.outputs[index].fields["peq"],
              bands.indices.contains(slot.indexOfSelectedItem),
              case let .object(band) = bands[slot.indexOfSelectedItem],
              case let .object(codes) = band["codes"],
              case let .number(kind) = codes["kind_code"], case let .number(rolloff) = codes["slope_code"] else { return }
        frequency.stringValue = Self.format(band["frequency_hz"])
        gain.stringValue = Self.format(band["gain_db"])
        q.stringValue = Self.format(band["q"])
        shape.selectItem(at: Int(kind))
        slope.selectItem(at: Int(rolloff))
        activate.state = .off
        clearPreview()
    }

    @objc private func plan() {
        clearPreview()
        guard let hz = Double(frequency.stringValue), (20...20480).contains(hz),
              let db = Double(gain.stringValue), (-15...0).contains(db),
              let quality = Double(q.stringValue), (0.1...10).contains(quality) else {
            feedback.stringValue = "Enter 20–20,480 Hz, −15 to 0 dB and Q 0.1–10."
            return
        }
        let codes = EQBandCodes(frequency: UInt16((32 * log2(hz / 20)).rounded()),
                                gain: UInt16(((db + 15) * 10).rounded()), q: UInt16((20 * log10(quality / 0.1)).rounded()),
                                kind: UInt16(shape.indexOfSelectedItem), slope: UInt16(slope.indexOfSelectedItem))
        let request = OutputEQProposal(digest: snapshot.state.snapshot_digest, output: selectedLane + 1,
                                       band: slot.indexOfSelectedItem + 1, codes: codes, activate: activate.state == .on)
        let activeRevision = revision
        guard let requestPreview else { feedback.stringValue = "Enable profile diff preview in the helper."; return }
        feedback.stringValue = "Computing proposal…"
        requestPreview(request) { [weak self] diff, failure in
            guard let self, self.revision == activeRevision else { return }
            guard let diff, diff.request == request else {
                self.feedback.stringValue = failure ?? "Proposal could not be verified."
                return
            }
            self.accepted = request
            self.auditionAvailability?(request.output == 4 && diff.write_plan != nil && !request.activate && !diff.writes.isEmpty)
            self.copyProposal.isEnabled = true
            self.graph.proposed = diff.predicted_db
            self.graph.needsDisplay = true
            let changes = diff.writes.map { "\($0.field) \($0.before_code) → \($0.after_code)" }.joined(separator: ", ")
            self.feedback.stringValue = "Blue shows the proposal. Gray shows the capture. " + diff.reason + (changes.isEmpty ? "" : "\n" + changes)
        }
    }

    @objc private func copyDocument() {
        guard let accepted, let data = try? JSONEncoder().encode(accepted),
              let text = String(data: data, encoding: .utf8) else { return }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }

    private static func format(_ value: JSONValue?) -> String {
        switch value {
        case let .string(s): return s
        case let .number(n): return String(format: "%g", n)
        case let .bool(b): return b ? "on" : "off"
        case let .object(fields):
            if fields["out_of_domain"] == .bool(true) {
                return "Outside reviewed range · code \(format(fields["code"]))"
            }
            let units = [("frequency_hz", "Hz"), ("gain_db", "dB"), ("threshold_db", "dB"),
                         ("release_ms_log_hypothesis", "ms (estimated)"), ("long_mm", "mm"), ("short_mm", "mm")]
            for (metric, unit) in units where fields[metric] != nil {
                return "\(format(fields[metric])) \(unit)"
            }
            for key in ["enabled", "bands", "filter", "source", "muted", "inverted"] where fields[key] != nil {
                return format(fields[key])
            }
            return "unavailable"
        default: return "unavailable"
        }
    }
}

private final class OutputResponsePlot: NSView {
    var samples: [Double]?
    var proposed: [Double]?

    override func draw(_ dirtyRect: NSRect) {
        NSColor.controlBackgroundColor.setFill()
        bounds.fill()
        let font: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 10), .foregroundColor: NSColor.labelColor]
        guard let samples, let maximum = (samples + (proposed ?? [])).map({ abs($0) }).max(), samples.count > 1 else {
            ("No reviewed PEQ curve" as NSString).draw(at: CGPoint(x: 12, y: bounds.midY), withAttributes: font)
            return
        }
        let scale = max(6, ceil(maximum / 3) * 3)
        let area = bounds.insetBy(dx: 34, dy: 17)
        let zero = NSBezierPath()
        zero.move(to: CGPoint(x: area.minX, y: area.midY))
        zero.line(to: CGPoint(x: area.maxX, y: area.midY))
        NSColor.separatorColor.setStroke()
        zero.stroke()
        func drawCurve(_ values: [Double], _ color: NSColor) {
            let path = NSBezierPath()
            for (i, value) in values.enumerated() {
                let point = CGPoint(x: area.minX + CGFloat(i) / CGFloat(samples.count - 1) * area.width,
                                    y: area.midY + CGFloat(value / scale) * area.height / 2)
                if i == 0 { path.move(to: point) } else { path.line(to: point) }
            }
            color.setStroke()
            path.lineWidth = 2
            path.stroke()
        }
        drawCurve(samples, proposed == nil ? .controlAccentColor : .secondaryLabelColor)
        if let proposed { drawCurve(proposed, .systemBlue) }
        for (value, y) in [(scale, area.maxY), (0, area.midY), (-scale, area.minY)] {
            (String(format: "%.0f dB", value) as NSString).draw(at: CGPoint(x: 0, y: y - 5), withAttributes: font)
        }
        for (label, fraction) in [("20 Hz", 0.0), ("640 Hz", 0.5), ("20.48 kHz", 1.0)] {
            let x = area.minX + CGFloat(fraction) * area.width
            (label as NSString).draw(at: CGPoint(x: x - 16, y: 0), withAttributes: font)
        }
    }
}
