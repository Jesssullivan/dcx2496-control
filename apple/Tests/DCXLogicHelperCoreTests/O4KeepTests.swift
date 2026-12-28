import DCXControlAUCore
import DCXLogicBridge
@testable import DCXLogicHelperCore
import Foundation
import XCTest

final class O4KeepTests: XCTestCase {
    func testKeepRequiresExactDesiredAndArchivesRollbackAcrossRestart() throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent("dcx-keep-" + UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let config = try HelperConfigurationV1(bindingID: "fixture", expectedDeviceAddress: 0, ttyPath: "/dev/cu.usbserial-FIXTURE",
                                                enabledFeatures: [.apply, .readback, .rollback])
        func digest(_ char: String) -> String { "sha256/" + String(repeating: char, count: 64) }
        func snapshot(_ char: String) throws -> SnapshotV1 {
            try .init(target: config.target, identity: .init(manufacturer: "Behringer", model: "DCX2496", deviceAddress: 0,
                                                             selectedBaud: 38400, validSearchResponses: 10),
                      capturedAt: Date(timeIntervalSince1970: 1), digest: digest(char), complete: true,
                      sectionDigests: .init(identity: digest("a"), dump0: digest("b"), dump1: digest(char)))
        }
        let baseline = try snapshot("0"), kept = try snapshot("1")
        let band = O4Band(frequency: 160, q: 20, gain: 150, kind: 1, slope: 0)
        var cut = band
        cut.gain = 140
        let profile = try O4EqualizerBank(snapshotDigest: baseline.digest, enabled: true, bands: [band]).desiredProfile(slot: 0, proposed: cut)
        let diff = try SemanticDiff(baselineSnapshotDigest: baseline.digest, desiredProfileDigest: profile.digest,
                                    desiredSnapshotDigest: kept.digest, applyPlanDigest: digest("c"), rollbackPlanDigest: digest("d"),
                                    fieldChanges: [.init(output: 4, field: "band1.gain", channel: 8, parameter: 21, before: 150, after: 140)])
        let apply = try ApplyRequest(target: config.target, plan: .init(baseline: baseline, desired: .v2(profile), diff: diff))
        let store = MutationRecoveryLeaseStore(root: root)
        let lock = try store.acquireExclusiveLock()
        defer { lock.release() }
        let lease = try MutationRecoveryLeaseV1(configuration: config, apply: apply)
        try store.persistNew(lease)
        XCTAssertThrowsError(try store.complete(lease, verifiedBaseline: nil, verifiedDesired: snapshot("2")))
        XCTAssertThrowsError(try store.complete(lease, verifiedBaseline: baseline, verifiedDesired: kept))
        XCTAssertEqual(try store.load(), lease)
        let completion = try store.complete(lease, verifiedBaseline: nil, verifiedDesired: kept)
        let restarted = MutationRecoveryLeaseStore(root: root)
        XCTAssertNil(try restarted.load())
        XCTAssertEqual(try restarted.loadCompletion(), completion)
        XCTAssertEqual(completion.status.verifiedDesired, kept)
        XCTAssertNil(completion.status.verifiedBaseline)
        XCTAssertEqual(completion.status.keptProfile, profile)
        XCTAssertEqual(completion.status.rollbackPlanDigest, diff.rollbackPlanDigest)
        let project = DCXControlState()
        try project.stage(.init(target: config.target, desired: .v2(profile)), baseline: baseline)
        try project.accept(diff: diff)
        try project.beginApplyAttempt(apply)
        let reopened = DCXControlState()
        try reopened.restore(project.persistedState())
        let wrongInverse = HelperRecoveryCompletionStatusV1(transactionID: diff.applyPlanDigest, target: config.target,
            baseline: baseline, verifiedBaseline: nil, verifiedDesired: kept, keptProfile: profile,
            desiredSnapshotDigest: kept.digest, rollbackPlanDigest: digest("9"))
        XCTAssertThrowsError(try reopened.acceptRecoveryCompletion(wrongInverse))
        XCTAssertTrue(reopened.view().recoveryActive)
        try reopened.acceptRecoveryCompletion(completion.status)
        XCTAssertFalse(reopened.view().recoveryActive)
        XCTAssertEqual(reopened.view().currentSnapshot, kept)
        XCTAssertEqual(reopened.view().projectState?.desired, .v2(profile))
        // A later rollback replaces the latest completion. The kept profile
        // and its named inverse still have their own immutable archive.
        try restarted.persistNew(lease)
        _ = try restarted.complete(lease, verifiedBaseline: baseline)
        let archives = try FileManager.default.contentsOfDirectory(at: root, includingPropertiesForKeys: nil)
            .filter { $0.lastPathComponent.hasPrefix("kept-o4-" + String(diff.applyPlanDigest.dropFirst(7))) }
        XCTAssertEqual(archives.count, 1)
        let archive = try BridgeJSONCodec.decoder().decode(MutationRecoveryCompletionV1.self, from: Data(contentsOf: XCTUnwrap(archives.first)))
        try archive.validate()
        XCTAssertEqual(archive.baseline, baseline)
        XCTAssertEqual(archive.keptProfile, profile)
        XCTAssertEqual(archive.rollbackPlanDigest, diff.rollbackPlanDigest)
    }
}
