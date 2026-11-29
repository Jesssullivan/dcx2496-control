import DCXLogicBridge
import XCTest

final class O4EqualizerTests: XCTestCase {
    private let digest = "sha256/" + String(repeating: "b", count: 64)
    private let bell = O4Band(frequency: 160, q: 20, gain: 120, kind: 1, slope: 0)

    func testSingleSlotAndBaselineBinding() throws {
        let bank = O4EqualizerBank(snapshotDigest: digest, enabled: true, bands: [bell, bell])
        var proposal = bell
        proposal.gain -= 20
        let desired = try bank.desiredProfile(slot: 1, proposed: proposal)
        XCTAssertEqual(desired.revision, digest)
        XCTAssertEqual(try desired.bank().actions, [
            .init(channel: 8, parameter: PeqAddressV2.parameter(band: 2, field: .gain), value: 100),
        ])
        XCTAssertThrowsError(try bank.validate(for: "sha256/" + String(repeating: "a", count: 64)))
        proposal.kind = 2
        XCTAssertThrowsError(try bank.desiredProfile(slot: 1, proposed: proposal))
        proposal = bell
        proposal.gain = 151
        XCTAssertThrowsError(try bank.desiredProfile(slot: 1, proposed: proposal))
        proposal.gain = 89
        XCTAssertThrowsError(try bank.desiredProfile(slot: 1, proposed: proposal))
    }

    func testUnavailableBandAndNoOp() {
        let bank = O4EqualizerBank(snapshotDigest: digest, enabled: true, bands: [bell])
        XCTAssertThrowsError(try bank.desiredProfile(slot: 8, proposed: bell))
        XCTAssertThrowsError(try bank.desiredProfile(slot: 0, proposed: bell))
        let off = O4EqualizerBank(snapshotDigest: digest, enabled: false, bands: [bell])
        XCTAssertThrowsError(try off.desiredProfile(slot: 0, proposed: bell))
    }

    func testBellAndShelfResponsesUseQuantizedValues() {
        XCTAssertEqual(bell.hertz, 640, accuracy: 0.001)
        XCTAssertEqual(bell.magnitudeDB(at: 640), -3, accuracy: 0.0001)
        for kind: UInt16 in [0, 2] {
            for slope: UInt16 in [0, 1] {
                var shelf = bell
                shelf.kind = kind
                shelf.slope = slope
                XCTAssertEqual(shelf.magnitudeDB(at: 640), -1.5, accuracy: 0.0001)
                XCTAssertEqual(shelf.magnitudeDB(at: kind == 0 ? 1 : 100_000), -3, accuracy: 0.01)
                XCTAssertEqual(shelf.magnitudeDB(at: kind == 0 ? 100_000 : 1), 0, accuracy: 0.01)
            }
        }
    }
}
