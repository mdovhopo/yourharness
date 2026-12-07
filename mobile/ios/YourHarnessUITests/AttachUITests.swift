import XCTest

/// Attach in the message field, with real taps: Photo Library and Choose Files where the Mac takes
/// `uploads`; a file waiting shows as a chip with its name, and goes again on Remove.
final class AttachUITests: XCTestCase {
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        // Stands in for a file picked in Files (the picker's own rows belong to the system).
        let file = "/tmp/yh-ui-attach-\(Int.random(in: 1000...9999)).csv"
        FileManager.default.createFile(atPath: file, contents: Data("name,code\nalpha,42\n".utf8))
        app = XCUIApplication()
        let env = ProcessInfo.processInfo.environment
        app.launchEnvironment["YH_SERVER"] = env["YH_SERVER"] ?? "ws://127.0.0.1:7979/?token=phonetest"
        app.launchEnvironment["YH_PHONE_ALL_MACS"] = "0"
        app.launchEnvironment["YH_PHONE_ATTACH_FILE"] = file
        app.launch()
    }

    func testAttachMenuAndFileChip() throws {
        XCTAssertTrue(app.navigationBars["Threads"].waitForExistence(timeout: 20) || app.staticTexts["Threads"].waitForExistence(timeout: 5))
        let newThread = [app.tabBars.buttons["New Thread"], app.buttons["New Thread"]].first { $0.waitForExistence(timeout: 3) }
        XCTAssertNotNil(newThread, "no New Thread in the dock")
        newThread?.tap()
        XCTAssertTrue(app.textFields["What are we working on?"].waitForExistence(timeout: 5))

        // The file attached at launch waits as a chip.
        let chip = app.staticTexts.containing(NSPredicate(format: "label CONTAINS 'yh-ui-attach-'")).firstMatch
        XCTAssertTrue(chip.waitForExistence(timeout: 5), "the file's chip:\n\(app.debugDescription)")
        shot("attach-1-chip")

        // Attach: a menu of where from.
        let attach = app.buttons["Attach"]
        XCTAssertTrue(attach.waitForExistence(timeout: 5), "Attach (the Mac takes uploads)")
        attach.tap()
        XCTAssertTrue(app.buttons["Photo Library"].waitForExistence(timeout: 3))
        XCTAssertTrue(app.buttons["Choose Files"].exists)
        shot("attach-2-menu")

        // Choose Files: the system's document picker; cancelled, nothing changes.
        app.buttons["Choose Files"].tap()
        let cancel = app.buttons["Cancel"].firstMatch
        XCTAssertTrue(cancel.waitForExistence(timeout: 10), "the document picker:\n\(app.debugDescription)")
        shot("attach-3-files")
        cancel.tap()
        XCTAssertTrue(chip.waitForExistence(timeout: 5), "still attached after cancelling")

        // Remove: the chip goes.
        app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Remove yh-ui-attach-'")).firstMatch.tap()
        XCTAssertFalse(chip.waitForExistence(timeout: 2), "removed")
        shot("attach-4-removed")
    }

    private func shot(_ name: String) {
        guard let dir = ProcessInfo.processInfo.environment["YH_UI_SHOTS"] else { return }
        try? XCUIScreen.main.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(name).png"))
    }
}
