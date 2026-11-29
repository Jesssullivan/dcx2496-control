import DCXLogicBridge
@testable import DCXLogicHelperCore
import Foundation
import XCTest

final class OutputProposalHelperTests: XCTestCase {
    func testDiffPermissionUsesStoredSnapshotAndOneOfflineChild() throws {
        let fixture = try FeedbackFixtures(features: [.diffPreview])
        defer { fixture.remove() }
        let proposal = OutputEQProposal(digest: fixture.baseline.digest, output: 6, band: 1,
            codes: .init(frequency: 160, gain: 120, q: 20, kind: 1, slope: 0), activate: true)
        let document = try JSONSerialization.jsonObject(with: JSONEncoder().encode(proposal))
        let stdout = try JSONSerialization.data(withJSONObject: [
            "request": document, "reason": "Reserved output", "writes": [], "write_plan": NSNull(),
            "predicted_db": Array(repeating: 0.0, count: 321)
        ] as [String: Any])
        let backend = ScriptedBackend([.success(.ok(stdout))])
        let request = try BridgeRequest(body: .eqPreview(.init(target: fixture.configuration.target, proposal: proposal)))
        let response = fixture.coordinator(backend).handle(request)
        XCTAssertNil(response.error)
        try response.validate(for: request)
        XCTAssertEqual(backend.invocations.count, 1)
        let args = try XCTUnwrap(backend.invocations.first?.arguments)
        XCTAssertEqual(Array(args.prefix(3)), ["write", "eq-preview", "--snapshot"])
        XCTAssertEqual(args.count, 6)
        XCTAssertEqual(args[4], "--proposal")
        XCTAssertFalse(args.contains("--tty"))
    }
}
