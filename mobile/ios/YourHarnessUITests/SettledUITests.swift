import XCTest

/// A Mac that leaves old settled threads out of the list (`settled_later`), with real taps: the
/// Settled shelf counts them all, and Show N More brings the rest. Skipped on data with no project
/// holding more than a few settled threads (`SEED=` in `scripts/mobile-ui-test.sh` picks the data).
final class SettledUITests: XCTestCase {
    private var app: XCUIApplication!

    override func setUp() {
        continueAfterFailure = false
        app = XCUIApplication()
        let env = ProcessInfo.processInfo.environment
        app.launchEnvironment["YH_SERVER"] = env["YH_SERVER"] ?? "ws://127.0.0.1:7979/?token=phonetest"
        app.launchEnvironment["YH_PHONE_ALL_MACS"] = "0"
        // Nothing held from an earlier run: the list as a new phone gets it.
        app.launchEnvironment["YH_PHONE_CACHE"] = "0"
        app.launch()
    }

    func testShowMoreSettledBringsTheRest() throws {
        XCTAssertTrue(app.navigationBars["Threads"].waitForExistence(timeout: 20) || app.staticTexts["Threads"].waitForExistence(timeout: 5))
        let shelves = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Settled · '"))
        // Down the list until a shelf shows (the list draws lazily).
        var tries = 0
        while !shelves.firstMatch.exists && tries < 12 {
            app.swipeUp()
            tries += 1
        }
        guard shelves.firstMatch.waitForExistence(timeout: 5) else { throw XCTSkip("no Settled shelf in this data") }
        shot("1-list")
        // A shelf with more than it holds: opened, its Show More at the end.
        let more = app.buttons["show-more-settled"]
        for i in 0..<shelves.count {
            let shelf = shelves.element(boundBy: i)
            guard shelf.exists, shelf.isHittable else { continue }
            shelf.tap()
            var down = 0
            while !more.exists && down < 8 {
                app.swipeUp()
                down += 1
            }
            if more.exists { break }
            // Not this one: folded again.
            if shelf.exists && shelf.isHittable { shelf.tap() }
        }
        guard more.exists else { throw XCTSkip("no project with settled threads left out") }
        let label = more.label
        shot("2-show-more")
        let total = app.buttons.matching(NSPredicate(format: "label BEGINSWITH 'Settled · '")).allElementsBoundByIndex.first { $0.isHittable }?.label
        more.tap()
        // The rest come: Show More gone, the shelf counting the same, now all listed (a list
        // draws only what's on screen, so they're seen by scrolling).
        XCTAssertTrue(more.waitForNonExistence(timeout: 15), "\(label): gone once the rest came")
        if let total { XCTAssertTrue(app.buttons[total].exists, "the shelf still says \(total)") }
        app.swipeUp()
        shot("3-all")
    }

    private func shot(_ name: String) {
        let a = XCTAttachment(screenshot: app.screenshot())
        a.name = name
        a.lifetime = .keepAlways
        add(a)
        if let dir = ProcessInfo.processInfo.environment["YH_UI_SHOTS"] {
            try? app.screenshot().pngRepresentation.write(to: URL(fileURLWithPath: dir).appendingPathComponent("settled-\(name).png"))
        }
    }
}
