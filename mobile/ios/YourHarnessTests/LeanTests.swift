// The wire3 features as the phone reads and asks for them: `threads_live` (what's working, not
// whole threads), `threads_delta` (a held list brought up to date), `lean_rows` (rows without ids
// and dates the phone doesn't use, short command descriptions). An older Mac sends none of it.
import Foundation
import Testing
@testable import YourHarness

private func decode(_ json: String) -> ToApp { ToApp.decode(Data(json.utf8)) }

private func object(_ m: FromApp) -> [String: Any] {
    try! JSONSerialization.jsonObject(with: Data(m.json.utf8)) as! [String: Any]
}

@Test func threadsLiveIsRead() {
    guard case .threadsLive(let live) = decode(#"{"type":"threads_live","live":[{"id":"a","running":true,"jobs":2,"updated_at":1700000000000},{"id":"b"}]}"#) else { Issue.record("not threads_live"); return }
    #expect(live.count == 2 && live[0].running == true && live[0].jobs == 2 && live[0].updatedAt == 1700000000000 && live[1].running == nil)
    let d = JSONDecoder()
    d.keyDecodingStrategy = .convertFromSnakeCase
    let held = try! d.decode(ThreadInfo.self, from: Data(#"{"id":"a","project_id":"p","title":"T","created_at":1,"updated_at":1,"pinned":true,"settled":false,"active":false}"#.utf8))
    let now = held.with(live: live[0]).saved(at: live[0].updatedAt!)
    #expect(now.isRunning && now.backgroundJobs == 2 && now.updatedAt == 1700000000000 && now.pinned && now.title == "T")
}

@Test func threadsDeltaIsRead() {
    guard case .threadsDelta(let upserted, let removed, let live, let hash) = decode(#"{"type":"threads_delta","upserted":[{"id":"n","project_id":"p","title":"New","created_at":1,"updated_at":1,"pinned":false,"settled":false,"active":false}],"removed":["gone"],"live":[{"id":"x","waiting":true}],"hash":"h2"}"#) else { Issue.record("not threads_delta"); return }
    #expect(upserted.map(\.title) == ["New"] && removed == ["gone"] && live.first?.waiting == true && hash == "h2")
    guard case .threadsDelta(let none, let noneGone, _, _) = decode(#"{"type":"threads_delta","live":[],"hash":"h3"}"#) else { Issue.record("not threads_delta"); return }
    #expect(none.isEmpty && noneGone.isEmpty)
}

@Test func leanRowsDecodeWithoutIdsAndDates() {
    let d = JSONDecoder()
    d.keyDecodingStrategy = .convertFromSnakeCase
    let lean = try! d.decode(Row.self, from: Data(#"{"seq":3,"rev":9,"kind":"tool","text":"","tool_name":"Bash","tool_input":"{\"command\":\"ls\"}","tool_result_length":4,"slim":true}"#.utf8))
    #expect(lean.id == nil && lean.date == nil && lean.toolIsError == nil)
    guard case .tool = RowContent(lean) else { Issue.record("not a tool row"); return }
    let marker = try! d.decode(Row.self, from: Data(#"{"seq":4,"rev":9,"id":"auto-1","kind":"user","text":"Background job finished","date":1700000000}"#.utf8))
    guard case .marker(_, let date) = RowContent(marker) else { Issue.record("not a marker"); return }
    #expect(date == 1700000000)
}

@Test func theLeanFeaturesAreAskedFor() {
    let app = object(.subscribeApp(threadsLive: true, lean: true, threadsDelta: true))
    #expect(app["threads_live"] as? Bool == true && app["lean"] as? Bool == true && app["threads_delta"] as? Bool == true)
    #expect(object(.subscribeApp()).keys.sorted() == ["type"], "an older Mac is asked as before")
    #expect(object(.subscribeThread("t", limit: 40, slim: true, patches: true, lean: true))["lean"] as? Bool == true)
    #expect(object(.page("t", beforeSeq: 9, limit: 100, slim: true, lean: true))["lean"] as? Bool == true)
    #expect(object(.page("t", beforeSeq: 9, limit: 100))["lean"] == nil)
}

@Test func settledLaterIsReadAndAskedFor() {
    guard case .threads(_, let threads, _, let more) = decode(#"{"type":"threads","projects":[],"threads":[],"hash":"h","settled_more":{"p":12}}"#) else { Issue.record("not threads"); return }
    #expect(threads.isEmpty && more == ["p": 12])
    guard case .threads(_, _, _, let none) = decode(#"{"type":"threads","projects":[],"threads":[]}"#) else { Issue.record("not threads"); return }
    #expect(none.isEmpty, "an older Mac leaves nothing out")
    guard case .settledThreads(let project, let list) = decode(#"{"type":"settled_threads","project":"p","threads":[{"id":"a","project_id":"p","title":"T","created_at":1,"updated_at":1,"pinned":false,"settled":true,"active":false}]}"#) else { Issue.record("not settled_threads"); return }
    #expect(project == "p" && list.map(\.id) == ["a"] && list[0].settled)
    #expect(object(.subscribeApp(settledLater: true))["settled_later"] as? Bool == true)
    #expect(object(.settledThreads(project: "p"))["project"] as? String == "p")
    #expect(object(.settledThreads(project: nil))["type"] as? String == "settled_threads")
}

@Test func commandsLaterAreReadAndAskedFor() {
    guard case .options(_, _, let commands, _, _, _, let hash, let commandsHash) = decode(#"{"type":"options","models":[],"modes":[],"hash":"o","commands_hash":"c1"}"#) else { Issue.record("not options"); return }
    #expect(commands.isEmpty && hash == "o" && commandsHash == "c1")
    guard case .options(_, _, _, _, _, _, _, let none) = decode(#"{"type":"options","models":[],"modes":[]}"#) else { Issue.record("not options"); return }
    #expect(none == nil, "an older Mac sends them with the options")
    guard case .commands(let got, let h, let same) = decode(#"{"type":"commands","command_table":[{"name":"btw"},{"name":"go","description":"Go."}],"project_commands":{"p1":[0,1],"p2":[1]},"hash":"c1"}"#) else { Issue.record("not commands"); return }
    #expect(got["p1"]?.map(\.name) == ["btw", "go"] && got["p2"]?.first?.description == "Go." && h == "c1" && !same)
    guard case .commands(let kept, _, true) = decode(#"{"type":"commands","hash":"c1","same":true}"#) else { Issue.record("not same"); return }
    #expect(kept.isEmpty)
    #expect(object(.subscribeApp(commandsLater: true))["commands_later"] as? Bool == true)
    #expect(object(.commands(hash: "c1"))["hash"] as? String == "c1")
    #expect(object(.commands(hash: nil))["type"] as? String == "commands")
}
