import DCXLogicBridge
@testable import DCXLogicHelperCore
import Foundation
import XCTest

final class O4BankInspectionTests: XCTestCase {
    func testReadbackDigestAndSlotOrdering() throws {
        let digest = "sha256/" + String(repeating: "4", count: 64)
        let slots: [[String: Any]] = (1...9).map { [
            "band": $0, "active": $0 <= 2,
            "codes": ["frequency_code": 159, "q_code": 21, "gain_code": 140, "kind_code": 1, "slope_code": 0],
        ] }
        var doc: [String: Any] = ["schema_version": "dcx.peq-bank-state/v1", "target_output": 4,
            "parameter_channel": 8, "eq_count": 2, "eq_enabled": true,
            "snapshot_digest": digest, "bands": slots]
        func inspect() throws -> O4BankInspection {
            try JSONDecoder().decode(O4BankInspection.self, from: JSONSerialization.data(withJSONObject: doc))
        }
        let result = try inspect().bank(for: digest)
        XCTAssertEqual(result.bands.count, 2)
        XCTAssertEqual(result.bands.first?.frequency, 159)
        XCTAssertThrowsError(try inspect().bank(for: "sha256/" + String(repeating: "0", count: 64)))
        doc["bands"] = Array(slots.reversed())
        XCTAssertThrowsError(try inspect().bank(for: digest))
        doc["bands"] = slots
        doc["target_output"] = 3
        XCTAssertThrowsError(try inspect().bank(for: digest))
    }
}
