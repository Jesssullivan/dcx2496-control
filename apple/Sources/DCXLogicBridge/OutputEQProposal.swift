import Foundation

public struct EQBandCodes: Codable, Equatable, Sendable {
    public let frequency_code, gain_code, q_code, kind_code, slope_code: UInt16
    public init(frequency: UInt16, gain: UInt16, q: UInt16, kind: UInt16, slope: UInt16) {
        (frequency_code, gain_code, q_code, kind_code, slope_code) = (frequency, gain, q, kind, slope)
    }
}

public struct OutputEQProposal: Codable, Equatable, Sendable {
    public let snapshot_digest: String
    public let output, band: Int
    public let codes: EQBandCodes
    public let activate: Bool
    public init(digest: String, output: Int, band: Int, codes: EQBandCodes, activate: Bool) {
        (snapshot_digest, self.output, self.band, self.codes, self.activate) = (digest, output, band, codes, activate)
    }
    public var o4Band: O4Band {
        .init(frequency: codes.frequency_code, q: codes.q_code, gain: codes.gain_code,
              kind: codes.kind_code, slope: codes.slope_code)
    }

    public func validate() throws {
        try BridgeDigest.validate(snapshot_digest)
        guard (1...6).contains(output), (1...9).contains(band),
              codes.frequency_code <= 320, codes.gain_code <= 150, codes.q_code <= 40,
              codes.kind_code <= 2, codes.slope_code <= 1 else { throw BridgeMessageError.invalidResponse }
    }
}

public struct OutputEQPreviewRequest: Codable, Equatable, Sendable {
    public let target: DCXTargetReference
    public let proposal: OutputEQProposal
    public init(target: DCXTargetReference, proposal: OutputEQProposal) {
        self.target = target
        self.proposal = proposal
    }
}

/// Only the Rust typed planner can supply a write plan. The AU offers no
/// Apply entry point for this read-only preview.
public struct OutputEQDiff: Codable, Equatable, Sendable {
    public struct Field: Codable, Equatable, Sendable {
        public let field: String
        public let output, before_code, after_code: Int
    }
    public let request: OutputEQProposal
    public let predicted_db: [Double]
    public let write_plan: JSONValue?
    public let writes: [Field]
    public let reason: String

    func validate() throws {
        try request.validate()
        guard predicted_db.count == 321, predicted_db.allSatisfy({ $0.isFinite && abs($0) <= 135 }),
              !reason.isEmpty, reason.utf8.count <= 2048, writes.count <= 7,
              writes.allSatisfy({ $0.output == request.output }),
              write_plan != nil || writes.isEmpty,
              request.output <= 4 || write_plan == nil else { throw BridgeMessageError.invalidResponse }
    }
}

public struct OutputEQPreviewResponse: Codable, Equatable, Sendable {
    public let proposalDiff: OutputEQDiff
    public let receipt: CommandReceiptV1
    public init(proposalDiff: OutputEQDiff, receipt: CommandReceiptV1) {
        self.proposalDiff = proposalDiff
        self.receipt = receipt
    }
}
