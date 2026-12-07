// P7: pictures and diagrams kept on disk, asked again after a reconnect, sized for the phone.
import Foundation
import Testing
import UIKit
@testable import YourHarness

@Test func theDiskCacheKeepsTheNewest() {
    let disk = DiskCache(folder: "test-\(UUID().uuidString)", limit: 2500)
    for i in 0..<3 {
        disk.write("k\(i)", Data(repeating: UInt8(i), count: 1000))
        Thread.sleep(forTimeInterval: 0.02)
    }
    #expect(disk.read("k0") == nil, "past the limit: the oldest let go")
    #expect(disk.read("k1")?.count == 1000 && disk.read("k2")?.count == 1000)
}

/// A picture had once comes from disk next time: the Mac isn't asked again.
@Test @MainActor func aPictureHadOnceIsntAskedAgain() async {
    let cache = MediaCache.shared
    let before = cache.ask
    var asked: [Int] = []
    cache.ask = { _, seq, _ in asked.append(seq) }
    defer { cache.ask = before }
    let thread = "t-\(UUID().uuidString)"
    let png = UIGraphicsImageRenderer(size: CGSize(width: 40, height: 30)).image { c in UIColor.red.setFill(); c.fill(CGRect(x: 0, y: 0, width: 40, height: 30)) }.pngData()!
    // First time: asked, and kept as it came.
    #expect(cache.image(thread: thread, seq: 1, index: 0) { _ in } == nil)
    try? await Task.sleep(for: .milliseconds(200))
    #expect(asked == [1])
    cache.deliver(thread: thread, seq: 1, index: 0, image: UIImage(data: png), data: png, error: nil)
    try? await Task.sleep(for: .milliseconds(200))
    // A relaunch (nothing in memory): read from disk.
    cache.forgetMemory()
    var got: UIImage?
    _ = cache.image(thread: thread, seq: 1, index: 0) { got = $0 }
    try? await Task.sleep(for: .milliseconds(300))
    #expect(got != nil && asked == [1], "from disk, not asked again")
    MediaCache.disk.remove(MediaCache.key(thread, 1, 0))
}

/// Asked of a connection that dropped before it answered: asked again on the next.
@Test @MainActor func aPictureWaitedForIsAskedAgain() async {
    let cache = MediaCache.shared
    let before = cache.ask
    var asked: [Int] = []
    cache.ask = { _, seq, _ in asked.append(seq) }
    defer { cache.ask = before }
    let thread = "t-\(UUID().uuidString)"
    _ = cache.image(thread: thread, seq: 7, index: 0) { _ in }
    try? await Task.sleep(for: .milliseconds(200))
    cache.askAgain()
    #expect(asked.filter { $0 == 7 }.count == 2)
    cache.deliver(thread: thread, seq: 7, index: 0, image: nil, error: "gone")
}

@Test func widthIsSentOnlyWhenAsked() {
    let o = try! JSONSerialization.jsonObject(with: Data(FromApp.media(thread: "t", seq: 1, index: 0, width: 1206).json.utf8)) as! [String: Any]
    #expect(o["width"] as? Int == 1206)
    let plain = try! JSONSerialization.jsonObject(with: Data(FromApp.media(thread: "t", seq: 1, index: 0).json.utf8)) as! [String: Any]
    #expect(plain["width"] == nil)
}

/// A diagram drawn once comes from disk next time; one asked of a connection that dropped is
/// asked again.
@Test @MainActor func aDiagramDrawnOnceIsKept() async {
    let cache = DiagramCache.shared
    let before = cache.ask
    var asked: [String] = []
    cache.ask = { key, _ in asked.append(key) }
    defer { cache.ask = before }
    let source = "flowchart TD\n  A --> B\(UUID().uuidString)"
    let (key, _) = cache.state(source)
    cache.askIfNeeded(key)
    try? await Task.sleep(for: .milliseconds(50))
    cache.askAgain()
    try? await Task.sleep(for: .milliseconds(50))
    #expect(asked == [key, key], "asked again after a reconnect")
    let frame = Data(#"{"type":"diagram","key":"\#(key)","drawing":{"width":120,"height":80,"kind":"flowchart","paths":[],"labels":[]}}"#.utf8)
    guard case .diagram(_, let drawing?, _, let kept?) = ToApp.decode(frame) else { Issue.record("not a diagram"); return }
    cache.deliver(key: key, drawing: drawing, error: nil, frame: kept)
    try? await Task.sleep(for: .milliseconds(200))
    cache.forgetMemory()
    guard case .drawn(let d) = cache.state(source).state else { Issue.record("not from disk"); return }
    #expect(d.width == 120 && asked.count == 2)
    DiagramCache.disk.remove(key)
}

/// Feature `uploads`: pictures go as `images`, other files whole as `uploads` under their names.
@Test func filesGoAsUploadsAndPicturesAsImages() {
    let picture = OutgoingAttachment(mediaType: "image/jpeg", data: Data([1, 2]))
    let file = OutgoingAttachment.file("notes.pdf", Data("hello".utf8), .pdf)
    let o = try! JSONSerialization.jsonObject(with: Data(FromApp.send(id: "a", thread: "t", text: "read", now: false, images: [picture, file]).json.utf8)) as! [String: Any]
    #expect((o["images"] as? [[String: String]])?.map { $0["media_type"] } == ["image/jpeg"])
    #expect((o["uploads"] as? [[String: String]]) == [["name": "notes.pdf", "data": "aGVsbG8="]])
    let plain = try! JSONSerialization.jsonObject(with: Data(FromApp.newThread(id: "b", project: "p", text: "hi", images: [picture]).json.utf8)) as! [String: Any]
    #expect(plain["uploads"] == nil, "no uploads key for a Mac that may not know it")
    #expect(FileChip.symbol(for: "a.pdf") == "doc.richtext" && FileChip.symbol(for: "x.unknownext") == "doc")
}
