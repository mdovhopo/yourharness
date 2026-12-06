// Protocol 16's `subagent_from`: a sub-agent's sheet asks only for the steps since the last it
// holds, and joins them to what it has.
import Foundation
import Testing
@testable import YourHarness

private func run(_ steps: ClosedRange<Int>?, status: String = "running", prompt: String? = nil) -> SubagentRun {
    let list = steps.map { r in r.map { #"{"tool":"Read","text":"step \#($0)","is_error":false}"# }.joined(separator: ",") } ?? ""
    let json = #"{"info":{"description":"Survey","status":"\#(status)"},"steps":[\#(list)]\#(prompt.map { #","prompt":"\#($0)""# } ?? "")}"#
    let d = JSONDecoder()
    d.keyDecodingStrategy = .convertFromSnakeCase
    return try! d.decode(SubagentRun.self, from: Data(json.utf8))
}

private func texts(_ r: SubagentRun) -> [String] { r.steps.map(\.text) }

@Test func newStepsJoinWhatsHeld() {
    let held = run(0...9, prompt: "Read it all")
    // Asked from the last held (it may have its result now): it again, and what's new.
    let (joined, base) = SubagentRun.merged(held: held, base: 0, answer: run(9...12), first: 9)
    #expect(texts(joined) == (0...12).map { "step \($0)" } && base == 0)
    #expect(joined.prompt == "Read it all", "the prompt isn't sent again; the held one stays")
}

@Test func aRunHeldFromLaterStepsStillJoins() {
    // The Mac keeps the newest steps only: held from step 300.
    let (joined, base) = SubagentRun.merged(held: run(300...310), base: 300, answer: run(310...311, status: "completed"), first: 310)
    #expect(joined.steps.count == 12 && base == 300 && joined.info.status == "completed")
}

@Test func anAnswerThatDoesntJoinReplaces() {
    // Steps held dropped off on the Mac: it sends all it keeps, from further on.
    let (gap, base) = SubagentRun.merged(held: run(0...9), base: 0, answer: run(300...499), first: 300)
    #expect(gap.steps.count == 200 && base == 300)
    // An older Mac: whole runs, no `first_step`.
    let (whole, b) = SubagentRun.merged(held: run(0...9), base: 0, answer: run(0...20), first: nil)
    #expect(whole.steps.count == 21 && b == 0)
}

@Test func fromStepIsSentOnlyWhenAsked() {
    let o = try! JSONSerialization.jsonObject(with: Data(FromApp.subagent(thread: "t", seq: 4, fromStep: 9).json.utf8)) as! [String: Any]
    #expect(o["from_step"] as? Int == 9)
    let plain = try! JSONSerialization.jsonObject(with: Data(FromApp.subagent(thread: "t", seq: 4).json.utf8)) as! [String: Any]
    #expect(plain["from_step"] == nil)
}
