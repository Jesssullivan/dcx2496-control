import AppKit
import DCXLogicBridge

@MainActor
final class O4EqualizerEditor: NSView {
    private let bank: O4EqualizerBank
    private let slot = NSPopUpButton(frame: .zero, pullsDown: false)
    private let kind = NSPopUpButton(frame: .zero, pullsDown: false)
    private let slope = NSPopUpButton(frame: .zero, pullsDown: false)
    private let graph = CurveView()
    private let frequency = NSSlider(value: 0, minValue: 0, maxValue: 320, target: nil, action: nil)
    private let gain = NSSlider(value: 0, minValue: 0, maxValue: 150, target: nil, action: nil)
    private let q = NSSlider(value: 0, minValue: 0, maxValue: 40, target: nil, action: nil)
    private let values = NSTextField(labelWithString: "")
    private let status = NSTextField(wrappingLabelWithString: "")
    var validEdit: ((Bool) -> Void)? { didSet { edit() } }

    init(bank: O4EqualizerBank, proposal: OutputEQProposal? = nil) {
        self.bank = bank
        super.init(frame: NSRect(x: 0, y: 0, width: 520, height: 318))
        slot.addItems(withTitles: bank.bands.indices.map { "Band " + String($0 + 1) })
        kind.addItems(withTitles: ["Low shelf", "Bell", "High shelf"])
        slope.addItems(withTitles: ["6 dB/octave", "12 dB/octave"])
        slot.target = self
        slot.action = #selector(selectSlot)
        for control: NSControl in [kind, slope, frequency, gain, q] {
            control.target = self
            control.action = #selector(edit)
        }
        for slider in [frequency, gain, q] { slider.isContinuous = true }
        let selectors = NSStackView(views: [slot, kind, slope])
        selectors.orientation = .horizontal
        let labels = [("Frequency", frequency), ("Gain", gain), ("Q", q)]
        let rows: [[NSView]] = labels.map { [NSTextField(labelWithString: $0.0), $0.1] }
        let controls = NSGridView(views: rows)
        let stack = NSStackView(views: [graph, selectors, controls, values, status])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 7
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: leadingAnchor), stack.trailingAnchor.constraint(equalTo: trailingAnchor),
            stack.topAnchor.constraint(equalTo: topAnchor), graph.widthAnchor.constraint(equalTo: widthAnchor),
            graph.heightAnchor.constraint(equalToConstant: 140), controls.widthAnchor.constraint(equalTo: widthAnchor),
        ])
        status.textColor = .secondaryLabelColor
        selectSlot()
        if let proposal {
            slot.selectItem(at: proposal.band - 1)
            let band = proposal.o4Band
            frequency.integerValue = Int(band.frequency)
            gain.integerValue = Int(band.gain)
            q.integerValue = Int(band.q)
            kind.selectItem(at: Int(band.kind))
            slope.selectItem(at: Int(band.slope))
            edit()
        }
    }

    required init?(coder: NSCoder) { nil }

    func desiredProfile() throws -> DesiredProfileV2 {
        try bank.desiredProfile(slot: slot.indexOfSelectedItem, proposed: proposed)
    }

    private var proposed: O4Band {
        .init(frequency: UInt16(frequency.doubleValue.rounded()), q: UInt16(q.doubleValue.rounded()),
              gain: UInt16(gain.doubleValue.rounded()), kind: UInt16(kind.indexOfSelectedItem),
              slope: UInt16(slope.indexOfSelectedItem))
    }

    @objc private func selectSlot() {
        let band = bank.bands[slot.indexOfSelectedItem]
        frequency.integerValue = Int(band.frequency)
        gain.integerValue = min(150, Int(band.gain))
        q.integerValue = Int(band.q)
        kind.selectItem(at: Int(band.kind))
        slope.selectItem(at: Int(band.slope))
        edit()
    }

    @objc private func edit() {
        let band = proposed
        values.stringValue = String(format: "%.1f Hz    %.1f dB    Q %.2f", band.hertz, band.decibels, band.quality)
        q.isEnabled = band.kind == 1
        slope.isEnabled = band.kind != 1
        graph.baseline = bank.bands
        graph.proposed = bank.bands
        graph.proposed[slot.indexOfSelectedItem] = band
        graph.needsDisplay = true
        do {
            _ = try desiredProfile()
            status.stringValue = ""
            validEdit?(true)
        } catch BridgeValidationError.invalidProfile(let reason) {
            status.stringValue = reason
            validEdit?(false)
        } catch {
            status.stringValue = "Capture the O4 baseline again."
            validEdit?(false)
        }
    }
}

private final class CurveView: NSView {
    var baseline: [O4Band] = []
    var proposed: [O4Band] = []

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        let plot = bounds.insetBy(dx: 32, dy: 16)
        guard plot.width > 0, plot.height > 0 else { return }
        let size = 160
        let curves = [baseline, proposed].map { bands in
            (0...size).map { step -> Double in
                let hz = 20 * pow(1024, Double(step) / Double(size))
                return bands.reduce(0) { $0 + $1.magnitudeDB(at: hz) }
            }
        }
        let low = min(-6, floor((curves.flatMap { $0 }.min() ?? 0) / 3) * 3)
        let high = max(0, ceil((curves.flatMap { $0 }.max() ?? 0) / 3) * 3)
        let attrs: [NSAttributedString.Key: Any] = [.font: NSFont.systemFont(ofSize: 10), .foregroundColor: NSColor.secondaryLabelColor]
        for (db, y) in [(low, plot.minY), (high, plot.maxY)] {
            String(format: "%.0f", db).draw(at: NSPoint(x: 1, y: y - 6), withAttributes: attrs)
        }
        "20 Hz".draw(at: NSPoint(x: plot.minX, y: 0), withAttributes: attrs)
        "20 kHz".draw(at: NSPoint(x: plot.maxX - 36, y: 0), withAttributes: attrs)
        NSColor.separatorColor.setStroke()
        NSBezierPath(rect: plot).stroke()
        for (index, values) in curves.enumerated() {
            let line = NSBezierPath()
            for (step, db) in values.enumerated() {
                let point = NSPoint(x: plot.minX + CGFloat(step) / CGFloat(size) * plot.width,
                                    y: plot.minY + (db - low) / (high - low) * plot.height)
                if step == 0 { line.move(to: point) } else { line.line(to: point) }
            }
            (index == 0 ? NSColor.secondaryLabelColor : NSColor.controlAccentColor).setStroke()
            line.lineWidth = index == 0 ? 3 : 1.5
            line.stroke()
        }
    }
}
