// Feature `zstd`: frames made by the Mac's encoder (yh-server's zstd_codec, level 15, 8 MB
// window), inflated by the phone's one decoder per connection, in order.
import Foundation
import Testing
@testable import YourHarness

private func frame(_ parts: [String]) -> Data { Data(base64Encoded: parts.joined())! }

private let big = #"{"type":"rows_changed","thread":"t","count":3,"rows":[{"seq":2,"rev":5,"id":"a","kind":"assistant","text":""# + (0..<2000).map { "word\($0 * 7919 % 10007) " }.joined() + #""}]}"#

struct ZstdTests {
    @Test func framesInflateToTheirMessagesInOrder() throws {
        let z = try #require(ZstdStream())
        let f1 = frame([
        "KLUv/QBoPAMAIocWGXA36ihC48kl1dkjCaFehU7L3fsSD6BCIA7EsjTJh7NjkKpUstymyDoEXLFD5THQBlDgjxVl3QpmDc0Ry2n8",
        "vJM2oyMYzxayyKYI4Kuh9lq6zW2tGuN1h7cSAwArAkDQyQsFBQ==",
        ])
        let f2 = frame([
        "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",
        ])
        let f3 = frame([
        "LAEAkGxpdmU6eyJydW5udHJ1ZX19CgQAEYwhdvMC3gVDKL0wL3YGBA==",
        ])
        let one = try #require(z.messages(f1)).map { String(decoding: $0, as: UTF8.self) }
        #expect(one == [#"{"type":"hello","protocol":18,"server":"Mac","data":"d"}"#, #"{"type":"power","power":{"percent":80,"charging":false,"plugged_in":true}}"#])
        let two = try #require(z.messages(f2)).map { String(decoding: $0, as: UTF8.self) }
        #expect(two == [big])
        // The same row again costs a few bytes: the decoder kept it.
        #expect(f3.count < 64)
        let three = try #require(z.messages(f3)).map { String(decoding: $0, as: UTF8.self) }
        #expect(three == [big, #"{"type":"live","thread":"t","live":{"running":true}}"#])
        // Decoded as messages, as the connection hands them on.
        let again = try #require(ZstdStream())
        guard case .message(.hello(let p, _, _, _, _, _)) = Incoming.decode(try #require(again.messages(f1)?.first)) else {
            Issue.record("not a hello"); return
        }
        #expect(p == 18)
    }

    @Test func aFrameFromAnotherStreamIsRefused() throws {
        let z = try #require(ZstdStream())
        #expect(z.messages(Data([1, 2, 3, 4, 5, 6, 7, 8])) == nil)
    }

    @Test func theConnectionAsksForIt() {
        let url = Connection.asking(URL(string: "ws://mac.local:7979/?token=abc")!)
        #expect(url.absoluteString == "ws://mac.local:7979/?token=abc&codec=zstd")
        #expect(Connection.asking(url) == url)
    }

    @Test func theStreamHeldIsAskedForAgainAndTakenOnce() throws {
        // The Mac's first frame names the stream.
        let first = try #require(Connection.zstream(#"{"type":"zstream","id":"00ab","resumed":true}"#))
        #expect(first.id == "00ab" && first.resumed)
        #expect(Connection.zstream(#"{"type":"hello","protocol":18}"#) == nil)
        let held = ZstdHeld()
        #expect(held.query.isEmpty, "nothing held: nothing asked")
        let task = NSObject(), other = NSObject()
        let stream = try #require(ZstdStream())
        held.keep(stream, id: "00ab", from: task)
        #expect(held.query.isEmpty, "not the connection that won")
        held.own(task)
        held.keep(stream, id: "00ab", from: task)
        #expect(held.query == [URLQueryItem(name: "zstream", value: "00ab"), URLQueryItem(name: "zat", value: "0")])
        let url = Connection.asking(URL(string: "ws://mac.local:7979/?token=abc&zstream=old&zat=9")!, resume: held.query)
        #expect(url.absoluteString == "ws://mac.local:7979/?token=abc&codec=zstd&zstream=00ab&zat=0")
        #expect(held.take("other") == nil)
        #expect(held.take("00ab") === stream)
        #expect(held.take("00ab") == nil && held.query.isEmpty, "taken once")
        // A stream that failed isn't kept.
        held.own(other)
        held.keep(stream, id: nil, from: other)
        #expect(held.query.isEmpty)
    }
}
