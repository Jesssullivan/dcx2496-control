import DCXLogicBridge
import Foundation

/// Reads the projection produced by dcxctl feedback inspect. The helper sends
/// only the active slots and the identity of the snapshot across the bridge.
struct O4BankInspection: Decodable {
    struct Slot: Decodable {
        struct Codes: Decodable { let frequency_code, q_code, gain_code, kind_code, slope_code: UInt16 }
        let band: Int
        let active: Bool
        let codes: Codes
    }
    let schema_version, snapshot_digest: String
    let target_output, parameter_channel, eq_count: Int
    let eq_enabled: Bool
    let bands: [Slot]

    func bank(for digest: String) throws -> O4EqualizerBank {
        guard schema_version == "dcx.peq-bank-state/v1", target_output == 4, parameter_channel == 8,
              (0...8).contains(eq_count), bands.count == 9, bands.enumerated().allSatisfy({
                  $0.element.band == $0.offset + 1 && $0.element.active == ($0.offset < eq_count)
              }) else { throw BridgeValidationError.invalidProfile("Unexpected O4 bank") }
        let bank = O4EqualizerBank(snapshotDigest: snapshot_digest, enabled: eq_enabled, bands: bands.prefix(eq_count).map {
            let c = $0.codes
            return .init(frequency: c.frequency_code, q: c.q_code, gain: c.gain_code, kind: c.kind_code, slope: c.slope_code)
        })
        try bank.validate(for: digest)
        return bank
    }
}
