// Protocol 16's sync features as the phone reads and sends them (docs/remote.md): `features` in
// `hello`, the list's hash and `threads_same`, hashes on options and automations, a snapshot's
// `saved_rev` and resuming with `known_rev`. An older Mac sends none of it.
import Foundation
import Testing
@testable import YourHarness

private func decode(_ json: String) -> ToApp { ToApp.decode(Data(json.utf8)) }

private func row(_ seq: Int, _ text: String, rev: Int = 1) -> RowModel {
    let json = #"{"seq":\#(seq),"rev":\#(rev),"id":"r\#(seq)","kind":"assistant","text":"\#(text)"}"#
    let d = JSONDecoder()
    d.keyDecodingStrategy = .convertFromSnakeCase
    return RowModel(try! d.decode(Row.self, from: Data(json.utf8)))
}

private func object(_ m: FromApp) -> [String: Any] {
    try! JSONSerialization.jsonObject(with: Data(m.json.utf8)) as! [String: Any]
}

@Test func helloSaysWhatTheMacDoes() {
    guard case .hello(_, _, _, _, _, let features) = decode(#"{"type":"hello","protocol":16,"server":"Mac","data":"d","features":["list_hash","known_rev"]}"#) else { Issue.record("not hello"); return }
    #expect(features == ["list_hash", "known_rev"])
    guard case .hello(_, _, _, _, _, let none) = decode(#"{"type":"hello","protocol":15,"server":"Mac","data":"d"}"#) else { Issue.record("not hello"); return }
    #expect(none.isEmpty, "an older Mac does none of it")
}

@Test func theListsHashesAreRead() {
    guard case .threads(_, _, let hash) = decode(#"{"type":"threads","projects":[],"threads":[],"hash":"abc"}"#) else { Issue.record("not threads"); return }
    #expect(hash == "abc")
    guard case .threadUpserted(_, let listHash) = decode(#"{"type":"thread_upserted","thread":{"id":"t","project_id":"p","title":"T","created_at":1,"updated_at":1,"pinned":false,"settled":false,"active":false},"list_hash":"def"}"#) else { Issue.record("not upserted"); return }
    #expect(listHash == "def")
    guard case .threadsSame(let same, let live) = decode(#"{"type":"threads_same","hash":"abc","live":[{"id":"t2","running":true,"jobs":2}]}"#) else { Issue.record("not threads_same"); return }
    #expect(same == "abc" && live.count == 1 && live[0].running == true && live[0].jobs == 2)
    guard case .options(_, _, _, _, _, let options) = decode(#"{"type":"options","models":[],"modes":[],"hash":"o1"}"#) else { Issue.record("not options"); return }
    #expect(options == "o1")
}

@Test func subscribeAppSendsTheHashesHeld() {
    #expect(object(.subscribeApp()).keys.sorted() == ["type"], "nothing held: as an older phone asks")
    let o = object(.subscribeApp(threadsHash: "a", optionsHash: "b", automationsHash: nil))
    #expect(o["threads_hash"] as? String == "a" && o["options_hash"] as? String == "b" && o["automations_hash"] == nil)
    let t = object(.subscribeThread("t", limit: 160, known: 40, knownRev: 7))
    #expect(t["known"] as? Int == 40 && t["known_rev"] as? Int == 7)
    #expect(object(.subscribeThread("t", limit: 160, known: 40))["known_rev"] == nil)
}

/// `threads_same`: the list as held, with what's working now and every other thread idle.
@Test func threadsSameSetsWhatsWorking() {
    let d = JSONDecoder()
    d.keyDecodingStrategy = .convertFromSnakeCase
    let held = try! d.decode(ThreadInfo.self, from: Data(#"{"id":"t","project_id":"p","title":"T","created_at":1,"updated_at":1,"pinned":true,"settled":false,"active":true,"running":true,"waiting":true,"jobs":3}"#.utf8))
    let idle = held.with(live: nil)
    #expect(!idle.isRunning && !idle.isWaiting && idle.backgroundJobs == 0 && idle.pinned && idle.title == "T")
    let working = held.with(live: ThreadLive(id: "t", running: true, jobs: 1))
    #expect(working.isRunning && working.backgroundJobs == 1 && !working.isWaiting)
}

/// A snapshot asked with `known_rev` holds only what changed: nothing (the rows held stay as they
/// are), or one row changed and one new.
@Test @MainActor func aResumeWithKnownRevKeepsWhatsHeld() {
    let t = TranscriptModel(threadID: "t", askEarlier: { _ in }, resubscribe: {})
    t.applySnapshot(firstSeq: 0, count: 50, rows: (0..<50).map { row($0, "row \($0)") }, savedRev: 100)
    #expect(t.savedRev == 100 && t.known == 50)
    var updates: [TranscriptModel.Update] = []
    t.onUpdate = { updates.append($0) }
    t.applySnapshot(firstSeq: 10, count: 50, rows: [], savedRev: 100)
    #expect(t.rows.count == 50 && t.firstSeq == 0 && t.count == 50 && updates.isEmpty, "nothing changed: nothing redrawn")
    t.applySnapshot(firstSeq: 10, count: 51, rows: [row(48, "edited", rev: 120), row(50, "new", rev: 121)], savedRev: 121)
    #expect(t.rows.count == 51 && t.rows[48].row.text == "edited" && t.rows[50].row.text == "new" && t.savedRev == 121)
    #expect(t.rows[47].row.text == "row 47", "rows not sent stay as held")
}
