import XCTest

/// Renaming a Mac on the phone, with real taps: Macs → swipe → Rename, a name typed, the list and
/// the Threads title showing it, the Mac's own name kept under it; then emptied, its own name back.
final class MacRenameUITests: XCTestCase {
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication()
        let env = ProcessInfo.processInfo.environment
        app.launchEnvironment["YH_SERVER"] = env["YH_SERVER"] ?? "ws://127.0.0.1:7979/?token=phonetest"
        app.launchEnvironment["YH_PHONE_ALL_MACS"] = "0"
        app.launch()
    }

    func testRenameAMacOnThePhone() throws {
        let macTab = app.tabBars.buttons["Mac"]
        XCTAssertTrue(macTab.waitForExistence(timeout: 20))
        macTab.tap()
        XCTAssertTrue(app.staticTexts["Connected"].waitForExistence(timeout: 20), "the Mac connected")
        // The Mac's row: a button whose label starts with its own name.
        let row = app.buttons.matching(NSPredicate(format: "label CONTAINS 'Connected'")).firstMatch
        XCTAssertTrue(row.exists, app.debugDescription)
        let own = String(row.label.split(separator: ",").first ?? "")
        shot("1-macs")

        row.swipeLeft()
        let rename = app.buttons["Rename"]
        XCTAssertTrue(rename.waitForExistence(timeout: 5), app.debugDescription)
        rename.tap()
        let field = app.alerts.textFields.firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: 5), app.debugDescription)
        field.tap()
        field.typeText("Personal Mac")
        shot("2-typing")
        app.alerts.buttons["Rename"].tap()

        XCTAssertTrue(app.staticTexts["Personal Mac"].waitForExistence(timeout: 5), "the list shows the new name")
        XCTAssertTrue(app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "\(own) · ")).firstMatch.exists, "the Mac's own name stays under it")
        shot("3-renamed")

        // Back to its own name: the field emptied.
        app.staticTexts["Personal Mac"].press(forDuration: 1)
        let menuRename = app.buttons["Rename…"]
        XCTAssertTrue(menuRename.waitForExistence(timeout: 5))
        menuRename.tap()
        XCTAssertTrue(field.waitForExistence(timeout: 5), app.debugDescription)
        XCTAssertEqual(field.value as? String, "Personal Mac", "the field starts with the name given")
        field.tap()
        field.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: 12))
        app.alerts.buttons["Rename"].tap()
        XCTAssertTrue(app.staticTexts[own].waitForExistence(timeout: 5), "its own name is back")
        XCTAssertFalse(app.staticTexts["Personal Mac"].exists)
        shot("4-own-name")
    }

    private func shot(_ name: String) {
        let a = XCTAttachment(screenshot: app.screenshot())
        a.name = name
        a.lifetime = .keepAlways
        add(a)
        if let dir = ProcessInfo.processInfo.environment["YH_UI_SHOTS"] {
            try? app.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: dir).appendingPathComponent("rename-\(name).png"))
        }
    }
}
