import AppKit

/// The catalog comes from dcxctl and describes protocol coverage before a capture.
struct ChannelCapabilityMenu: Decodable {
    struct Lane: Decodable {
        struct Control: Decodable { let label: String }
        struct Link: Decodable { let driver, follower, evidence: String }
        let linked_crossovers: [Link]
        let lane, scope: String
        let reviewed: [Control]
    }

    let schema_version, evidence: String
    let channels: [Lane]
    let unreviewed: [String]

    static func make(bundle: Bundle) -> NSPopUpButton {
        let button = NSPopUpButton(frame: .zero, pullsDown: true)
        button.addItem(withTitle: "Channel controls")
        guard let url = bundle.url(forResource: "channel-capabilities", withExtension: "json"),
              let data = try? Data(contentsOf: url),
              let catalog = try? JSONDecoder().decode(Self.self, from: data),
              catalog.schema_version == "dcx.channel-capabilities/v1" else {
            button.isEnabled = false
            button.toolTip = "Channel control catalog unavailable"
            return button
        }
        button.toolTip = catalog.evidence
        for lane in catalog.channels {
            let item = NSMenuItem(title: "\(lane.lane) · \(lane.scope)", action: nil, keyEquivalent: "")
            let controls = NSMenu()
            let labels = lane.reviewed.map(\.label)
            for label in labels.isEmpty ? ["No reviewed controls"] : labels {
                controls.addItem(withTitle: label, action: nil, keyEquivalent: "")
            }
            for link in lane.linked_crossovers {
                let description = "\(link.driver) → \(link.follower) · \(link.evidence.replacingOccurrences(of: "_", with: " "))"
                controls.addItem(withTitle: description, action: nil, keyEquivalent: "")
            }
            item.submenu = controls
            button.menu?.addItem(item)
        }
        button.menu?.addItem(.separator())
        let pending = NSMenuItem(title: "Controls awaiting protocol review", action: nil, keyEquivalent: "")
        let names = NSMenu()
        for control in catalog.unreviewed {
            names.addItem(withTitle: control.replacingOccurrences(of: "_", with: " "), action: nil, keyEquivalent: "")
        }
        pending.submenu = names
        button.menu?.addItem(pending)
        return button
    }
}
