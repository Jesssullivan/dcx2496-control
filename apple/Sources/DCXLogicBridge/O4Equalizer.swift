import Foundation

/// Codes use the same grid as dcx-core's peq_bank. The graph models the analog
/// filter magnitude. The unit's actual digital response needs a measurement.
public struct O4Band: Codable, Equatable, Sendable {
    public var frequency, q, gain, kind, slope: UInt16

    public init(frequency: UInt16, q: UInt16, gain: UInt16, kind: UInt16, slope: UInt16) {
        self.frequency = frequency
        self.q = q
        self.gain = gain
        self.kind = kind
        self.slope = slope
    }

    public var hertz: Double { 20 * pow(2, Double(frequency) / 32) }
    public var quality: Double { 0.1 * pow(10, Double(q) / 20) }
    public var decibels: Double { Double(gain) / 10 - 15 }

    public func magnitudeDB(at hz: Double) -> Double {
        let r = hz / hertz
        let amplitude = pow(10, decibels / 20)
        if kind == 1 {
            let detune = quality * (r - 1 / r)
            return 10 * log10((detune * detune + amplitude) / (detune * detune + 1 / amplitude))
        }
        let ratio = kind == 0 ? r : 1 / r
        let corner = pow(ratio, slope == 0 ? 2 : 4)
        return 10 * log10((amplitude + corner) / (1 / amplitude + corner))
    }

    fileprivate var valid: Bool { frequency <= 320 && q <= 40 && gain <= 300 && kind <= 2 && slope <= 1 }
}

public struct O4EqualizerBank: Codable, Equatable, Sendable {
    public let snapshotDigest: String
    public let enabled: Bool
    public let bands: [O4Band]

    public init(snapshotDigest: String, enabled: Bool, bands: [O4Band]) {
        self.snapshotDigest = snapshotDigest
        self.enabled = enabled
        self.bands = bands
    }

    public func validate(for digest: String) throws {
        try BridgeDigest.validate(snapshotDigest)
        guard snapshotDigest == digest, bands.count <= 8, bands.allSatisfy({ $0.valid }) else {
            throw BridgeValidationError.invalidProfile("O4 bank does not match the snapshot or reviewed range")
        }
    }

    public static let profileID = "o4-eq-audition"

    /// Only the selected active band may change. Every audition and its inverse
    /// bound the rise to 3 dB, including a cut that moves in frequency.
    public func desiredProfile(slot: Int, proposed: O4Band) throws -> DesiredProfileV2 {
        try validate(for: snapshotDigest)
        guard enabled, bands.indices.contains(slot), proposed.valid, proposed.gain <= 150 else {
            throw BridgeValidationError.invalidProfile("Choose an enabled O4 band and a cut or unity gain")
        }
        let old = bands[slot]
        let sameShape = old.frequency == proposed.frequency && old.kind == proposed.kind
            && old.q == proposed.q && old.slope == proposed.slope
        guard old.gain <= 150, abs(Int(proposed.gain) - Int(old.gain)) <= 30,
              sameShape || min(old.gain, proposed.gain) >= 120 else {
            throw BridgeValidationError.invalidProfile("Change gain by at most 3 dB. Bring a deeper cut within 3 dB of unity before reshaping it.")
        }
        let fields: [(PeqAddressV2.BandField, UInt16, UInt16)] = [
            (.gain, old.gain, proposed.gain), (.frequency, old.frequency, proposed.frequency),
            (.q, old.q, proposed.q), (.kind, old.kind, proposed.kind), (.slope, old.slope, proposed.slope),
        ]
        let channel = PeqAddressV2.channel(output: DesiredProfileV2.targetOutput)
        let actions = fields.compactMap { field, before, after -> DirectParameterActionV2? in
            guard before != after else { return nil }
            return .init(channel: channel, parameter: PeqAddressV2.parameter(band: UInt8(slot + 1), field: field), value: after)
        }
        guard !actions.isEmpty else { throw BridgeValidationError.invalidProfile("The band matches its baseline") }
        return try .init(profileID: Self.profileID, revision: snapshotDigest, bank: .init(
            targetOutput: DesiredProfileV2.targetOutput, parameterChannel: channel, actions: actions
        ))
    }
}
