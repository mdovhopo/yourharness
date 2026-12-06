// Wave 2: a growing reply's Markdown made again only where it changed (`Markdown.pieces`, kept
// in `Markdown.cache`): the same blocks as parsing it whole, at any point it may have reached.
import Foundation
import Testing
@testable import YourHarness

/// What a block draws as: kinds, text, inline styles and links (not the parser's block ids).
private func drawn(_ blocks: [MDBlock]) -> [String] {
    blocks.map { block in
        switch block {
        case .rule: return "rule"
        case .code(let language, let text): return "code \(language ?? "-") \(text)"
        case .text(let paragraphs):
            return paragraphs.map { p in
                let runs = p.text.runs.map { "\(String(p.text[$0.range].characters))|\($0.inlinePresentationIntent?.rawValue ?? 0)|\($0.link?.absoluteString ?? "")" }
                return "\(p.kind): \(runs.joined(separator: "¦"))"
            }.joined(separator: "\n")
        }
    }
}

/// A part of a reply as Claude writes them.
private func section(_ k: Int) -> String {
    """
    ## Step \(k): what changed

    The handler in `src/handler\(k).rs` now reads **the whole request** before it answers, so a slow client \
    can't hold a worker. See [the docs](https://example.com/docs/\(k)) and https://example.org/issue/\(k) for why.
    This line continues the paragraph, *lazily*.

    1. First, open `config.toml`.
    2. Then run:
       ```bash
       cargo test -p server\(k)

       echo done
       ```
    3. Last, check the log.

    - A point with `code`
      - nested under it

        and a second paragraph in it
    - Another point

    > A quote from the issue,
    still the quote.

    | Case | Before | After |
    |------|--------|-------|
    | \(k) | 50 ms | 2 ms |

    ```swift
    func check\(k)() -> Int {
        let x = \(k)

        return x * 2
    }
    ```
    ````markdown
    An example with a fence inside:
    ```js
    let a = 1

    Not a paragraph outside.
    ```
    ````
    #notaheading but a paragraph, then a rule:

    ---
    Setext heading
    ==============

    """
}

private func reply(_ sections: Int, from: Int = 0) -> String { (from..<from + sections).map(section).joined() }

@Test func piecesDrawAsTheWholeAtEveryPoint() {
    let text = reply(10)
    #expect(text.utf8.count > 8000 && Markdown.pieces(text).count > 15)
    var at = 0
    let chars = Array(text)
    while at <= chars.count {
        let prefix = String(chars[..<at])
        let a = drawn(Markdown.blocks(prefix)), b = drawn(Markdown.parsed(prefix, files: []))
        if a != b {
            Issue.record("differs at \(at): \(zip(a, b).first { $0 != $1 }.map { "\($0.0)\n≠\n\($0.1)" } ?? "\(a.count) vs \(b.count) blocks")")
            return
        }
        at += 53
    }
}

@Test func whatCantBeCutIsParsedWhole() {
    let body = reply(3)
    // A link defined at the end is used in the first piece; HTML can span blank lines.
    for extra in ["\n\n[docs]: https://example.com/defined-late\n", "\n\n<details>\n\nhidden\n\n</details>\n"] {
        let text = "See [the docs][docs] first.\n\n" + body + extra
        #expect(Markdown.pieces(text).count == 1)
        #expect(drawn(Markdown.blocks(text)) == drawn(Markdown.parsed(text, files: [])))
    }
    let files = [FileRef(text: "src/handler1.rs", path: "/tmp/p/src/handler1.rs", line: nil, end: nil)]
    #expect(drawn(Markdown.blocks(body, files: files)) == drawn(Markdown.parsed(body, files: files)), "files linked in every piece")
}

/// A 72 KB reply growing 300 B a tick: Markdown made whole each time against only its last piece.
@Test func aGrowingReplyParsesOnlyItsEnd() {
    let full = reply(84)
    let chars = Array(full)
    let start = chars.count - 40 * 300
    func time(_ body: () -> Void) -> Double {
        let t = ContinuousClock.now
        body()
        let d = ContinuousClock.now - t
        return Double(d.components.seconds) * 1000 + Double(d.components.attoseconds) / 1e15
    }
    var whole = 0.0, pieces = 0.0
    _ = Markdown.blocks(String(chars[..<start]))  // the reply as it was before these ticks
    _ = Markdown.cache.parses.take()
    for tick in 0..<40 {
        let text = String(chars[..<(start + tick * 300)])
        whole += time { _ = Markdown.parsed(text, files: []) }
        pieces += time { _ = Markdown.blocks(text) }
    }
    let parses = Markdown.cache.parses.take()
    // Opening a thread: a reply not seen yet, parsed in pieces against whole.
    let other = reply(84, from: 1000)
    let coldWhole = time { _ = Markdown.parsed(other, files: []) }
    let coldPieces = time { _ = Markdown.blocks(other) }
    print("Wave2 a \(other.utf8.count) B reply not seen yet: whole \(String(format: "%.2f", coldWhole)) ms, in pieces \(String(format: "%.2f", coldPieces)) ms")
    #expect(coldPieces < coldWhole * 1.5)
    print("Wave2 a \(full.utf8.count) B reply growing, per tick: whole \(String(format: "%.2f", whole / 40)) ms, pieces \(String(format: "%.2f", pieces / 40)) ms (\(parses) pieces parsed in 40 ticks of \(Markdown.pieces(full).count))")
    #expect(pieces * 4 < whole)
}
