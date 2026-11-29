import Foundation

/// The dcxctl write show --eq-curves projection. A missing curve identifies
/// an unreadable bank. Each non-nil curve includes enabled PEQ sections only.
public struct OutputInspection: Codable, Equatable, Sendable {
    public struct Output: Codable, Equatable, Sendable {
        public let output: Int
        public let fields: [String: JSONValue]
    }
    public struct State: Codable, Equatable, Sendable {
        public let schema, snapshot_digest, evidence_class: String
        public let outputs: [Output]
        public let inputs: [String: JSONValue]
    }
    public let schema: String
    public let state: State
    public let frequency_hz: [Double]
    public let peq_db: [[Double]?]

    public func validate(for digest: String) throws {
        try BridgeDigest.validate(digest)
        guard schema == "dcx.output-inspection/v1", state.schema == "dcx.typed-state/v1",
              state.snapshot_digest == digest, state.outputs.map(\.output) == Array(1...6),
              frequency_hz.count == 321, frequency_hz.first == 20, frequency_hz.last == 20_480,
              zip(frequency_hz, frequency_hz.dropFirst()).allSatisfy({ $0.0 < $0.1 }),
              peq_db.count == 6, peq_db.compactMap({ $0 }).allSatisfy({ curve in
                  curve.count == frequency_hz.count && curve.allSatisfy { $0.isFinite && abs($0) <= 135 }
              }) else { throw BridgeMessageError.invalidResponse }
    }
}
