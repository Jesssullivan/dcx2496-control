import DCXLogicBridge
import Foundation
import XCTest

final class OutputInspectionTests: XCTestCase {
    let digest = "sha256/" + String(repeating: "a", count: 64)

    func testSnapshotBindingAndUnavailableBank() throws {
        let curve = Array(repeating: 0.0, count: 321)
        let state: [String: Any] = ["schema": "dcx.typed-state/v1", "evidence_class": "synthetic",
                                    "snapshot_digest": digest, "inputs": [:],
                                    "outputs": (1...6).map { ["output": $0, "fields": [:]] as [String: Any] }]
        var data: [String: Any] = ["schema": "dcx.output-inspection/v1", "state": state,
                                   "frequency_hz": (0...320).map { 20 * pow(2, Double($0) / 32) },
                                   "peq_db": [curve, curve, NSNull(), curve, curve, curve] as [Any]]
        func decode() throws -> OutputInspection {
            try JSONDecoder().decode(OutputInspection.self, from: JSONSerialization.data(withJSONObject: data))
        }
        let inspected = try decode()
        try inspected.validate(for: digest)
        XCTAssertNil(inspected.peq_db[2])
        XCTAssertThrowsError(try inspected.validate(for: "sha256/" + String(repeating: "b", count: 64)))
        data["peq_db"] = [curve, curve]
        XCTAssertThrowsError(try decode().validate(for: digest))
    }
}

extension OutputInspectionTests {
    func testRustSnapshotProjectionWhenSupplied() throws {
        guard let path = ProcessInfo.processInfo.environment["DCX_OUTPUT_INSPECTION_FIXTURE"] else {
            throw XCTSkip("Run the native cross-language check with the dcxctl synthetic snapshot projection")
        }
        let model = try JSONDecoder().decode(OutputInspection.self, from: Data(contentsOf: URL(fileURLWithPath: path)))
        try model.validate(for: model.state.snapshot_digest)
        XCTAssertEqual(model.peq_db.count, 6)
        XCTAssertNotNil(model.state.inputs["input_c.gain"])
        XCTAssertNotNil(model.state.outputs[3].fields["high_pass.frequency"])
        XCTAssertNil(model.state.outputs[4].fields["limiter.enabled"])
    }
}
