import AppKit
import DCXLogicBridge

@MainActor
final class OutputInspectionView: NSView {
    let snapshot: OutputInspection
    private let lanes = NSPopUpButton(frame: .zero, pullsDown: false)
    private let graph = OutputResponsePlot()
    private let details = NSTextView()

    var selectedLane: Int { lanes.indexOfSelectedItem }

    init(snapshot: OutputInspection, selectedLane: Int) {
        self.snapshot = snapshot
        super.init(frame: NSRect(x: 0, y: 0, width: 540, height: 390))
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
        let stack = NSStackView(views: [lanes, graph, scroll])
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

    override func draw(_ dirtyRect: NSRect) {
        NSColor.controlBackgroundColor.setFill()
        bounds.fill()
        let font: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 10), .foregroundColor: NSColor.labelColor]
        guard let samples, let maximum = samples.map({ abs($0) }).max(), samples.count > 1 else {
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
        let path = NSBezierPath()
        for (i, value) in samples.enumerated() {
            let point = CGPoint(x: area.minX + CGFloat(i) / CGFloat(samples.count - 1) * area.width,
                                y: area.midY + CGFloat(value / scale) * area.height / 2)
            if i == 0 { path.move(to: point) } else { path.line(to: point) }
        }
        NSColor.controlAccentColor.setStroke()
        path.lineWidth = 2
        path.stroke()
        for (value, y) in [(scale, area.maxY), (0, area.midY), (-scale, area.minY)] {
            (String(format: "%.0f dB", value) as NSString).draw(at: CGPoint(x: 0, y: y - 5), withAttributes: font)
        }
        for (label, fraction) in [("20 Hz", 0.0), ("640 Hz", 0.5), ("20.48 kHz", 1.0)] {
            let x = area.minX + CGFloat(fraction) * area.width
            (label as NSString).draw(at: CGPoint(x: x - 16, y: 0), withAttributes: font)
        }
    }
}
