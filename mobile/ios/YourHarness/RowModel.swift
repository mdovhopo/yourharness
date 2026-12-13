// A transcript row ready to draw: made off the main thread as a message is decoded, so the
// main thread only styles and lays out. Markdown is parsed here, once per copy of a row.

import Foundation

struct RowModel: Sendable {
    let row: Row
    let content: RowContent
    var seq: Int { row.seq }
    var rev: Int { row.rev }

    init(_ row: Row) {
        let start = DispatchTime.now().uptimeNanoseconds
        self.row = row
        content = RowContent(row)
        RowModel.built.add()
        RowModel.making.add(Int(DispatchTime.now().uptimeNanoseconds - start))
    }

    /// How many were made (each a Markdown parse): `YH_PERF`'s `parsed`.
    static let built = Counter()
    /// The time spent making them, in nanoseconds: `YH_PERF`'s `prep`.
    static let making = Counter()
}

/// A count bumped from any thread.
final class Counter: @unchecked Sendable {
    private let lock = NSLock()
    private var n = 0
    func add(_ k: Int = 1) { lock.lock(); n += k; lock.unlock() }
    /// The count since the last take.
    func take() -> Int { lock.lock(); defer { n = 0; lock.unlock() }; return n }
}

enum RowContent: Sendable {
    case user(String, attachments: [String])
    /// Where Claude went on by itself (a job's end, a loop's tick): a quiet line at the top of
    /// the turn it started, not a message of yours (protocol 14: an `auto-` row id).
    case marker(String, date: Double?)
    case reply([MDBlock])
    case thinking(String)
    case tool(ToolSummary)
    /// A sub-agent's call (`Agent`, `Task`): a card with its run.
    case agent(ToolSummary, SubagentInfo?)
    /// Pictures Claude showed you (`show_media`): their paths on the Mac.
    case media(ToolSummary, pictures: [String])
    case notice(String, style: String?)
    case other(kind: String, text: String)

    init(_ row: Row) {
        switch row.kind {
        case "user" where (row.id ?? "").hasPrefix("auto-"): self = .marker(row.text, date: row.date)
        case "user": self = .user(row.text, attachments: row.attachments ?? [])
        case "assistant": self = .reply(Markdown.blocks(row.text, files: row.files ?? []))
        case "thinking": self = .thinking(row.text)
        case "tool" where row.subagent != nil || ["Agent", "Task"].contains(row.toolName ?? ""):
            self = .agent(ToolSummary(row), row.subagent)
        case "tool" where row.toolName == Pictures.mediaTool:
            self = .media(ToolSummary(row), pictures: Pictures.shown(row.toolInput))
        case "tool": self = .tool(ToolSummary(row))
        case "notice": self = .notice(row.text, style: row.noticeStyle)
        default: self = .other(kind: row.kind, text: row.text)
        }
    }
}

/// A tool call as one line: what it did, to what.
struct ToolSummary: Sendable {
    let name: String
    let symbol: String
    let target: String?
    let failed: Bool
    let running: Bool

    init(_ row: Row) {
        let tool = row.toolName ?? "Tool"
        failed = row.toolIsError == true
        running = row.toolResult == nil && row.toolResultLength == nil && row.toolIsError == nil
        name = ToolSummary.displayName(tool)
        symbol = switch tool {
        case "Bash", "BashOutput", "KillShell": "terminal"
        case "Read": "doc.text"
        case "Edit", "MultiEdit", "Write", "NotebookEdit": "pencil"
        case "Grep", "Glob", "ToolSearch": "magnifyingglass"
        case "WebFetch", "WebSearch": "globe"
        case "Agent", "Task": "person.2"
        case "TodoWrite", "TaskCreate", "TaskUpdate", "TaskList": "checklist"
        default: tool.hasPrefix("mcp__browser__") ? "safari" : "wrench.and.screwdriver"
        }
        target = ToolSummary.target(tool: tool, input: row.toolInput ?? "")
    }

    /// `mcp__browser__click` as "browser · click".
    static func displayName(_ tool: String) -> String {
        let parts = tool.split(separator: "__", omittingEmptySubsequences: true)
        guard tool.hasPrefix("mcp__"), parts.count >= 3 else { return tool }
        return "\(parts[1]) · \(parts[2...].joined(separator: "_"))"
    }

    /// The input field that says what the call was about. The input may be cut short on the
    /// wire, so fields are found by pattern rather than by parsing it whole.
    static func target(tool: String, input: String) -> String? {
        for key in ["file_path", "notebook_path", "path", "command", "pattern", "url", "query", "description", "selector", "prompt"] {
            guard let value = field(key, in: input), !value.isEmpty else { continue }
            switch key {
            case "file_path", "notebook_path", "path":
                let parts = value.split(separator: "/")
                return parts.suffix(2).joined(separator: "/")
            case "command", "prompt", "description":
                let line = value.split(separator: "\n", maxSplits: 1).first.map(String.init) ?? value
                return String(line.prefix(120))
            default:
                return String(value.prefix(120))
            }
        }
        return nil
    }

    static func field(_ key: String, in json: String) -> String? {
        guard let keyRange = json.range(of: "\"\(key)\"") else { return nil }
        var i = keyRange.upperBound
        while i < json.endIndex, json[i] == " " || json[i] == ":" { i = json.index(after: i) }
        guard i < json.endIndex, json[i] == "\"" else { return nil }
        i = json.index(after: i)
        var out = ""
        var escaped = false
        while i < json.endIndex {
            let c = json[i]
            if escaped {
                out.append(c == "n" ? "\n" : c == "t" ? "\t" : c)
                escaped = false
            } else if c == "\\" {
                escaped = true
            } else if c == "\"" {
                break
            } else {
                out.append(c)
            }
            i = json.index(after: i)
        }
        return out
    }
}

// MARK: - Markdown

enum MDBlock: Sendable, Equatable {
    /// Paragraphs, headings, list items and quotes in a row: one text view.
    case text([MDParagraph])
    case code(language: String?, text: String)
    case rule
}

struct MDParagraph: Sendable, Equatable {
    enum Kind: Sendable, Equatable {
        case body
        case heading(Int)
        case item(marker: String, depth: Int)
        case quote
    }

    let kind: Kind
    /// Inline styles as Foundation's markdown parser leaves them (`inlinePresentationIntent`, `link`).
    var text: AttributedString
}

enum Markdown {
    /// A reply's blocks. Its top-level pieces are parsed one by one and kept, so a reply growing
    /// parses again only what changed at its end (`pieces`); the same blocks as parsing it whole.
    static func blocks(_ source: String, files: [FileRef] = []) -> [MDBlock] {
        let pieces = pieces(source)
        guard pieces.count > 1 else { return parsed(source, files: files) }
        var out: [MDBlock] = []
        for piece in pieces {
            var next = cache.blocks(String(piece), files: files) { parsed($0, files: files) }
            // Paragraphs side by side share one text view, as when parsed whole.
            if case .text(let tail)? = out.last, case .text(let head)? = next.first {
                out[out.count - 1] = .text(tail + head)
                next.removeFirst()
            }
            out += next
        }
        return out
    }

    /// `source` cut where nothing before can change what comes after, or the reverse: before a line
    /// that starts a paragraph or heading after a blank line, outside code. Lists, quotes, tables,
    /// indented lines and what might become them stay with what's before; with a link reference
    /// definition or HTML that can span blank lines, it isn't cut at all.
    static func pieces(_ source: String) -> [Substring] {
        let utf8 = source.utf8
        guard utf8.count > 2048 else { return [source[...]] }
        var cuts: [String.Index] = []
        var fence: (char: UInt8, count: Int)?
        var blank = false
        var i = utf8.startIndex
        while i < utf8.endIndex {
            let start = i
            var end = i
            while end < utf8.endIndex, utf8[end] != 10 { end = utf8.index(after: end) }
            var j = start, indent = 0
            while j < end, utf8[j] == 32 || utf8[j] == 9 { indent += 1; j = utf8.index(after: j) }
            let first: UInt8? = j < end ? utf8[j] : nil
            var run = 0, bare = false
            if let c = first, c == 96 || c == 126 {
                var k = j
                while k < end, utf8[k] == c { run += 1; k = utf8.index(after: k) }
                while k < end, utf8[k] == 32 || utf8[k] == 9 { k = utf8.index(after: k) }
                bare = k == end
            }
            if let f = fence {
                // A closing fence has nothing after it.
                if run >= f.count, first == f.char, bare { fence = nil }
                blank = false
            } else if run >= 3, let c = first {
                if blank, indent == 0 { cuts.append(start) }
                fence = (c, run)
                blank = false
            } else if let c = first {
                if c == 60 || c == 91 && isDefinition(utf8, j, end) { return [source[...]] }  // `<!--`, `<pre>`…, `[x]: url`
                if blank, indent == 0, !(48...57).contains(c), !"-*+_>|#=~`".utf8.contains(c) || isHeading(utf8, j, end) {
                    cuts.append(start)
                }
                blank = false
            } else {
                blank = true
            }
            i = end < utf8.endIndex ? utf8.index(after: end) : end
        }
        guard !cuts.isEmpty else { return [source[...]] }
        var out: [Substring] = []
        var from = source.startIndex
        for cut in cuts where cut > from {
            out.append(source[from..<cut])
            from = cut
        }
        out.append(source[from...])
        return out
    }

    /// `[label]: …`, which links written anywhere in the reply use.
    private static func isDefinition(_ utf8: String.UTF8View, _ at: String.Index, _ end: String.Index) -> Bool {
        guard let close = utf8[at..<end].firstIndex(of: 93) else { return false }
        let next = utf8.index(after: close)
        return next < end && utf8[next] == 58
    }

    /// `# Heading` (not `#hashtag`): a block of its own.
    private static func isHeading(_ utf8: String.UTF8View, _ at: String.Index, _ end: String.Index) -> Bool {
        var k = at, n = 0
        while k < end, utf8[k] == 35 { n += 1; k = utf8.index(after: k) }
        return (1...6).contains(n) && (k == end || utf8[k] == 32)
    }

    /// Pieces parsed lately, by their text and the reply's files: two generations, the older
    /// dropped once the newer has had `limit` pieces put in.
    static let cache = PieceCache()

    final class PieceCache: @unchecked Sendable {
        private struct Key: Hashable { let text: String; let files: [FileRef] }
        private let lock = NSLock()
        private var now: [Key: [MDBlock]] = [:]
        private var before: [Key: [MDBlock]] = [:]
        private let limit = 1000
        /// Pieces parsed (not found): `YH_PERF`'s, and the tests'.
        let parses = Counter()

        func blocks(_ text: String, files: [FileRef], make: (String) -> [MDBlock]) -> [MDBlock] {
            let key = Key(text: text, files: files)
            lock.lock()
            if let hit = now[key] { lock.unlock(); return hit }
            if let hit = before[key] { now[key] = hit; lock.unlock(); return hit }
            lock.unlock()
            let made = make(text)
            parses.add()
            lock.lock()
            if now.count >= limit { before = now; now = [:] }
            now[key] = made
            lock.unlock()
            return made
        }
    }

    /// `source` parsed whole.
    static func parsed(_ source: String, files: [FileRef]) -> [MDBlock] {
        let options = AttributedString.MarkdownParsingOptions(
            allowsExtendedAttributes: false, interpretedSyntax: .full, failurePolicy: .returnPartiallyParsedIfPossible)
        guard let parsed = try? AttributedString(markdown: source, options: options) else {
            return [.text([MDParagraph(kind: .body, text: AttributedString(source))])]
        }
        var blocks: [MDBlock] = []
        var paragraphs: [MDParagraph] = []
        var lastTableRow: Int?
        func flush() {
            if !paragraphs.isEmpty { blocks.append(.text(paragraphs)) }
            paragraphs = []
        }
        for (intent, range) in parsed.runs[\.presentationIntent] {
            let text = AttributedString(parsed[range])
            guard let intent else {
                paragraphs.append(MDParagraph(kind: .body, text: text))
                continue
            }
            let kinds = intent.components.map(\.kind)
            if let code = kinds.first(where: { if case .codeBlock = $0 { true } else { false } }), case .codeBlock(let language) = code {
                flush()
                var body = String(text.characters)
                while body.hasSuffix("\n") { body.removeLast() }
                blocks.append(.code(language: language, text: body))
                continue
            }
            if kinds.contains(.thematicBreak) {
                flush()
                blocks.append(.rule)
                continue
            }
            // A table: each row one line, its cells joined.
            if let row = intent.components.first(where: { if case .tableRow = $0.kind { true } else if case .tableHeaderRow = $0.kind { true } else { false } }) {
                if lastTableRow == row.identity, var last = paragraphs.popLast() {
                    last.text += AttributedString("  ·  ") + text
                    paragraphs.append(last)
                } else {
                    paragraphs.append(MDParagraph(kind: .body, text: text))
                }
                lastTableRow = row.identity
                continue
            }
            lastTableRow = nil
            var kind = MDParagraph.Kind.body
            let depth = kinds.filter { $0 == .orderedList || $0 == .unorderedList }.count
            if depth > 0, let item = kinds.first(where: { if case .listItem = $0 { true } else { false } }), case .listItem(let ordinal) = item {
                let ordered = kinds.first(where: { $0 == .orderedList || $0 == .unorderedList }) == .orderedList
                kind = .item(marker: ordered ? "\(ordinal)." : "•", depth: depth)
            } else if case .header(let level) = kinds.first {
                kind = .heading(level)
            } else if kinds.contains(.blockQuote) {
                kind = .quote
            }
            paragraphs.append(MDParagraph(kind: kind, text: text))
        }
        flush()
        return blocks.map { block in
            guard case .text(let paragraphs) = block else { return block }
            return .text(paragraphs.map { MDParagraph(kind: $0.kind, text: linkingFiles(linkingBareURLs($0.text), files)) })
        }
    }

    /// The thread's files the Mac found named in the reply (protocol 8), made links that open
    /// them: each where it's written as a whole word, in code too, never inside another link.
    static func linkingFiles(_ text: AttributedString, _ files: [FileRef]) -> AttributedString {
        guard !files.isEmpty else { return text }
        let plain = String(text.characters)
        let token = CharacterSet.alphanumerics.union(CharacterSet(charactersIn: "_~@+-./"))
        func isToken(_ c: Character?) -> Bool { c.map { $0.unicodeScalars.allSatisfy(token.contains) } ?? false }
        var out = text
        for ref in files.sorted(by: { $0.text.count > $1.text.count }) {
            guard let url = FileLink.url(ref) else { continue }
            var from = plain.startIndex
            while let found = plain.range(of: ref.text, range: from..<plain.endIndex) {
                from = found.upperBound
                let before = found.lowerBound > plain.startIndex ? plain[plain.index(before: found.lowerBound)] : nil
                let after = found.upperBound < plain.endIndex ? plain[found.upperBound] : nil
                let next = found.upperBound < plain.endIndex ? plain.index(after: found.upperBound) : plain.endIndex
                let afterThat = next < plain.endIndex ? plain[next] : nil
                // "app.rs" isn't linked inside "src/app.rs"; a sentence's last dot may follow.
                guard !isToken(before), !isToken(after) || after == "." && !isToken(afterThat),
                      let range = Range<AttributedString.Index>(NSRange(found, in: plain), in: out),
                      !out[range].runs.contains(where: { $0.link != nil })
                else { continue }
                out[range].link = url
            }
        }
        return out
    }

    private static let detector = try? NSDataDetector(types: NSTextCheckingResult.CheckingType.link.rawValue)

    /// Web addresses written out without markdown's brackets made links too, as the Mac shows
    /// them; never inside inline code.
    static func linkingBareURLs(_ text: AttributedString) -> AttributedString {
        guard let detector else { return text }
        let plain = String(text.characters)
        guard plain.contains("://") || plain.contains("www.") else { return text }
        var out = text
        for match in detector.matches(in: plain, range: NSRange(plain.startIndex..., in: plain)) {
            guard let url = match.url, ["http", "https"].contains(url.scheme?.lowercased() ?? ""),
                  let range = Range<AttributedString.Index>(match.range, in: out),
                  !out[range].runs.contains(where: { $0.link != nil || $0.inlinePresentationIntent?.contains(.code) == true })
            else { continue }
            out[range].link = url
        }
        return out
    }
}

/// Which of a row's files are pictures the Mac sends (`media`): the same rule as its server's.
enum Pictures {
    static let mediaTool = "mcp__harness__show_media"
    static func isPicture(_ name: String) -> Bool {
        ["png", "jpg", "jpeg", "gif", "webp", "heic"].contains(name.split(separator: ".").last.map { $0.lowercased() } ?? "")
    }
    /// Your attachments that are pictures kept in the app's attachments folder.
    static func yours(_ attachments: [String]) -> [String] {
        attachments.filter { isPicture($0) && !$0.contains("/") && !$0.contains("..") }
    }
    /// What `show_media` showed: its `paths`, then `path`, the pictures among them.
    static func shown(_ input: String?) -> [String] {
        guard let object = input.flatMap({ try? JSONSerialization.jsonObject(with: Data($0.utf8)) }) as? [String: Any] else { return [] }
        var paths = (object["paths"] as? [String]) ?? []
        if let p = object["path"] as? String { paths.append(p) }
        return paths.filter(isPicture)
    }
}
