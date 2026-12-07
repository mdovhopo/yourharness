import XCTest

/// The dock's New Thread end to end, with real taps: against a Mac test app with its server on
/// (`scripts/mobile-ui-test.sh` starts one on scratch data, with the preset's fake `claude`).
final class NewThreadUITests: XCTestCase {
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication()
        let env = ProcessInfo.processInfo.environment
        app.launchEnvironment["YH_SERVER"] = env["YH_SERVER"] ?? "ws://127.0.0.1:7979/?token=phonetest"
        app.launchEnvironment["YH_PHONE_ALL_MACS"] = "0"
        app.launch()
    }

    /// New Thread from the dock: its screen, not a blank page; sent, Threads shows with the new
    /// thread open; Back lands on the list.
    func testNewThreadFromDock() throws {
        XCTAssertTrue(app.navigationBars["Threads"].waitForExistence(timeout: 20) || app.staticTexts["Threads"].waitForExistence(timeout: 5))
        shot("1-threads")

        dockNewThread().tap()
        let field = app.textFields["What are we working on?"]
        XCTAssertTrue(field.waitForExistence(timeout: 5), "New Thread's message field")
        XCTAssertTrue(app.staticTexts["New Thread"].exists || app.navigationBars["New Thread"].exists, "New Thread's title")
        XCTAssertTrue(app.buttons["Project"].exists || app.staticTexts["Project"].exists, "the project picker")
        shot("2-new-thread")

        // Close: back where it came from (Threads), the dock there again.
        app.buttons["Close"].tap()
        XCTAssertTrue(app.navigationBars["Threads"].waitForExistence(timeout: 5))
        // From another tab: Close goes back to that one.
        tab("Usage").tap()
        XCTAssertTrue(app.navigationBars["Usage"].waitForExistence(timeout: 5))
        dockNewThread().tap()
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        shot("3-new-thread-again")
        app.buttons["Close"].tap()
        XCTAssertTrue(app.navigationBars["Usage"].waitForExistence(timeout: 5), "Close went back to Usage")
        dockNewThread().tap()
        XCTAssertTrue(field.waitForExistence(timeout: 5))

        let words = "UI test thread \(Int.random(in: 1000...9999))"
        if !((field.value(forKey: "hasKeyboardFocus") as? Bool) ?? false) { field.tap() }
        field.typeText(words)
        shot("4-typed")
        // The app's arrow, not the keyboard's Send key.
        let send = app.buttons.matching(identifier: "arrow.up").matching(NSPredicate(format: "label == 'Send'")).firstMatch
        XCTAssertTrue(send.waitForExistence(timeout: 3), "Send")
        send.tap()

        // Threads, the new thread open over it: its first message on screen.
        let message = app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", words)).firstMatch
        XCTAssertTrue(message.waitForExistence(timeout: 20), "the new thread opened with its message")
        shot("5-opened")
        XCTAssertFalse(app.textFields["What are we working on?"].exists, "New Thread left behind")

        // Back: the Threads list, the new thread in it.
        app.navigationBars.buttons.element(boundBy: 0).tap()
        XCTAssertTrue(app.staticTexts[words].waitForExistence(timeout: 10) || app.buttons.containing(NSPredicate(format: "label CONTAINS %@", words)).firstMatch.waitForExistence(timeout: 5), "the new thread in Threads")
        shot("6-back-in-list")

        // New Thread again: empty, ready for the next one.
        dockNewThread().tap()
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        XCTAssertEqual((field.value as? String).map { $0 == "What are we working on?" || $0.isEmpty }, true, "field empty after sending")
        shot("7-empty-again")
    }

    /// New Thread starts from the Mac's Settings (the preset's: Haiku, Low effort), shown as its
    /// Default; the thread made keeps showing them in its settings menu.
    func testNewThreadStartsFromMacDefaults() throws {
        XCTAssertTrue(app.navigationBars["Threads"].waitForExistence(timeout: 20) || app.staticTexts["Threads"].waitForExistence(timeout: 5))
        dockNewThread().tap()
        let field = app.textFields["What are we working on?"]
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        XCTAssertTrue(anything("Default (Haiku 5.5)").waitForExistence(timeout: 10), "the Mac's default model:\n\(app.debugDescription)")
        XCTAssertTrue(anything("Default (Low)").exists, "the Mac's default effort")
        shot("defaults-1-new-thread")

        // The effort menu offers the Mac's default first, by name.
        anything("Default (Low)").tap()
        XCTAssertTrue(app.buttons["High"].waitForExistence(timeout: 3), "the efforts")
        shot("defaults-2-effort-menu")
        app.buttons["High"].tap()
        XCTAssertTrue(anything("High").waitForExistence(timeout: 3))

        // Closed with nothing typed: the choice isn't kept, the Mac's defaults are back.
        app.buttons["Close"].tap()
        dockNewThread().tap()
        XCTAssertTrue(field.waitForExistence(timeout: 5))
        XCTAssertTrue(anything("Default (Low)").waitForExistence(timeout: 5), "back to the Mac's effort")

        let words = "Defaults test \(Int.random(in: 1000...9999))"
        if !((field.value(forKey: "hasKeyboardFocus") as? Bool) ?? false) { field.tap() }
        field.typeText(words)
        app.buttons.matching(identifier: "arrow.up").matching(NSPredicate(format: "label == 'Send'")).firstMatch.tap()
        XCTAssertTrue(app.staticTexts.containing(NSPredicate(format: "label CONTAINS %@", words)).firstMatch.waitForExistence(timeout: 20))

        // The thread's settings: on the Mac's defaults, named.
        app.buttons["Thread settings"].tap()
        XCTAssertTrue(app.buttons["Permissions"].waitForExistence(timeout: 5) || anything("Permissions").waitForExistence(timeout: 2))
        shot("defaults-3-thread-settings")
        dump("defaults-3-thread-settings")
        XCTAssertTrue(anything("Default (Haiku 5.5)").exists, "the thread's model")
        XCTAssertTrue(anything("Default (Low)").exists, "the thread's effort")
    }

    /// Any element showing these words, as its label or its value (a menu picker's row).
    private func anything(_ words: String) -> XCUIElement {
        app.descendants(matching: .any).matching(NSPredicate(format: "label CONTAINS %@ OR value CONTAINS %@", words, words)).firstMatch
    }

    private func tab(_ name: String) -> XCUIElement {
        // The dock comes back with an animation after New Thread.
        let b = app.tabBars.buttons[name]
        return b.waitForExistence(timeout: 5) ? b : app.buttons[name]
    }

    private func dockNewThread() -> XCUIElement {
        let candidates = [app.tabBars.buttons["New Thread"], app.buttons["New Thread"]]
        for c in candidates where c.waitForExistence(timeout: 3) { return c }
        XCTFail("no New Thread in the dock:\n\(app.debugDescription)")
        return candidates[0]
    }

    private func dump(_ name: String) {
        if let dir = ProcessInfo.processInfo.environment["YH_UI_SHOTS"] {
            try? app.debugDescription.write(toFile: dir + "/\(name).txt", atomically: true, encoding: .utf8)
        }
    }

    private func shot(_ name: String) {
        let a = XCTAttachment(screenshot: app.screenshot())
        a.name = name
        a.lifetime = .keepAlways
        add(a)
        if let dir = ProcessInfo.processInfo.environment["YH_UI_SHOTS"] {
            try? app.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(name).png"))
        }
    }
}
