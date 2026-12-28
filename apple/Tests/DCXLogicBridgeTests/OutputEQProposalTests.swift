import Foundation
import XCTest
@testable import DCXLogicBridge

final class OutputEQProposalTests: XCTestCase {
    func testOfflineDiffCarriesOnlyItsOwnBandAndSnapshot() throws {
        let digest = "sha256/" + String(repeating: "a", count: 64)
        let target = try DCXTargetReference(bindingID: "synthetic-fixture", expectedDeviceAddress: 0)
        let codes = EQBandCodes(frequency: 160, gain: 120, q: 20, kind: 1, slope: 0)
        let edit = OutputEQProposal(digest: digest, output: 5, band: 1, codes: codes, activate: true)
        let req = try BridgeRequest(requestID: "eq-test", body: .eqPreview(.init(target: target, proposal: edit)))
        let encoder = BridgeJSONCodec.encoder()
        let decoder = BridgeJSONCodec.decoder()
        let request = try decoder.decode(BridgeRequest.self, from: encoder.encode(req))
        let diff = OutputEQDiff(request: edit, predicted_db: Array(repeating: 0, count: 321),
                                write_plan: nil, writes: [], reason: "Reserved output")
        let receipt = CommandReceiptV1(operation: .diffPreview, exitCode: 0, durationMilliseconds: 1, stdoutDigest: digest)
        let res = BridgeResponse(requestID: req.requestID, body: .eqPreview(.init(proposalDiff: diff, receipt: receipt)))
        let reply = try decoder.decode(BridgeResponse.self, from: encoder.encode(res))
        try reply.validate(for: request)
        let other = OutputEQProposal(digest: digest, output: 6, band: 1, codes: codes, activate: true)
        XCTAssertThrowsError(try reply.validate(for: .init(requestID: req.requestID, body: .eqPreview(.init(target: target, proposal: other)))))
        var differentShape = try XCTUnwrap(JSONSerialization.jsonObject(with: encoder.encode(req)) as? [String: Any])
        var payload = try XCTUnwrap(differentShape["payload"] as? [String: Any])
        payload["desired"] = [:]
        differentShape["payload"] = payload
        XCTAssertThrowsError(try decoder.decode(BridgeRequest.self, from: JSONSerialization.data(withJSONObject: differentShape)))
    }

    func testRustPreviewWhenSupplied() throws {
        guard let path = ProcessInfo.processInfo.environment["DCX_EQ_PROPOSAL_FIXTURE"] else {
            throw XCTSkip("Supply the dcxctl synthetic proposal result")
        }
        let diff = try JSONDecoder().decode(OutputEQDiff.self, from: Data(contentsOf: URL(fileURLWithPath: path)))
        try diff.validate()
        XCTAssertEqual(diff.request.output, 1)
        XCTAssertNotNil(diff.write_plan)
        XCTAssertFalse(diff.writes.isEmpty)
    }
}
