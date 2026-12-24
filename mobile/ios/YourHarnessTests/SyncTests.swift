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
    guard case .threads(_, _, let hash, _) = decode(#"{"type":"threads","projects":[],"threads":[],"hash":"abc"}"#) else { Issue.record("not threads"); return }
    #expect(hash == "abc")
    guard case .threadUpserted(_, let listHash) = decode(#"{"type":"thread_upserted","thread":{"id":"t","project_id":"p","title":"T","created_at":1,"updated_at":1,"pinned":false,"settled":false,"active":false},"list_hash":"def"}"#) else { Issue.record("not upserted"); return }
    #expect(listHash == "def")
    guard case .threadsSame(let same, let live) = decode(#"{"type":"threads_same","hash":"abc","live":[{"id":"t2","running":true,"jobs":2}]}"#) else { Issue.record("not threads_same"); return }
    #expect(same == "abc" && live.count == 1 && live[0].running == true && live[0].jobs == 2)
    guard case .options(_, _, _, _, _, _, let options, _) = decode(#"{"type":"options","models":[],"modes":[],"hash":"o1"}"#) else { Issue.record("not options"); return }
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

private func raw(_ seq: Int, _ text: String, rev: Int) -> Row {
    let d = JSONDecoder()
    d.keyDecodingStrategy = .convertFromSnakeCase
    return try! d.decode(Row.self, from: Data(#"{"seq":\#(seq),"rev":\#(rev),"id":"r\#(seq)","kind":"assistant","text":"\#(text)"}"#.utf8))
}

/// P6: 50 copies of one growing row that came together are parsed once; a snapshot of the thread
/// between them, another thread's changes and another socket's aren't joined across.
@Test func copiesOfAGrowingRowAreParsedOnce() {
    var items: [(Incoming, Int)] = (1...50).map { i in (.rows(.changed, thread: "t", firstSeq: 0, count: 10 + i / 25, savedRev: nil, rows: [raw(9, String(repeating: "w", count: i), rev: i)]), 1) }
    items.insert((.rows(.changed, thread: "u", firstSeq: 0, count: 3, savedRev: nil, rows: [raw(2, "other", rev: 7)]), 1), at: 10)
    let joined = Incoming.coalesced(items)
    #expect(joined.count == 2)
    guard case .rows(.changed, "t", _, let count, _, let rows) = joined[0].0 else { Issue.record("not joined"); return }
    #expect(rows.count == 1 && rows[0].text.count == 50 && rows[0].rev == 50 && count == 12)
    _ = RowModel.built.take()
    _ = joined.map(\.0.message)
    #expect(RowModel.built.take() == 2, "one parse per row left, not 51")

    let split = Incoming.coalesced([
        (.rows(.changed, thread: "t", firstSeq: 0, count: 5, savedRev: nil, rows: [raw(4, "a", rev: 1)]), 1),
        (.rows(.snapshot, thread: "t", firstSeq: 0, count: 5, savedRev: nil, rows: [raw(4, "b", rev: 2)]), 1),
        (.rows(.changed, thread: "t", firstSeq: 0, count: 5, savedRev: nil, rows: [raw(4, "c", rev: 3)]), 1),
        (.rows(.changed, thread: "t", firstSeq: 0, count: 5, savedRev: nil, rows: [raw(4, "d", rev: 4)]), 2),
    ])
    #expect(split.count == 4, "a snapshot between, or another socket: not joined")
    // A frame of rows read in one pass.
    guard case .rows(.snapshot, "t", 3, 9, 77, let rs) = Incoming.decode(Data(#"{"type":"snapshot","thread":"t","first_seq":3,"count":9,"saved_rev":77,"rows":[{"seq":3,"rev":1,"id":"x","kind":"user","text":"hi"}]}"#.utf8)) else { Issue.record("not rows"); return }
    #expect(rs.count == 1)
    guard case .message(.limits) = Incoming.decode(Data(#"{"type":"limits","windows":[]}"#.utf8)) else { Issue.record("not limits"); return }
}

/// P6: a frame of rows is read in one pass (it was read twice: its type, then the whole), and
/// the Markdown made after. Prints both timings; the new way mustn't be slower.
@Test func aFrameOfRowsIsReadOnce() {
    let text = String(repeating: "A streamed reply with **bold**, `code` and a [link](https://example.com). ", count: 280)
    let rows = (0..<3).map { #"{"seq":\#($0),"rev":\#($0),"id":"r\#($0)","kind":"assistant","text":"\#(text)"}"# }.joined(separator: ",")
    let frame = Data(#"{"type":"rows_changed","thread":"t","count":3,"rows":[\#(rows)]}"#.utf8)
    func time(_ body: () -> Void) -> Double {
        let start = ContinuousClock.now
        for _ in 0..<200 { body() }
        let d = ContinuousClock.now - start
        return Double(d.components.seconds) * 1000 + Double(d.components.attoseconds) / 1e15
    }
    // Decoding alone (no Markdown): the old way's two reads against one.
    let d = JSONDecoder()
    d.keyDecodingStrategy = .convertFromSnakeCase
    struct Tag: Decodable { let type: String }
    struct Changed: Decodable { let thread: String; let count: Int; let rows: [Row] }
    let twice = time { _ = try? d.decode(Tag.self, from: frame); _ = try? d.decode(Changed.self, from: frame) }
    let once = time { _ = Incoming.decode(frame) }
    print("P6 decode 200 frames of \(frame.count) B: twice \(String(format: "%.1f", twice)) ms, once \(String(format: "%.1f", once)) ms")
    #expect(once < twice)
}

/// P8: a gap in what came (rows past the end) keeps the rows held and asks to resume from them;
/// the resume's snapshot fills the gap.
@Test @MainActor func aGapResumesFromWhatsHeld() {
    var resumed = 0
    let t = TranscriptModel(threadID: "t", askEarlier: { _ in }, resubscribe: { resumed += 1 })
    t.applySnapshot(firstSeq: 0, count: 10, rows: (0..<10).map { row($0, "row \($0)") }, savedRev: nil)
    t.applyChanges([row(12, "past a gap", rev: 5)])
    #expect(resumed == 1 && t.loaded && t.rows.count == 10, "held rows kept while it resumes")
    // What the Mac sends for `known: 10`: from 40 before, everything since.
    t.applySnapshot(firstSeq: 0, count: 13, rows: (0..<13).map { row($0, "row \($0)", rev: 6) }, savedRev: nil)
    #expect(t.rows.count == 13 && t.rows[12].row.text == "row 12")
}

/// Wave 2 (`commands_table`): options with each command once read back into each project's list;
/// the older shape still read.
@Test func slashCommandsComeOnceEach() {
    guard case .options(_, _, let commands, _, _, _, let hash, _) = ToApp.decode(Data(#"{"type":"options","models":[],"modes":[],"hash":"h","command_table":[{"name":"btw"},{"name":"mcp"},{"name":"only-api"}],"project_commands":{"p1":[0,1],"p2":[0,1,2]}}"#.utf8)) else { Issue.record("not options"); return }
    #expect(commands["p1"]?.map(\.name) == ["btw", "mcp"] && commands["p2"]?.map(\.name) == ["btw", "mcp", "only-api"] && hash == "h")
    guard case .options(_, _, let old, _, _, _, _, _) = ToApp.decode(Data(#"{"type":"options","models":[],"modes":[],"commands":{"p1":[{"name":"btw"}]}}"#.utf8)) else { Issue.record("not options"); return }
    #expect(old["p1"]?.map(\.name) == ["btw"])
    let o = try! JSONSerialization.jsonObject(with: Data(FromApp.subscribeApp(compactCommands: true).json.utf8)) as! [String: Any]
    #expect(o["compact_commands"] as? Bool == true)
}

/// Wave 2 (`patches`): text added to a reply held becomes the whole row off the main thread; one
/// that doesn't follow on asks for the thread again.
@Test func textAddedToAReplyBecomesTheRow() {
    var shadow = PatchShadow()
    let snap: [(Incoming, Int)] = [(.rows(.snapshot, thread: "t", firstSeq: 0, count: 3, savedRev: nil, rows: [raw(2, "Hello", rev: 1)]), 1)]
    _ = shadow.apply(snap)
    let out = shadow.apply([(.patches(thread: "t", count: 3, patches: [RowPatch(seq: 2, rev: 2, at: 5, text: ", world")]), 1)])
    guard case .rows(.changed, "t", _, 3, _, let rows) = out[0].0 else { Issue.record("not made a row"); return }
    #expect(rows.map(\.text) == ["Hello, world"] && rows[0].rev == 2)
    // A copy missed: the text held is shorter than `at`.
    let gap = shadow.apply([(.patches(thread: "t", count: 3, patches: [RowPatch(seq: 2, rev: 4, at: 40, text: "!")]), 1)])
    guard case .rowsGap("t") = gap[0].0.message else { Issue.record("not a gap"); return }
    // Another socket's copy isn't this one's.
    let other = shadow.apply([(.patches(thread: "t", count: 3, patches: [RowPatch(seq: 2, rev: 3, at: 12, text: "!")]), 2)])
    guard case .rowsGap = other[0].0.message else { Issue.record("not a gap"); return }
    guard case .patches("t", 3, let ps) = Incoming.decode(Data(#"{"type":"rows_patched","thread":"t","count":3,"patches":[{"seq":2,"rev":9,"at":5,"text":"more"}]}"#.utf8)) else { Issue.record("not patches"); return }
    #expect(ps.count == 1 && ps[0].at == 5)
}

/// Wave 2: what a phone decodes and parses for one tick of a long reply growing: the whole row
/// again (73 KB) against the text added (300 B), Markdown included, for a reply of one long
/// paragraph (nothing to cut: parsed whole each tick) and one of paragraphs (only its end parsed
/// again, `Markdown.pieces`), against parsing that one whole as before. Prints them.
@Test func aTickOfALongReplyIsCheapAsAPatch() {
    func time(_ n: Int, _ body: () -> Void) -> Double {
        let start = ContinuousClock.now
        for _ in 0..<n { body() }
        let d = ContinuousClock.now - start
        return (Double(d.components.seconds) * 1000 + Double(d.components.attoseconds) / 1e15) / Double(n)
    }
    func json(_ o: [String: Any]) -> Data { try! JSONSerialization.data(withJSONObject: o) }
    let line = "A streamed reply line, with **bold**, `code` and words enough to look real. "
    let paragraph = String(repeating: line, count: 950)
    let paragraphs = (0..<190).map { "Paragraph \($0): " + String(repeating: line, count: 5) }.joined(separator: "\n\n")
    for (name, body) in [("one paragraph", paragraph), ("paragraphs", paragraphs)] {
        var shadow = PatchShadow()
        _ = shadow.apply([(.rows(.snapshot, thread: "t", firstSeq: 0, count: 3, savedRev: nil, rows: [raw(2, "x", rev: 1)]), 1)])
        _ = shadow.apply([(Incoming.decode(json(["type": "rows_changed", "thread": "t", "count": 3, "rows": [["seq": 2, "rev": 2, "id": "r2", "kind": "assistant", "text": body]]])), 1)])
        var grown = body, rev = 3
        let w = time(20) {
            grown += String(repeating: "w", count: 300); rev += 1
            _ = Incoming.decode(json(["type": "rows_changed", "thread": "t", "count": 3, "rows": [["seq": 2, "rev": rev, "id": "r2", "kind": "assistant", "text": grown]]])).message
        }
        var at = body.utf8.count
        let p = time(20) {
            let made = shadow.apply([(Incoming.decode(json(["type": "rows_patched", "thread": "t", "count": 3, "patches": [["seq": 2, "rev": 100 + at, "at": at, "text": String(repeating: "m", count: 300)]]])), 1)])
            _ = made[0].0.message
            at += 300
        }
        var plain = body
        let before = time(20) { plain += String(repeating: "b", count: 300); _ = Markdown.parsed(plain, files: []) }
        print("Wave2 a tick of a \(body.utf8.count) B reply (\(name)): whole row \(String(format: "%.2f", w)) ms, patch \(String(format: "%.2f", p)) ms (decode + Markdown); Markdown whole as before \(String(format: "%.2f", before)) ms")
        #expect(p <= w * 1.5)
        if name == "paragraphs" { #expect(p * 4 < before && w * 2 < before) }
    }
}

/// Wave 2 (`automation_changes`): what changed made to the automations held (one changed in
/// place, one removed, one added at the end), the flags and hash with it; asked for in
/// `subscribe_app`.
@Test func automationChangesMakeTheList() {
    let a = { (id: String, name: String) in #"{"id":"\#(id)","name":"\#(name)","prompt":"p","is_global":true,"trigger_kind":"manual","trigger_summary":"Manual / CLI","thread_policy":"new","notify":"always","overlap":"skip","enabled":true}"# }
    guard case .automations(_, _, let held, _) = decode(#"{"type":"automations","paused_all":false,"hide_threads":false,"automations":[\#(a("a", "A")),\#(a("b", "B")),\#(a("c", "C"))],"hash":"h1"}"#) else { Issue.record("not automations"); return }
    guard case .automationsChanged(let paused, let hidden, let upserted, let removed, let hash) = decode(#"{"type":"automations_changed","paused_all":true,"hide_threads":false,"upserted":[\#(a("b", "B2")),\#(a("d", "D"))],"removed":["a"],"hash":"h2"}"#) else { Issue.record("not automations_changed"); return }
    #expect(paused && !hidden && hash == "h2")
    #expect(held.applying(upserted: upserted, removed: removed).map(\.name) == ["B2", "C", "D"])
    guard case .automationsChanged(_, _, let none, let gone, _) = decode(#"{"type":"automations_changed","paused_all":false,"hide_threads":true}"#) else { Issue.record("flags only"); return }
    #expect(none.isEmpty && gone.isEmpty && held.applying(upserted: none, removed: gone) == held)
    #expect(object(.subscribeApp(automationChanges: true))["automation_changes"] as? Bool == true)
    #expect(object(.subscribeApp()).keys.sorted() == ["type"])
}

/// Protocol 17: what the Mac's new threads start with comes with the options; an older Mac
/// sends none, and New Thread shows a plain Default.
@Test func theMacsNewThreadDefaultsAreRead() {
    guard case .options(_, _, _, _, _, let defaults, _, _) = decode(#"{"type":"options","models":[],"modes":[],"defaults":{"agent":"antigravity","model":"opus","effort":"high"}}"#) else { Issue.record("not options"); return }
    #expect(defaults == NewThreadDefaults(agent: "antigravity", model: "opus", effort: "high"))
    guard case .options(_, _, _, _, _, let none, _, _) = decode(#"{"type":"options","models":[],"modes":[]}"#) else { Issue.record("not options"); return }
    #expect(none == NewThreadDefaults())
    #expect(NewThreadScreen.start(defaults) == ("antigravity", "", ""))
}

/// What a dropped connection left unanswered goes again on the next, in order and with the same
/// IDs, until it's answered; what's too old doesn't, and input to a page never does.
@Test func unansweredActionsGoAgain() {
    let start = Date(timeIntervalSince1970: 1_000_000)
    var u = Unanswered()
    #expect(u.isEmpty)
    u.add(.pin(id: "1", thread: "t", on: true), at: start)
    u.add(.send(id: "2", thread: "t", text: "hi", now: false, images: [], timing: nil), at: start.addingTimeInterval(500))
    u.add(.stop(id: "3", thread: "t"), at: start.addingTimeInterval(501))
    u.add(.browserInput(id: "4", thread: "t", input: .reload), at: start.addingTimeInterval(502))
    u.add(.stop(id: "5", thread: "t"), at: start.addingTimeInterval(503))
    #expect(u.remove("5")?.actionID == "5" && u.remove("5") == nil, "answered once")

    var (again, late) = u.again(now: start.addingTimeInterval(520))
    #expect(again.compactMap(\.actionID) == ["1", "2", "3"] && late.isEmpty)
    // Dropped again before any answer, a while later.
    (again, late) = u.again(now: start.addingTimeInterval(700))
    #expect(again.compactMap(\.actionID) == ["2"] && late.compactMap(\.actionID) == ["1"], "Stop is for the turn you saw")
    #expect(u.remove("2") != nil && u.isEmpty)
    #expect(FromApp.stopLoop(id: "6", thread: "t").actionID == "6", "without one it's never sent")
}
