// Protocol 16's `slim`: rows cut for the transcript, as the phone reads and asks for them.
import Foundation
import Testing
@testable import YourHarness

private func decoded(_ json: String) -> Row {
    let d = JSONDecoder()
    d.keyDecodingStrategy = .convertFromSnakeCase
    return try! d.decode(Row.self, from: Data(json.utf8))
}

/// The Mac keeps of a tool call's input only the field the phone shows (yh-server's slim.rs):
/// the phone's own pick from that is the same as from the whole input. The same cases as
/// `the_input_keeps_what_the_phone_shows` there.
@Test func theTargetIsTheSameFromASlimInput() {
    let cases: [(tool: String, whole: String, slim: String)] = [
        ("Edit", #"{"file_path":"/Users/me/dev/app/src/main.rs","old_string":"a very long edit"}"#, #"{"file_path":"/Users/me/dev/app/src/main.rs"}"#),
        ("Bash", #"{"command":"cargo test --release\nsecond line","description":"Run the tests","timeout":600000}"#, #"{"command":"cargo test --release"}"#),
        ("WebSearch", #"{"description":"Look it up","query":"tokio select"}"#, #"{"query":"tokio select"}"#),
        ("Agent", #"{"description":"Survey","prompt":"long","subagent_type":"Explore","model":"haiku"}"#, #"{"description":"Survey","model":"haiku"}"#),
        ("Grep", #"{"pattern":"fn main","path":"/src","glob":"*.rs","content":"xxxxxxxx"#, #"{"path":"/src"}"#),
        ("TodoWrite", #"{"todos":[{"content":"a"}]}"#, #"{}"#),
    ]
    for c in cases {
        #expect(ToolSummary.target(tool: c.tool, input: c.slim) == ToolSummary.target(tool: c.tool, input: c.whole), "\(c.tool)")
    }
    #expect(ToolSummary.field("model", in: cases[3].slim) == "haiku", "an agent's card still says its model")
}

@Test func slimRowsAreReadAndStillLookFinished() {
    let row = decoded(#"{"seq":3,"rev":1,"id":"x","kind":"tool","text":"","tool_name":"Bash","tool_input":"{\"command\":\"ls\"}","tool_result_length":2700,"slim":true}"#)
    #expect(row.slim == true && row.toolResult == nil)
    #expect(!ToolSummary(row).running, "a finished call keeps its length, so it isn't drawn running")
    let thinking = decoded(#"{"seq":4,"rev":1,"id":"k","kind":"thinking","text":"Let me","slim":true,"text_length":900}"#)
    #expect(thinking.textLength == 900)
    let old = decoded(#"{"seq":5,"rev":1,"id":"a","kind":"assistant","text":"hi"}"#)
    #expect(old.slim == nil && old.textLength == nil, "an older Mac's rows")
    guard case .toolResult(_, _, _, _, let text) = ToApp.decode(Data(#"{"type":"tool_result","thread":"t","seq":4,"text":"Let me think it all through"}"#.utf8)) else { Issue.record("not tool_result"); return }
    #expect(text == "Let me think it all through")
}

@Test @MainActor func slimIsAskedForWithTheFirstScreen() {
    let o = try! JSONSerialization.jsonObject(with: Data(FromApp.subscribeThread("t", limit: TranscriptModel.firstScreen, slim: true).json.utf8)) as! [String: Any]
    #expect(o["slim"] as? Bool == true && o["limit"] as? Int == 40)
    let p = try! JSONSerialization.jsonObject(with: Data(FromApp.page("t", beforeSeq: 40, limit: TranscriptModel.pageSize, slim: true).json.utf8)) as! [String: Any]
    #expect(p["slim"] as? Bool == true && p["limit"] as? Int == 100)
    let plain = try! JSONSerialization.jsonObject(with: Data(FromApp.subscribeThread("t", limit: 40).json.utf8)) as! [String: Any]
    #expect(plain["slim"] == nil, "nothing new for a Mac that doesn't cut rows")
}

/// A diagram is asked for when it's drawn on screen, once; laying rows out doesn't ask.
@Test @MainActor func diagramsAreAskedWhenSeen() async {
    var asked: [String] = []
    let cache = DiagramCache.shared
    let before = cache.ask
    cache.ask = { key, _ in asked.append(key) }
    defer { cache.ask = before }
    let source = "flowchart TD\n  A --> B\(UUID().uuidString)"
    let (key, _) = cache.state(source)
    _ = cache.state(source)
    try? await Task.sleep(for: .milliseconds(50))
    #expect(asked.isEmpty, "laid out: not asked")
    cache.askIfNeeded(key)
    cache.askIfNeeded(key)
    try? await Task.sleep(for: .milliseconds(50))
    #expect(asked == [key], "seen: asked once")
}
