import XCTest

/// A Mac that leaves the slash commands out of its options (`commands_later`), with real taps: a
/// phone that holds none types `/` in a thread and gets the Mac's commands, asked for then.
final class CommandsUITests: XCTestCase {
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication()
        let env = ProcessInfo.processInfo.environment
        app.launchEnvironment["YH_SERVER"] = env["YH_SERVER"] ?? "ws://127.0.0.1:7979/?token=phonetest"
        app.launchEnvironment["YH_PHONE_ALL_MACS"] = "0"
        // Nothing held from an earlier run: no commands until the menu asks.
        app.launchEnvironment["YH_PHONE_CACHE"] = "0"
        app.launch()
    }

    func testSlashBringsTheMacsCommands() throws {
        XCTAssertTrue(app.navigationBars["Threads"].waitForExistence(timeout: 20) || app.staticTexts["Threads"].waitForExistence(timeout: 5))
        // A thread of a project with commands of its own (the test data's yourharness): the cell
        // after its header.
        let header = app.cells.containing(NSPredicate(format: "label == 'yourharness'")).firstMatch
        var tries = 0
        while !(header.exists && header.isHittable) && tries < 10 {
            app.swipeUp()
            tries += 1
        }
        guard header.exists else { throw XCTSkip("no yourharness project in this data") }
        let cells = app.cells.allElementsBoundByIndex
        guard let at = cells.firstIndex(where: { $0.staticTexts["yourharness"].exists }), at + 1 < cells.count else { throw XCTSkip("no thread under it") }
        let thread = cells[at + 1]
        if !thread.isHittable { app.swipeUp() }
        thread.tap()
        let field = app.textFields.matching(NSPredicate(format: "placeholderValue BEGINSWITH 'Message'")).firstMatch
        XCTAssertTrue(field.waitForExistence(timeout: 10), "the composer:\n\(app.debugDescription)")
        field.tap()
        field.typeText("/")
        // `/btw` is always offered; the rest are the Mac's, asked for now.
        XCTAssertTrue(app.buttons.containing(NSPredicate(format: "label BEGINSWITH '/btw'")).firstMatch.waitForExistence(timeout: 5), "/btw offered")
        let theirs = app.buttons.matching(NSPredicate(format: "label BEGINSWITH '/' AND NOT (label BEGINSWITH '/btw')")).firstMatch
        XCTAssertTrue(theirs.waitForExistence(timeout: 10), "the Mac's commands came:\n\(app.debugDescription)")
        shot("1-menu")
        let name = theirs.label.split(whereSeparator: { $0 == " " || $0 == "," }).first.map(String.init) ?? theirs.label
        theirs.tap()
        let chosen = app.textFields.matching(NSPredicate(format: "value BEGINSWITH %@", name)).firstMatch
        XCTAssertTrue(chosen.waitForExistence(timeout: 5), "\(name) put in the composer:\n\(app.debugDescription)")
        shot("2-chosen")
    }

    private func shot(_ name: String) {
        let a = XCTAttachment(screenshot: app.screenshot())
        a.name = name
        a.lifetime = .keepAlways
        add(a)
        if let dir = ProcessInfo.processInfo.environment["YH_UI_SHOTS"] {
            try? app.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: dir).appendingPathComponent("commands-\(name).png"))
        }
    }
}
