// The messages the Mac and the phone trade (docs/mobile.md, "The wire"), mirroring
// crates/yh-proto (protocol 5: live state, actions, the whole app's controls, sub-agents, pictures,
// diagrams, search, files, commands, limits, side chats). JSON text frames tagged with `type`, keys in snake_case.
// Unknown messages and fields are ignored.

import Foundation
import SwiftUI
import UIKit

struct Project: Codable, Sendable, Hashable, Identifiable {
    let id: String
    let name: String
    /// Protocol 3: its permission mode (`auto`, `ask`, `acceptEdits`, `plan`, `bypass`).
    let mode: String?
}

/// A model a thread can use (protocol 3's `options`).
struct ModelOption: Codable, Sendable, Hashable, Identifiable {
    let id: String
    let name: String
    let efforts: [String]
    let auto: Bool

    enum CodingKeys: String, CodingKey { case id, name, efforts, auto }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        efforts = try c.decodeIfPresent([String].self, forKey: .efforts) ?? []
        auto = try c.decodeIfPresent(Bool.self, forKey: .auto) ?? false
    }
}

/// Protocol 11: an agent other than Claude a new thread can run on, with its own models.
struct AgentOption: Codable, Sendable, Hashable, Identifiable {
    /// As threads carry it (`antigravity`).
    let id: String
    let name: String
    let models: [ModelOption]
    /// The model it runs when none is chosen, when the Mac knows.
    let defaultModel: String?
}

/// Protocol 17: what a new thread on the Mac starts with when nothing is chosen: the agent last
/// picked for one (nil: Claude), Claude's model and effort from its Settings (nil: Claude Code's
/// own). Another agent's default model is its `AgentOption.defaultModel`.
struct NewThreadDefaults: Codable, Sendable, Hashable {
    var agent: String?
    var model: String?
    var effort: String?
}

/// Protocol 11: an agent's usage limits, each group of models that shares them.
struct AgentLimits: Decodable, Sendable, Hashable, Identifiable {
    let agent: String
    /// "Google AI Pro".
    let plan: String?
    let groups: [LimitGroup]
    /// When they were read (seconds since 1970).
    let updatedAt: Double?
    var id: String { agent }
}

/// Models that share limits ("Gemini Models"), and their windows.
struct LimitGroup: Decodable, Sendable, Hashable, Identifiable {
    let name: String
    let description: String?
    let windows: [LimitWindow]
    var id: String { name }
}

struct ThreadInfo: Codable, Sendable, Hashable, Identifiable {
    let id: String
    let projectId: String
    let title: String
    /// Milliseconds since 1970.
    let createdAt: Double
    let updatedAt: Double
    let pinned: Bool
    let settled: Bool
    let model: String?
    /// Protocol 3: the effort chosen for it.
    let effort: String?
    /// Working now, or its rows changed in the last few seconds.
    let active: Bool
    /// Protocol 2: a turn is under way; something waits on you.
    let running: Bool?
    let waiting: Bool?
    /// Commands and sub-agents running in the background, after its turn.
    let jobs: Int?
    /// Protocol 11: the agent it runs on (`antigravity`); nil is Claude.
    var agent: String? = nil
    /// Protocol 12: the automation that created this thread, if any.
    var automationId: String? = nil
    /// Protocol 13: the thread whose agent started this one, which it's listed under.
    var parentId: String? = nil
    /// When it was settled (ms since 1970): the shelf's order, as on the Mac; older Macs send none.
    var settledAt: Double? = nil
    /// Protocol 14: the `/loop` it runs, waiting for its next tick.
    var loop: LoopInfo? = nil

    var isRunning: Bool { running ?? active }
    var isWaiting: Bool { waiting ?? false }
    var backgroundJobs: Int { jobs ?? 0 }
    var isAutomationThread: Bool { automationId != nil }

    /// This entry with what's working in it now (`threads_same`): none means idle.
    func with(live l: ThreadLive?) -> ThreadInfo {
        ThreadInfo(id: id, projectId: projectId, title: title, createdAt: createdAt, updatedAt: updatedAt, pinned: pinned, settled: settled,
                   model: model, effort: effort, active: l?.active ?? false, running: l?.running ?? false, waiting: l?.waiting ?? false,
                   jobs: l?.jobs ?? 0, agent: agent, automationId: automationId, parentId: parentId, settledAt: settledAt, loop: l?.loop)
    }

    /// This entry last saved at `at` (`threads_live`).
    func saved(at: Double) -> ThreadInfo {
        ThreadInfo(id: id, projectId: projectId, title: title, createdAt: createdAt, updatedAt: at, pinned: pinned, settled: settled,
                   model: model, effort: effort, active: active, running: running, waiting: waiting,
                   jobs: jobs, agent: agent, automationId: automationId, parentId: parentId, settledAt: settledAt, loop: loop)
    }
}

/// Protocol 16 (`list_hash`): what's working in a thread now, the part of its list entry that
/// changes as it works.
struct ThreadLive: Codable, Sendable, Hashable {
    let id: String
    var active: Bool? = nil
    var running: Bool? = nil
    var waiting: Bool? = nil
    var jobs: Int? = nil
    var loop: LoopInfo? = nil
    /// In `threads_live`: when it was last saved, when that moved.
    var updatedAt: Double? = nil
}

/// Protocol 12: one run in an automation's history.
struct AutomationRunInfo: Codable, Sendable, Hashable, Identifiable {
    let at: Double
    let threadId: String?
    let error: String?
    let caughtUp: Bool?
    let manual: Bool?
    /// `done`, `running`, `waiting`, `skipped`, `error`.
    let status: String
    let triggerReason: String?
    let durationSecs: Double?

    var id: String { "\(at)-\(threadId ?? status)" }
}

/// Protocol 12: an automation configured on the Mac.
extension [AutomationInfo] {
    /// `automations_changed` made to the automations held: removed ones go, changed ones in
    /// place, new ones at the end (as the Mac checked it makes its list).
    func applying(upserted: [AutomationInfo], removed: [String]) -> [AutomationInfo] {
        var held = filter { !removed.contains($0.id) }
        for u in upserted {
            if let i = held.firstIndex(where: { $0.id == u.id }) { held[i] = u } else { held.append(u) }
        }
        return held
    }
}

struct AutomationInfo: Codable, Sendable, Hashable, Identifiable {
    let id: String
    let name: String
    let prompt: String
    let isGlobal: Bool
    let projectId: String?
    /// `schedule`, `system`, `file_watch`, `repo`, `manual`.
    let triggerKind: String
    let triggerSummary: String
    let scheduleText: String?
    let systemEvent: String?
    let systemApp: String?
    let systemPower: String?
    let watchPath: String?
    let watchGlob: String?
    let repoEvent: String?
    let repoBranch: String?
    /// `new`, `new_settle_previous`, `same`.
    let threadPolicy: String
    let agent: String?
    let model: String?
    let effort: String?
    let mode: String?
    let workingDir: String?
    /// `always`, `needs_attention`, `silent`.
    let notify: String
    let cooldownSecs: Int?
    let acPowerOnly: Bool?
    /// `skip`, `queue`, `allow`.
    let overlap: String
    let enabled: Bool
    let done: Bool?
    let nextRun: Double?
    let threadId: String?
    let lastThreadId: String?
    let slug: String?
    let runs: [AutomationRunInfo]?

    var recentRuns: [AutomationRunInfo] { runs ?? [] }
    var isDone: Bool { done ?? false }
    var latestThreadID: String? { recentRuns.first(where: { $0.threadId != nil })?.threadId ?? lastThreadId ?? threadId }
}

/// Protocol 12: draft payload sent from iPhone to create or update an automation.
struct AutomationDraft: Sendable, Hashable {
    var id: String?
    var name: String
    var prompt: String
    var isGlobal: Bool
    var projectId: String?
    var triggerKind: String
    var scheduleText: String?
    var systemEvent: String?
    var systemApp: String?
    var systemPower: String?
    var watchPath: String?
    var watchGlob: String?
    var repoEvent: String?
    var repoBranch: String?
    var threadPolicy: String
    var agent: String?
    var model: String?
    var effort: String?
    var mode: String?
    var workingDir: String?
    var notify: String?
    var cooldownSecs: Int
    var acPowerOnly: Bool
    var overlap: String?
    var enabled: Bool?

    var object: [String: Any] {
        var out: [String: Any] = [
            "name": name,
            "prompt": prompt,
            "is_global": isGlobal,
            "trigger_kind": triggerKind,
            "thread_policy": threadPolicy,
            "cooldown_secs": cooldownSecs,
            "ac_power_only": acPowerOnly,
        ]
        if let id { out["id"] = id }
        if let projectId { out["project_id"] = projectId }
        if let scheduleText { out["schedule_text"] = scheduleText }
        if let systemEvent { out["system_event"] = systemEvent }
        if let systemApp { out["system_app"] = systemApp }
        if let systemPower { out["system_power"] = systemPower }
        if let watchPath { out["watch_path"] = watchPath }
        if let watchGlob { out["watch_glob"] = watchGlob }
        if let repoEvent { out["repo_event"] = repoEvent }
        if let repoBranch { out["repo_branch"] = repoBranch }
        if let agent { out["agent"] = agent }
        if let model { out["model"] = model }
        if let effort { out["effort"] = effort }
        if let mode { out["mode"] = mode }
        if let workingDir { out["working_dir"] = workingDir }
        if let notify { out["notify"] = notify }
        if let overlap { out["overlap"] = overlap }
        if let enabled { out["enabled"] = enabled }
        return out
    }
}

/// A request waiting on you: a tool to allow, Claude's question (`AskUserQuestion`) or a plan
/// (`ExitPlanMode`).
struct Request: Decodable, Sendable, Hashable, Identifiable {
    let id: String
    let tool: String
    let description: String
    /// JSON, trimmed to 4000 characters on the wire.
    let input: String
}

/// An MCP server's question mid-call: `form` (accepted with its defaults, or declined) or `url`
/// (a page to visit).
struct MCPQuestion: Decodable, Sendable, Hashable, Identifiable {
    let id: String
    let server: String
    let message: String
    let mode: String?
    let url: String?
}

struct Queued: Decodable, Sendable, Hashable, Identifiable {
    let id: String
    let text: String
}

/// Protocol 14: a `/loop` Claude keeps (`ScheduleWakeup` or `CronCreate`): alive until it stops
/// scheduling, is stopped, or its `claude` ends. The countdown to `nextAt` ticks here.
struct LoopInfo: Codable, Sendable, Hashable {
    /// Its next run, seconds since 1970; nil while a tick runs.
    let nextAt: Double?
    /// How often and why: "Every minute · checking CI".
    let detail: String?

    /// "next run in 7:42", "running now".
    func next(at now: Date, running: Bool) -> String {
        if running { return "running now" }
        guard let nextAt else { return "waiting" }
        let left = max(0, Int(nextAt - now.timeIntervalSince1970))
        let (h, m, s) = (left / 3600, left % 3600 / 60, left % 60)
        return h > 0 ? String(format: "next run in %d:%02d:%02d", h, m, s) : String(format: "next run in %d:%02d", m, s)
    }
}

/// Something Claude left running: a command, a watch (Monitor) or a sub-agent in the
/// background. Its clock ticks here; the Mac sends it again only when it changes.
struct Job: Decodable, Sendable, Hashable, Identifiable {
    let id: String
    /// `command`, `watch` or `agent`.
    let kind: String
    let description: String
    let background: Bool?
    /// Seconds since 1970.
    let startedAt: Double
    /// What a watch last saw, or what a sub-agent is doing now.
    let lastLine: String?
    /// The running sub-agent that started it: it counts with that one.
    let agent: String?
}

/// What the open thread's run is doing, beyond its rows.
struct Live: Decodable, Sendable, Equatable {
    let running: Bool
    let activity: String?
    let requests: [Request]
    let questions: [MCPQuestion]
    let queue: [Queued]
    /// What's running, sub-agents first.
    let jobs: [Job]
    let contextTokens: Int?
    let contextWindow: Int?
    /// Protocol 14: the `/loop` it runs.
    let loop: LoopInfo?

    enum CodingKeys: String, CodingKey { case running, activity, requests, questions, queue, jobs, contextTokens, contextWindow, loop }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        running = try c.decodeIfPresent(Bool.self, forKey: .running) ?? false
        activity = try c.decodeIfPresent(String.self, forKey: .activity)
        requests = try c.decodeIfPresent([Request].self, forKey: .requests) ?? []
        questions = try c.decodeIfPresent([MCPQuestion].self, forKey: .questions) ?? []
        queue = try c.decodeIfPresent([Queued].self, forKey: .queue) ?? []
        jobs = try c.decodeIfPresent([Job].self, forKey: .jobs) ?? []
        contextTokens = try c.decodeIfPresent(Int.self, forKey: .contextTokens)
        contextWindow = try c.decodeIfPresent(Int.self, forKey: .contextWindow)
        loop = try c.decodeIfPresent(LoopInfo.self, forKey: .loop)
    }
}

struct Row: Codable, Sendable {
    let seq: Int
    /// Of two copies of a row, the higher `rev` is newer, whichever message brought it.
    let rev: Int
    /// Left out by a Mac asked for lean rows (`lean_rows`) but on markers (`auto-…`).
    let id: String?
    let kind: String
    let text: String
    let toolName: String?
    let toolInput: String?
    let toolResult: String?
    let toolResultLength: Int?
    let toolIsError: Bool?
    let noticeStyle: String?
    /// Seconds since 1970.
    let date: Double?
    let turnEndedAt: Double?
    let attachments: [String]?
    let changedFiles: [String]?
    /// Protocol 4: a sub-agent's call, its run summarized.
    let subagent: SubagentInfo?
    /// Protocol 8: the thread's files a reply names, for links.
    let files: [FileRef]?
    /// Protocol 16 (`slim`): cut for the transcript (a tool call to what it was about, no result;
    /// thinking to its start): opening it asks for it whole.
    var slim: Bool? = nil
    /// With `slim`: the whole text's length, when thinking was cut.
    var textLength: Int? = nil

    /// This row with `more` added to its text (`rows_patched`), at `rev`.
    func appending(_ more: String, rev: Int) -> Row {
        Row(seq: seq, rev: rev, id: id, kind: kind, text: text + more, toolName: toolName, toolInput: toolInput, toolResult: toolResult,
            toolResultLength: toolResultLength, toolIsError: toolIsError, noticeStyle: noticeStyle, date: date, turnEndedAt: turnEndedAt,
            attachments: attachments, changedFiles: changedFiles, subagent: subagent, files: files, slim: slim, textLength: textLength)
    }
}

/// Protocol 16 (`patches`): text added to a row; `at`, how long its text was before, in UTF-8 bytes.
struct RowPatch: Decodable, Sendable {
    let seq: Int
    let rev: Int
    let at: Int
    let text: String
}

/// A file of the thread's folder a reply names (protocol 8): as written there, the path it is
/// (relative to the folder), the lines it points at.
struct FileRef: Codable, Sendable, Hashable {
    let text: String
    let path: String
    let line: Int?
    let end: Int?
}

/// One entry of a folder in the thread's folder (protocol 8).
struct DirEntry: Decodable, Sendable, Hashable, Identifiable {
    let name: String
    let folder: Bool
    /// Git ignores it: dimmed.
    let ignored: Bool?
    let size: Int?
    var id: String { name }
}

/// A line of a file, coloured as the Mac colours it (made as the frame is decoded).
struct FileLine: Sendable, Hashable {
    let text: String
    let styled: AttributedString
}

/// A page of a file (protocol 8): `lines` start at `from`, of `total`.
struct FilePage: Sendable {
    /// `text`, `binary` or `image`.
    let kind: String
    let size: Int
    let modified: Double
    let total: Int
    let from: Int
    let lines: [FileLine]
    let note: String?
    let image: UIImage?
    let unchanged: Bool

    fileprivate struct Raw: Decodable {
        let kind: String
        let size: Int
        let modified: Double
        let total: Int?
        let from: Int?
        let lines: [String]?
        let spans: [[[Int]]]?
        let note: String?
        let data: String?
        let unchanged: Bool?
    }

    /// Kind 0 keyword, 1 string, 2 comment, 3 number: the colours Xcode uses for them.
    static let colours: [Color] = [Color(uiColor: .systemPink), Color(uiColor: .systemRed), .secondary, Color(uiColor: .systemBlue)]

    fileprivate init(_ raw: Raw) {
        kind = raw.kind
        size = raw.size
        modified = raw.modified
        total = raw.total ?? 0
        from = raw.from ?? 0
        note = raw.note
        unchanged = raw.unchanged ?? false
        image = raw.data.flatMap { Data(base64Encoded: $0) }.flatMap(UIImage.init(data:)).map(ToApp.fitted)
        let spans = raw.spans ?? []
        lines = (raw.lines ?? []).enumerated().map { i, text in
            var styled = AttributedString(text)
            for span in i < spans.count ? spans[i] : [] where span.count == 3 && span[1] > span[0] {
                guard let range = Range<AttributedString.Index>(NSRange(location: span[0], length: span[1] - span[0]), in: styled) else { continue }
                styled[range].foregroundColor = FilePage.colours[min(max(span[2], 0), 3)]
            }
            return FileLine(text: text, styled: styled)
        }
    }
}

extension Row {
    /// The same row whatever its `rev`: a server started again numbers its copies anew.
    func sameContent(as o: Row) -> Bool {
        seq == o.seq && id == o.id && kind == o.kind && text == o.text && toolName == o.toolName && toolInput == o.toolInput
            && toolResult == o.toolResult && toolResultLength == o.toolResultLength && toolIsError == o.toolIsError
            && noticeStyle == o.noticeStyle && date == o.date && turnEndedAt == o.turnEndedAt && attachments == o.attachments
            && changedFiles == o.changedFiles && subagent == o.subagent && files == o.files
    }
}

/// One open PR as the project's page on the Mac lists it (protocol 5): in a stack (`stack`, its
/// bottom PR; `depth`, how far up) and a section (`review`, `mine`, `others`).
struct PullInfo: Decodable, Sendable, Hashable, Identifiable {
    let repo: String
    let number: Int
    let title: String
    let url: String
    let author: String?
    let draft: Bool
    let review: String?
    let checks: String?
    let mergeStatus: String?
    let autoMerge: Bool?
    let inMergeQueue: Bool?
    let updatedAt: String?
    let head: String
    let base: String
    let mine: Bool
    let section: String
    let stack: String
    let depth: Int
    var id: String { "\(repo)#\(number)" }
}

/// A project's PRs as the Mac answered.
struct PullsAnswer: Sendable {
    let pulls: [PullInfo]
    let errors: [String]
    let accounts: [String]
}

/// One PR in full, for its review page (protocol 6): the Mac reads it through `gh` or `glab`.
struct PullDetail: Decodable, Sendable, Hashable {
    let repo: String
    let number: Int
    let title: String
    let url: String
    /// `open`, `merged`, `closed`.
    let state: String
    let draft: Bool
    let author: String?
    let body: String?
    let head: String
    let base: String
    let additions: Int?
    let deletions: Int?
    let changedFiles: Int?
    let commits: Int?
    let createdAt: String?
    let updatedAt: String?
    let mergedAt: String?
    let labels: [String]?
    /// `approved`, `changesRequested`, `required` or empty.
    let review: String?
    /// `CLEAN`, `BLOCKED`, `BEHIND`, `DIRTY`, `UNSTABLE`, `DRAFT`, `UNKNOWN`.
    let mergeStatus: String?
    let autoMerge: Bool?
    /// Failing first.
    let checks: [PullCheck]?
    /// Oldest first.
    let comments: [PullComment]?
    /// Of `squash`, `merge`, `rebase`, the repo's default first.
    let mergeMethods: [String]?
}

/// A file a PR changes (protocol 6).
struct PullFile: Decodable, Sendable, Hashable, Identifiable {
    let path: String
    let previousPath: String?
    /// `added`, `removed`, `modified`, `renamed`, `copied`, `changed`.
    let status: String
    let additions: Int?
    let deletions: Int?
    /// Whether the forge gives its diff (not for huge or binary files).
    let hasPatch: Bool?
    var id: String { path }
}

/// A line of a file's diff, numbered as in the file before (`old`) and after (`new`).
struct DiffLine: Sendable, Hashable {
    enum Kind: Sendable, Hashable { case hunk, context, added, removed, note }
    let kind: Kind
    let old: Int?
    let new: Int?
    let text: String

    /// A unified diff's hunks (what GitHub's `patch` holds) as lines. Call it off the main thread.
    static func parse(_ patch: String) -> [DiffLine] {
        var lines: [DiffLine] = []
        var old = 0, new = 0
        for raw in patch.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = raw.hasSuffix("\r") ? raw.dropLast() : raw
            guard let first = line.first else {
                if !lines.isEmpty { lines.append(DiffLine(kind: .context, old: old, new: new, text: "")); old += 1; new += 1 }
                continue
            }
            switch first {
            case "@":
                // `@@ -12,7 +12,8 @@ fn context()`
                let parts = line.split(separator: " ")
                if parts.count >= 3 {
                    old = Int(parts[1].dropFirst().split(separator: ",").first ?? "") ?? old
                    new = Int(parts[2].dropFirst().split(separator: ",").first ?? "") ?? new
                }
                lines.append(DiffLine(kind: .hunk, old: nil, new: nil, text: String(line)))
            case "+":
                if line.hasPrefix("+++ ") && lines.isEmpty { continue }
                lines.append(DiffLine(kind: .added, old: nil, new: new, text: String(line.dropFirst()))); new += 1
            case "-":
                if line.hasPrefix("--- ") && lines.isEmpty { continue }
                lines.append(DiffLine(kind: .removed, old: old, new: nil, text: String(line.dropFirst()))); old += 1
            case "\\":
                lines.append(DiffLine(kind: .note, old: nil, new: nil, text: String(line.dropFirst(2))))
            default:
                lines.append(DiffLine(kind: .context, old: old, new: new, text: String(line.dropFirst()))); old += 1; new += 1
            }
        }
        // The empty line a patch ending in a newline leaves.
        if let last = lines.last, last.kind == .context, last.text.isEmpty { lines.removeLast() }
        return lines
    }
}

struct PullCheck: Decodable, Sendable, Hashable {
    let name: String
    let workflow: String?
    /// `passing`, `failing`, `pending`, `skipped`.
    let state: String
    let url: String?
}

struct PullComment: Decodable, Sendable, Hashable {
    let author: String?
    let body: String
    let at: String?
    /// `comment`, `review` or `code`.
    let kind: String
    /// `approved`, `changesRequested`, `commented`, `dismissed`.
    let verdict: String?
    let path: String?
    let line: Int?
    let url: String?
}

/// A thread's browser around its pictures (protocol 7): its tabs, and the page's size in CSS
/// pixels, which is where a tap on a picture lands.
struct BrowserState: Decodable, Sendable, Equatable {
    var tabs: [BrowserTab] = []
    var selected: Int?
    var canBack = false
    var canForward = false
    var width: Double = 0
    var height: Double = 0
    /// Taken over on the Mac: the agent's actions wait; yours still work.
    var userControl = false
    /// The focused element takes typing.
    var editing = false
    var dialog: BrowserDialog?

    var shown: BrowserTab? { tabs.first { $0.id == selected } ?? tabs.last }

    init() {}
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        tabs = try c.decodeIfPresent([BrowserTab].self, forKey: .tabs) ?? []
        selected = try c.decodeIfPresent(Int.self, forKey: .selected)
        canBack = try c.decodeIfPresent(Bool.self, forKey: .canBack) ?? false
        canForward = try c.decodeIfPresent(Bool.self, forKey: .canForward) ?? false
        width = try c.decodeIfPresent(Double.self, forKey: .width) ?? 0
        height = try c.decodeIfPresent(Double.self, forKey: .height) ?? 0
        userControl = try c.decodeIfPresent(Bool.self, forKey: .userControl) ?? false
        editing = try c.decodeIfPresent(Bool.self, forKey: .editing) ?? false
        dialog = try c.decodeIfPresent(BrowserDialog.self, forKey: .dialog)
    }
    private enum CodingKeys: String, CodingKey { case tabs, selected, canBack, canForward, width, height, userControl, editing, dialog }
}

struct BrowserTab: Decodable, Sendable, Equatable, Identifiable {
    let id: Int
    var title: String = ""
    var url: String = ""
    var loading = false

    private enum CodingKeys: String, CodingKey { case id, title, url, loading }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(Int.self, forKey: .id)
        title = try c.decodeIfPresent(String.self, forKey: .title) ?? ""
        url = try c.decodeIfPresent(String.self, forKey: .url) ?? ""
        loading = try c.decodeIfPresent(Bool.self, forKey: .loading) ?? false
    }
}

/// A thread's browser in a few words (protocol 7): pages open, the shown one, and when the agent
/// last opened one (seconds since 1970).
struct BrowserSummary: Decodable, Sendable, Equatable {
    let tabs: Int
    let url: String?
    let title: String?
    let openedAt: Double?
}

struct BrowserDialog: Decodable, Sendable, Equatable {
    /// `alert`, `confirm` or `prompt`.
    let kind: String
    let message: String
    let defaultText: String?
}

/// What the phone does in a thread's browser (protocol 7); points in the page's CSS pixels.
enum BrowserInput: Sendable, Equatable {
    case tap(x: Double, y: Double)
    case scroll(x: Double, y: Double, dx: Double, dy: Double)
    case text(String)
    case key(String)
    case navigate(String)
    case back, forward, reload
    case open(String)
    case selectTab(Int)
    case closeTab(Int)
    case size(String, width: Double? = nil, height: Double? = nil)
    case dialog(accept: Bool, text: String?)

    var object: [String: Any] {
        switch self {
        case .tap(let x, let y): ["kind": "tap", "x": x, "y": y]
        case .scroll(let x, let y, let dx, let dy): ["kind": "scroll", "x": x, "y": y, "dx": dx, "dy": dy]
        case .text(let text): ["kind": "text", "text": text]
        case .key(let key): ["kind": "key", "key": key]
        case .navigate(let url): ["kind": "navigate", "url": url]
        case .back: ["kind": "back"]
        case .forward: ["kind": "forward"]
        case .reload: ["kind": "reload"]
        case .open(let url): ["kind": "open", "url": url]
        case .selectTab(let tab): ["kind": "select_tab", "tab": tab]
        case .closeTab(let tab): ["kind": "close_tab", "tab": tab]
        case .size(let preset, let width, let height):
            if let width, let height { ["kind": "size", "preset": preset, "width": width, "height": height] } else { ["kind": "size", "preset": preset] }
        case .dialog(let accept, let text): text.map { ["kind": "dialog", "accept": accept, "text": $0] } ?? ["kind": "dialog", "accept": accept]
        }
    }
}

/// A slash command the composer offers (protocol 5).
struct SlashCommand: Codable, Sendable, Hashable, Identifiable {
    let name: String
    let hint: String?
    let description: String?
    var id: String { name }
}

/// A usage window: how much is used (0 to 1), when it starts over (protocol 5).
/// The Claude subscription a Mac's limits belong to (one per Mac for now). Sent by Macs since
/// 0.1.8; older ones leave it out.
struct Subscription: Decodable, Sendable, Hashable {
    /// "Claude Max", "Claude Pro", "API key".
    let plan: String
    let email: String?
    let org: String?
    /// Which account: Macs signed in to the same one show their limits together.
    var account: String { email ?? org ?? plan }
}

struct LimitWindow: Decodable, Sendable, Hashable, Identifiable {
    let name: String
    let used: Double
    let resetsAt: Double?
    var id: String { name }
}

/// The Mac's battery, as its menu bar shows it. Sent by Macs since 0.1.11 that have one.
struct Power: Decodable, Sendable, Hashable {
    /// 0 to 100.
    let percent: Int
    let charging: Bool
    /// On a charger, charging or not.
    let pluggedIn: Bool
}

/// Where a search found its words (protocol 5).
struct SearchHit: Decodable, Sendable, Hashable, Identifiable {
    let thread: String
    let seq: Int
    let snippet: String
    var id: String { "\(thread)#\(seq)" }
}

/// A sub-agent's run as its card shows it (protocol 4).
struct SubagentInfo: Codable, Sendable, Hashable {
    let description: String
    let status: String
    let agentType: String?
    var model: String? = nil
    let toolUses: Int?
    let tokens: Int?
    let durationMs: Int?
    let activity: String?
    let background: Bool?
}

struct SubagentStep: Decodable, Sendable, Hashable {
    let tool: String?
    let text: String
    let result: String?
    let isError: Bool?
}

struct SubagentRun: Decodable, Sendable {
    let info: SubagentInfo
    let prompt: String?
    let steps: [SubagentStep]
    let report: String?

    /// The run as held (its steps from `base`) with an answer asked `from_step` (protocol 16,
    /// `subagent_from`): the steps held before `first` kept, the rest the answer's; the answer
    /// whole when it starts where nothing's held to join it (or says nothing of where: an older
    /// Mac sends whole runs). Returns the run and where its steps start.
    static func merged(held: SubagentRun?, base: Int, answer: SubagentRun, first: Int?) -> (SubagentRun, base: Int) {
        guard let held, let first, first >= base, first <= base + held.steps.count else { return (answer, first ?? 0) }
        let steps = Array(held.steps.prefix(first - base)) + answer.steps
        return (SubagentRun(info: answer.info, prompt: answer.prompt ?? held.prompt, steps: steps, report: answer.report), base)
    }
}

/// A colour in a drawing: a role resolved in the phone's own light or dark, or the author's own.
struct Ink: Decodable, Sendable {
    let role: String?
    let rgba: [Double]?
    let alpha: Double
}

struct DrawnPath: Decodable, Sendable {
    let d: String
    let fill: Ink?
    let stroke: Ink?
    let width: Double?
    let dashed: Bool?
}

struct DrawnLabel: Decodable, Sendable {
    let lines: [String]
    let x: Double
    let y: Double
    let width: Double?
    let size: Double
    let lineHeight: Double
    let weight: Int
    let color: Ink
}

/// A Mermaid diagram as the Mac draws it (protocol 4).
struct Drawing: Decodable, Sendable {
    let width: Double
    let height: Double
    let kind: String
    let paths: [DrawnPath]
    let labels: [DrawnLabel]
}

enum ToApp: Sendable {
    /// `mac` (protocol 5): the Mac's lasting ID. `features` (protocol 16): what it does beyond
    /// its protocol number, each named.
    case hello(protocol: Int, server: String, data: String, mac: String?, hosts: [String], features: Set<String>)
    /// `hash` (`list_hash`): kept, and sent back in `subscribe_app` to skip the list next time.
    /// `settledMore` (`settled_later`): per project, settled threads left out (`settledThreads` asks).
    case threads(projects: [Project], threads: [ThreadInfo], hash: String?, settledMore: [String: Int] = [:])
    /// Feature `settled_later`: a project's settled threads, all of them (every project's: nil).
    case settledThreads(project: String?, threads: [ThreadInfo])
    /// `listHash`: the list's hash once this is applied (on the last change of a batch only).
    case threadUpserted(ThreadInfo, listHash: String?)
    case threadRemoved(String, listHash: String?)
    /// The list is as held (its hash matched); only what's working now is said.
    case threadsSame(hash: String, live: [ThreadLive])
    /// Feature `threads_live`: threads whose only change is what's working (and when saved).
    case threadsLive([ThreadLive])
    /// Feature `threads_delta`: the list held (its hash) brought up to date: threads added or
    /// changed, threads gone, what's working now (the rest idle), and the hash once applied.
    case threadsDelta(upserted: [ThreadInfo], removed: [String], live: [ThreadLive], hash: String)
    /// `savedRev` (`known_rev`): sent back as `known_rev` to get only what changed after it.
    case snapshot(thread: String, firstSeq: Int, count: Int, rows: [RowModel], savedRev: Int?)
    case rowsChanged(thread: String, count: Int, rows: [RowModel])
    /// Protocol 16 (`patches`): text added to a row that isn't as it is here; the thread is asked
    /// again from what's held.
    case rowsGap(thread: String)
    case pageRows(thread: String, rows: [RowModel])
    case live(thread: String, Live)
    /// An action carrying this id was taken, or why not; `thread`: the one it made.
    case done(id: String, error: String?, thread: String?)
    /// Protocol 3: the models and permission modes to choose from; 5: each project's slash commands.
    /// Protocol 11: other agents and their models.
    /// Protocol 15: `queueWhileWorking`, the Mac's setting: Send queues while Claude works.
    /// Protocol 17: `defaults`, what the Mac's new threads start with.
    /// `commandsHash` (`commands_later`): the commands left out, `commands` brings them.
    case options(models: [ModelOption], modes: [String], commands: [String: [SlashCommand]], agents: [AgentOption], queueWhileWorking: Bool, defaults: NewThreadDefaults, hash: String?, commandsHash: String?)
    /// `commands_later`: the slash commands asked for; `same`: those held still are.
    case commands([String: [SlashCommand]], hash: String, same: Bool)
    /// Protocol 5: usage limits; what a search found; a thread's files for `@`. Protocol 11:
    /// other agents' limits.
    case limits([LimitWindow], Subscription?, agents: [AgentLimits])
    /// The Mac's battery (0.1.11; Macs with one).
    case power(Power)
    case searchResults(query: String, hits: [SearchHit])
    case files(thread: String, query: String, files: [String])
    /// Protocol 3: a row's whole tool input and result.
    /// `text` (protocol 16): a thinking row's whole text.
    case toolResult(thread: String, seq: Int, input: String?, result: String?, text: String?)
    /// Protocol 4: a sub-agent's whole run; a row's picture (decoded, or why not); a diagram drawn.
    case subagent(thread: String, seq: Int, run: SubagentRun, firstStep: Int?)
    /// `data`: the picture's bytes as they came, for the disk cache.
    case media(thread: String, seq: Int, index: Int, image: UIImage?, data: Data?, error: String?)
    /// `frame`: the message as it came, for the disk cache.
    case diagram(key: String, drawing: Drawing?, error: String?, frame: Data?)
    case error(String)
    /// Protocol 5: a project's open PRs.
    case pulls(project: String, answer: PullsAnswer)
    /// Protocol 5: paired with the Mac (the connection carried a pairing code): its token.
    case paired(device: String, token: String)
    /// Protocol 6: a PR in full, or why it couldn't be read.
    case pull(url: String, detail: PullDetail?, error: String?)
    case pullFiles(url: String, files: [PullFile], error: String?)
    /// A file's diff, already split into lines.
    case pullPatch(url: String, path: String, lines: [DiffLine]?, error: String?)
    /// Protocol 7: the watched browser's tabs; a picture of its shown tab (decoded here).
    case browser(thread: String, state: BrowserState)
    case browserFrame(thread: String, tab: Int, seq: Int, image: UIImage?)
    case browserSummary(thread: String, summary: BrowserSummary)
    /// Protocol 8: a folder of the thread's folder; a page of a file; what changed since the
    /// last commit; one change's diff, split into lines.
    case dir(thread: String, path: String, entries: [DirEntry], error: String?)
    case file(thread: String, path: String, page: FilePage?, error: String?)
    case changes(thread: String, files: [PullFile], branch: String?, error: String?)
    case changePatch(thread: String, path: String, lines: [DiffLine]?, error: String?)
    /// Protocol 9: what the Mac's voice model heard in a recording sent with `transcribe`.
    case transcript(key: String, text: String?, error: String?)
    /// Protocol 12: automations on the Mac, plus global pause and hide-threads flags.
    case automations(pausedAll: Bool, hideThreads: Bool, automations: [AutomationInfo], hash: String?)
    /// Protocol 16 (`automation_changes`): what changed since the last `automations` (`apply`).
    case automationsChanged(pausedAll: Bool, hideThreads: Bool, upserted: [AutomationInfo], removed: [String], hash: String?)
    case unknown

    /// Changes what the phone keeps of this Mac between launches (`Store`'s cache).
    var changesCache: Bool {
        switch self {
        case .hello, .threads, .threadUpserted, .threadRemoved, .threadsSame, .options, .automations, .automationsChanged: true
        default: false
        }
    }

    private struct Tag: Decodable { let type: String }
    private struct Dir: Decodable { let thread: String; let path: String; let entries: [DirEntry]?; let error: String? }
    private struct File: Decodable { let thread: String; let path: String; let page: FilePage.Raw?; let error: String? }
    private struct Changes: Decodable { let thread: String; let files: [PullFile]?; let branch: String?; let error: String? }
    private struct ChangePatch: Decodable { let thread: String; let path: String; let patch: String?; let error: String? }
    private struct Transcript: Decodable { let key: String; let text: String?; let error: String? }
    private struct AutomationsMessage: Decodable { let pausedAll: Bool; let hideThreads: Bool; let automations: [AutomationInfo]; let hash: String? }
    private struct AutomationsChanged: Decodable { let pausedAll: Bool; let hideThreads: Bool; let upserted: [AutomationInfo]?; let removed: [String]?; let hash: String? }
    private struct Pulls: Decodable { let project: String; let pulls: [PullInfo]; let errors: [String]?; let accounts: [String]? }
    private struct Paired: Decodable { let device: String; let token: String }
    private struct Pull: Decodable { let url: String; let pull: PullDetail?; let error: String? }
    private struct PullFiles: Decodable { let url: String; let files: [PullFile]?; let error: String? }
    private struct PullPatch: Decodable { let url: String; let path: String; let patch: String?; let error: String? }
    private struct Browser: Decodable { let thread: String; let state: BrowserState }
    private struct Summary: Decodable { let thread: String; let summary: BrowserSummary }
    private struct Frame: Decodable { let thread: String; let tab: Int; let seq: Int; let data: String }
    private struct Hello: Decodable { let `protocol`: Int?; let server: String; let data: String; let mac: String?; let hosts: [String]?; let features: [String]? }
    private struct LiveMessage: Decodable { let thread: String; let live: Live }
    private struct Done: Decodable { let id: String; let error: String?; let thread: String? }
    private struct Options: Decodable {
        let models: [ModelOption]; let modes: [String]; let commands: [String: [SlashCommand]]?; let agents: [AgentOption]?; let queueWhileWorking: Bool?; let defaults: NewThreadDefaults?; let hash: String?
        /// `commands_table`: each command once, and each project's as places in it.
        let commandTable: [SlashCommand]?; let projectCommands: [String: [Int]]?; let commandsHash: String?
        var allCommands: [String: [SlashCommand]] {
            guard let table = commandTable, let projects = projectCommands else { return commands ?? [:] }
            return projects.mapValues { ids in ids.compactMap { table.indices.contains($0) ? table[$0] : nil } }
        }
    }
    private struct CommandsMessage: Decodable {
        let hash: String; let same: Bool?
        let commandTable: [SlashCommand]; let projectCommands: [String: [Int]]
        enum CodingKeys: CodingKey { case hash, same, commandTable, projectCommands }
        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            hash = try c.decode(String.self, forKey: .hash)
            same = try c.decodeIfPresent(Bool.self, forKey: .same)
            commandTable = try c.decodeIfPresent([SlashCommand].self, forKey: .commandTable) ?? []
            projectCommands = try c.decodeIfPresent([String: [Int]].self, forKey: .projectCommands) ?? [:]
        }
    }
    private struct Limits: Decodable { let windows: [LimitWindow]; let subscription: Subscription?; let agents: [AgentLimits]? }
    private struct PowerMessage: Decodable { let power: Power }
    private struct Found: Decodable { let query: String; let hits: [SearchHit] }
    private struct Files: Decodable { let thread: String; let query: String; let files: [String] }
    private struct Whole: Decodable { let thread: String; let seq: Int; let input: String?; let result: String?; let text: String? }
    private struct Sub: Decodable { let thread: String; let seq: Int; let run: SubagentRun; let firstStep: Int? }
    private struct Picture: Decodable { let thread: String; let seq: Int; let index: Int; let data: String?; let error: String? }
    private struct Diagram: Decodable { let key: String; let drawing: Drawing?; let error: String? }
    private struct Threads: Decodable { let projects: [Project]; let threads: [ThreadInfo]; let hash: String?; let settledMore: [String: Int]? }
    private struct Settled: Decodable { let project: String?; let threads: [ThreadInfo] }
    private struct Upserted: Decodable { let thread: ThreadInfo; let listHash: String? }
    private struct Removed: Decodable { let id: String; let listHash: String? }
    private struct Same: Decodable { let hash: String; let live: [ThreadLive] }
    private struct LiveList: Decodable { let live: [ThreadLive] }
    private struct Delta: Decodable { let upserted: [ThreadInfo]?; let removed: [String]?; let live: [ThreadLive]; let hash: String }
    private struct Snapshot: Decodable { let thread: String; let firstSeq: Int; let count: Int; let rows: [Row]; let savedRev: Int? }
    private struct Changed: Decodable { let thread: String; let count: Int; let rows: [Row] }
    private struct Page: Decodable { let thread: String; let rows: [Row] }
    private struct Failure: Decodable { let message: String }

    /// A picture scaled down to at most 1600 points on its longer side, decoded now.
    static func fitted(_ image: UIImage) -> UIImage {
        let longest = max(image.size.width, image.size.height)
        guard longest > 1600 else { return image.preparingForDisplay() ?? image }
        let scale = 1600 / longest
        return image.preparingThumbnail(of: CGSize(width: image.size.width * scale, height: image.size.height * scale)) ?? image
    }

    /// Decodes a frame and prepares its rows for drawing (markdown parsed): call it off the main thread.
    static func decode(_ data: Data) -> ToApp {
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        do {
            switch try d.decode(Tag.self, from: data).type {
            case "hello":
                let m = try d.decode(Hello.self, from: data)
                return .hello(protocol: m.protocol ?? 1, server: m.server, data: m.data, mac: m.mac, hosts: m.hosts ?? [], features: Set(m.features ?? []))
            case "threads":
                let m = try d.decode(Threads.self, from: data)
                return .threads(projects: m.projects, threads: m.threads, hash: m.hash, settledMore: m.settledMore ?? [:])
            case "settled_threads":
                let m = try d.decode(Settled.self, from: data)
                return .settledThreads(project: m.project, threads: m.threads)
            case "thread_upserted":
                let m = try d.decode(Upserted.self, from: data)
                return .threadUpserted(m.thread, listHash: m.listHash)
            case "thread_removed":
                let m = try d.decode(Removed.self, from: data)
                return .threadRemoved(m.id, listHash: m.listHash)
            case "threads_same":
                let m = try d.decode(Same.self, from: data)
                return .threadsSame(hash: m.hash, live: m.live)
            case "threads_live":
                return .threadsLive(try d.decode(LiveList.self, from: data).live)
            case "threads_delta":
                let m = try d.decode(Delta.self, from: data)
                return .threadsDelta(upserted: m.upserted ?? [], removed: m.removed ?? [], live: m.live, hash: m.hash)
            case "snapshot":
                let m = try d.decode(Snapshot.self, from: data)
                return .snapshot(thread: m.thread, firstSeq: m.firstSeq, count: m.count, rows: m.rows.map(RowModel.init), savedRev: m.savedRev)
            case "rows_changed":
                let m = try d.decode(Changed.self, from: data)
                return .rowsChanged(thread: m.thread, count: m.count, rows: m.rows.map(RowModel.init))
            case "page_rows":
                let m = try d.decode(Page.self, from: data)
                return .pageRows(thread: m.thread, rows: m.rows.map(RowModel.init))
            case "live":
                let m = try d.decode(LiveMessage.self, from: data)
                return .live(thread: m.thread, m.live)
            case "done":
                let m = try d.decode(Done.self, from: data)
                return .done(id: m.id, error: m.error, thread: m.thread)
            case "options":
                let m = try d.decode(Options.self, from: data)
                return .options(models: m.models, modes: m.modes, commands: m.allCommands, agents: m.agents ?? [], queueWhileWorking: m.queueWhileWorking ?? false, defaults: m.defaults ?? NewThreadDefaults(), hash: m.hash, commandsHash: m.commandsHash)
            case "commands":
                let m = try d.decode(CommandsMessage.self, from: data)
                return .commands(m.same == true ? [:] : m.projectCommands.mapValues { ids in ids.compactMap { m.commandTable.indices.contains($0) ? m.commandTable[$0] : nil } }, hash: m.hash, same: m.same == true)
            case "limits":
                let m = try d.decode(Limits.self, from: data)
                return .limits(m.windows, m.subscription, agents: m.agents ?? [])
            case "power": return .power(try d.decode(PowerMessage.self, from: data).power)
            case "search_results":
                let m = try d.decode(Found.self, from: data)
                return .searchResults(query: m.query, hits: m.hits)
            case "files":
                let m = try d.decode(Files.self, from: data)
                return .files(thread: m.thread, query: m.query, files: m.files)
            case "tool_result":
                let m = try d.decode(Whole.self, from: data)
                return .toolResult(thread: m.thread, seq: m.seq, input: m.input, result: m.result, text: m.text)
            case "subagent":
                let m = try d.decode(Sub.self, from: data)
                return .subagent(thread: m.thread, seq: m.seq, run: m.run, firstStep: m.firstStep)
            case "media":
                let m = try d.decode(Picture.self, from: data)
                // Decoded here, off the main thread, at most 1600 points on its longer side.
                let bytes = m.data.flatMap { Data(base64Encoded: $0) }
                let image = bytes.flatMap(UIImage.init(data:)).map(ToApp.fitted)
                return .media(thread: m.thread, seq: m.seq, index: m.index, image: image, data: image == nil ? nil : bytes, error: image == nil ? (m.error ?? "The picture couldn't be read.") : nil)
            case "diagram":
                let m = try d.decode(Diagram.self, from: data)
                return .diagram(key: m.key, drawing: m.drawing, error: m.error, frame: m.drawing == nil ? nil : data)
            case "error": return .error(try d.decode(Failure.self, from: data).message)
            case "pulls":
                let m = try d.decode(Pulls.self, from: data)
                return .pulls(project: m.project, answer: PullsAnswer(pulls: m.pulls, errors: m.errors ?? [], accounts: m.accounts ?? []))
            case "pull":
                let m = try d.decode(Pull.self, from: data)
                return .pull(url: m.url, detail: m.pull, error: m.error)
            case "pull_files":
                let m = try d.decode(PullFiles.self, from: data)
                return .pullFiles(url: m.url, files: m.files ?? [], error: m.error)
            case "pull_patch":
                let m = try d.decode(PullPatch.self, from: data)
                return .pullPatch(url: m.url, path: m.path, lines: m.patch.map(DiffLine.parse), error: m.error)
            case "browser":
                let m = try d.decode(Browser.self, from: data)
                return .browser(thread: m.thread, state: m.state)
            case "browser_summary":
                let m = try d.decode(Summary.self, from: data)
                return .browserSummary(thread: m.thread, summary: m.summary)
            case "browser_frame":
                let m = try d.decode(Frame.self, from: data)
                // Decoded here, off the main thread, ready to draw.
                let image = Data(base64Encoded: m.data).flatMap(UIImage.init(data:)).map { $0.preparingForDisplay() ?? $0 }
                return .browserFrame(thread: m.thread, tab: m.tab, seq: m.seq, image: image)
            case "dir":
                let m = try d.decode(Dir.self, from: data)
                return .dir(thread: m.thread, path: m.path, entries: m.entries ?? [], error: m.error)
            case "file":
                let m = try d.decode(File.self, from: data)
                return .file(thread: m.thread, path: m.path, page: m.page.map(FilePage.init), error: m.error)
            case "changes":
                let m = try d.decode(Changes.self, from: data)
                return .changes(thread: m.thread, files: m.files ?? [], branch: m.branch, error: m.error)
            case "change_patch":
                let m = try d.decode(ChangePatch.self, from: data)
                return .changePatch(thread: m.thread, path: m.path, lines: m.patch.map(DiffLine.parse), error: m.error)
            case "transcript":
                let m = try d.decode(Transcript.self, from: data)
                return .transcript(key: m.key, text: m.text, error: m.error)
            case "paired":
                let m = try d.decode(Paired.self, from: data)
                return .paired(device: m.device, token: m.token)
            case "automations":
                let m = try d.decode(AutomationsMessage.self, from: data)
                return .automations(pausedAll: m.pausedAll, hideThreads: m.hideThreads, automations: m.automations, hash: m.hash)
            case "automations_changed":
                let m = try d.decode(AutomationsChanged.self, from: data)
                return .automationsChanged(pausedAll: m.pausedAll, hideThreads: m.hideThreads, upserted: m.upserted ?? [], removed: m.removed ?? [], hash: m.hash)
            default: return .unknown
            }
        } catch {
            return .error("couldn't read a message: \(error)")
        }
    }
}

/// A frame as the receive loop reads it, off the main thread: a message of rows read in one pass
/// and kept as rows, their Markdown not parsed yet, so copies of a row that came close together
/// are parsed once (`coalesced`); any other message decoded whole.
enum Incoming: Sendable {
    enum Rows: Sendable, Equatable { case snapshot, changed, page }
    case rows(Rows, thread: String, firstSeq: Int, count: Int, savedRev: Int?, rows: [Row])
    /// Text added to rows (`rows_patched`): made whole rows by `PatchShadow` before anything else.
    case patches(thread: String, count: Int, patches: [RowPatch])
    case message(ToApp)

    private struct Frame: Decodable {
        let type: String
        let thread: String?
        let firstSeq: Int?
        let count: Int?
        let savedRev: Int?
        let rows: [Row]?
        let patches: [RowPatch]?
    }

    static func decode(_ data: Data) -> Incoming {
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        let f = try? d.decode(Frame.self, from: data)
        if let f, f.type == "rows_patched", let thread = f.thread, let patches = f.patches {
            return .patches(thread: thread, count: f.count ?? 0, patches: patches)
        }
        if let f, let rows = f.rows, let thread = f.thread {
            switch f.type {
            case "snapshot": return .rows(.snapshot, thread: thread, firstSeq: f.firstSeq ?? 0, count: f.count ?? 0, savedRev: f.savedRev, rows: rows)
            case "rows_changed": return .rows(.changed, thread: thread, firstSeq: 0, count: f.count ?? 0, savedRev: nil, rows: rows)
            case "page_rows": return .rows(.page, thread: thread, firstSeq: 0, count: 0, savedRev: nil, rows: rows)
            default: break
            }
        }
        return .message(ToApp.decode(data))
    }

    /// The message, its rows made ready to draw (Markdown parsed): off the main thread.
    var message: ToApp {
        switch self {
        case .message(let m): m
        case .rows(.snapshot, let thread, let firstSeq, let count, let savedRev, let rows):
            .snapshot(thread: thread, firstSeq: firstSeq, count: count, rows: rows.map(RowModel.init), savedRev: savedRev)
        case .rows(.changed, let thread, _, let count, _, let rows): .rowsChanged(thread: thread, count: count, rows: rows.map(RowModel.init))
        case .rows(.page, let thread, _, _, _, let rows): .pageRows(thread: thread, rows: rows.map(RowModel.init))
        // Made whole rows by `PatchShadow` before this; one left over is a gap.
        case .patches(let thread, _, _): .rowsGap(thread: thread)
        }
    }

    /// Changes to a thread's rows one after another (nothing else of that thread between them)
    /// joined into one, each row's newest copy (`rev`) kept: a growing reply that came ten times
    /// is parsed once. `key` says which may join (the socket they came on).
    static func coalesced<Key: Hashable>(_ items: [(Incoming, Key)]) -> [(Incoming, Key)] {
        var out: [(Incoming, Key)] = []
        var open: [String: Int] = [:]
        for (item, key) in items {
            guard case .rows(let kind, let thread, _, let count, _, let rows) = item else {
                out.append((item, key))
                continue
            }
            let at = "\(key)\u{0}\(thread)"
            if kind == .changed, let i = open[at], case .rows(.changed, _, _, let held, _, let heldRows) = out[i].0 {
                var bySeq = Dictionary(heldRows.map { ($0.seq, $0) }, uniquingKeysWith: { $0.rev >= $1.rev ? $0 : $1 })
                for r in rows where (bySeq[r.seq]?.rev ?? Int.min) <= r.rev { bySeq[r.seq] = r }
                out[i].0 = .rows(.changed, thread: thread, firstSeq: 0, count: max(held, count), savedRev: nil, rows: bySeq.values.sorted { $0.seq < $1.seq })
                continue
            }
            out.append((item, key))
            if kind == .changed { open[at] = out.count - 1 } else { open[at] = nil }
        }
        return out
    }
}

/// The replies as the receive loop last had them, per socket, so text added to one
/// (`rows_patched`) becomes the whole row there, off the main thread: its Markdown is then made
/// once per batch, as for any changed row. A patch that doesn't follow on from the copy held (a
/// copy missed) is left for the thread to be asked again (`rowsGap`).
struct PatchShadow {
    private var rows: [String: Row] = [:]
    private var order: [String] = []
    static let kept = 400

    private static func key<Key: Hashable>(_ socket: Key, _ thread: String, _ seq: Int) -> String { "\(socket)\u{0}\(thread)\u{0}\(seq)" }

    mutating func apply<Key: Hashable>(_ items: [(Incoming, Key)]) -> [(Incoming, Key)] {
        items.map { item, socket in
            switch item {
            case .rows(_, let thread, _, _, _, let list):
                for r in list where r.kind == "assistant" { keep(Self.key(socket, thread, r.seq), r) }
                return (item, socket)
            case .patches(let thread, let count, let patches):
                var made: [Row] = []
                for p in patches {
                    let key = Self.key(socket, thread, p.seq)
                    guard let held = rows[key], held.text.utf8.count == p.at else { return (.patches(thread: thread, count: count, patches: []), socket) }
                    let whole = held.appending(p.text, rev: p.rev)
                    keep(key, whole)
                    made.append(whole)
                }
                return (.rows(.changed, thread: thread, firstSeq: 0, count: count, savedRev: nil, rows: made), socket)
            case .message:
                return (item, socket)
            }
        }
    }

    private mutating func keep(_ key: String, _ row: Row) {
        if rows.updateValue(row, forKey: key) == nil {
            order.append(key)
            if order.count > Self.kept { rows[order.removeFirst()] = nil }
        }
    }
}

/// What goes with a message: a picture (JPEG or PNG bytes, `name` nil), or, where the Mac takes
/// `uploads`, any other file as picked, whole, under its name. Base64 on the wire.
struct OutgoingAttachment: Sendable, Hashable {
    let mediaType: String
    let data: Data
    /// A file's name; nil for a picture Claude sees inline.
    var name: String? = nil

    var isPicture: Bool { name == nil }

    /// `images` and `uploads` as `send` and `new_thread` carry them.
    static func wire(_ all: [OutgoingAttachment]) -> [String: Any] {
        let pictures = all.filter(\.isPicture).map { ["media_type": $0.mediaType, "data": $0.data.base64EncodedString()] }
        let files = all.compactMap { a in a.name.map { ["name": $0, "data": a.data.base64EncodedString()] } }
        return ["images": pictures].merging(files.isEmpty ? [:] : ["uploads": files]) { $1 }
    }
}

enum FromApp {
    case watchBrowser(thread: String, width: Int)
    case unwatchBrowser
    case browserAck(seq: Int)
    case browserInput(id: String, thread: String, input: BrowserInput)
    /// Protocol 16 (`list_hash`): the hashes of what's held, each skipped when it matches.
    /// `compactCommands` (`commands_table`): options with each slash command once.
    /// `automationChanges` (`automation_changes`): automations, after the first whole, as what changed.
    case subscribeApp(threadsHash: String? = nil, optionsHash: String? = nil, automationsHash: String? = nil, compactCommands: Bool = false, automationChanges: Bool = false, threadsLive: Bool = false, lean: Bool = false, threadsDelta: Bool = false, settledLater: Bool = false, commandsLater: Bool = false)
    /// Feature `settled_later`: a project's settled threads the list left out (every project's: nil).
    case settledThreads(project: String?)
    /// `commands_later`: the slash commands; `hash`: those held.
    case commands(hash: String?)
    /// `knownRev` (`known_rev`): the `saved_rev` of the snapshot the held rows came from.
    /// `slim` (`slim`): rows cut for the transcript; `patches` (`patches`): a growing reply as the
    /// text added.
    case subscribeThread(String, limit: Int, known: Int? = nil, knownRev: Int? = nil, slim: Bool = false, patches: Bool = false, lean: Bool = false)
    case unsubscribeThread
    /// Protocol 5: only this one (a side chat closed).
    case unsubscribe(String)
    case page(String, beforeSeq: Int, limit: Int, slim: Bool = false, lean: Bool = false)
    // Protocol 2's actions; each carries an id its `done` answers.
    /// `timing` (protocol 15): `steer` or `queue` while Claude works; nil follows the Mac's setting.
    case send(id: String, thread: String, text: String, now: Bool, images: [OutgoingAttachment] = [], timing: String? = nil)
    case stop(id: String, thread: String)
    /// Protocol 14.
    case stopLoop(id: String, thread: String)
    case respond(id: String, thread: String, requestID: String, allow: Bool)
    case withdraw(id: String, thread: String, message: String)
    case sendNow(id: String, thread: String, message: String)
    // Protocol 3.
    case answer(id: String, thread: String, requestID: String, answers: [String: String])
    case skipQuestion(id: String, thread: String, requestID: String)
    case approvePlan(id: String, thread: String, requestID: String, mode: String, feedback: String?)
    case keepPlanning(id: String, thread: String, requestID: String, feedback: String?)
    case answerQuestion(id: String, thread: String, requestID: String, accept: Bool)
    /// Protocol 11: `agent` (nil: Claude) and pictures with the first message.
    case newThread(id: String, project: String, text: String?, model: String? = nil, effort: String? = nil, mode: String? = nil, agent: String? = nil, images: [OutgoingAttachment] = [])
    case setModel(id: String, thread: String, model: String?)
    case setEffort(id: String, thread: String, effort: String?)
    case setMode(id: String, thread: String, mode: String)
    case rename(id: String, thread: String, title: String)
    case pin(id: String, thread: String, on: Bool)
    case settle(id: String, thread: String, on: Bool)
    case delete(id: String, thread: String)
    case toolResult(thread: String, seq: Int)
    // Protocol 4.
    /// `fromStep` (`subagent_from`): only the steps from this one on.
    case subagent(thread: String, seq: Int, fromStep: Int? = nil)
    /// `width` (`media_width`): the most pixels wide it's shown; a wider picture comes scaled.
    case media(thread: String, seq: Int, index: Int, width: Int? = nil)
    case diagram(key: String, source: String)
    // Protocol 5.
    case search(query: String)
    case files(thread: String, query: String)
    case askAside(id: String, thread: String, text: String)
    case pulls(project: String, fresh: Bool)
    case pull(url: String)
    case pullFiles(url: String)
    case pullPatch(url: String, path: String)
    case mergePull(id: String, url: String, method: String, auto: Bool)
    // Protocol 8.
    case listDir(thread: String, path: String)
    case readFile(thread: String, path: String, from: Int, count: Int, known: Double?)
    case changes(thread: String)
    case changePatch(thread: String, path: String)
    // Protocol 9: a recording (16 kHz mono 16-bit samples) for the Mac's voice model.
    case transcribe(key: String, thread: String?, audio: Data)
    // Protocol 12: automations.
    case runAutomation(id: String, automationID: String, data: String? = nil)
    case toggleAutomation(id: String, automationID: String, enabled: Bool)
    case pauseAllAutomations(id: String, paused: Bool)
    case setHideAutomationThreads(id: String, hide: Bool)
    case saveAutomation(id: String, draft: AutomationDraft)
    case deleteAutomation(id: String, automationID: String)

    var actionID: String? {
        switch self {
        case .send(let id, _, _, _, _, _), .stop(let id, _), .stopLoop(let id, _), .respond(let id, _, _, _), .withdraw(let id, _, _), .sendNow(let id, _, _),
             .answer(let id, _, _, _), .skipQuestion(let id, _, _), .approvePlan(let id, _, _, _, _), .keepPlanning(let id, _, _, _),
             .answerQuestion(let id, _, _, _), .newThread(let id, _, _, _, _, _, _, _), .setModel(let id, _, _), .setEffort(let id, _, _),
             .setMode(let id, _, _), .rename(let id, _, _), .pin(let id, _, _), .settle(let id, _, _), .delete(let id, _), .askAside(let id, _, _), .mergePull(let id, _, _, _), .browserInput(let id, _, _),
             .runAutomation(let id, _, _), .toggleAutomation(let id, _, _), .pauseAllAutomations(let id, _), .setHideAutomationThreads(let id, _), .saveAutomation(let id, _), .deleteAutomation(let id, _): id
        default: nil
        }
    }

    /// For logs.
    var name: String {
        switch self {
        case .send(_, _, let text, let now, let images, let timing): (now ? "send now \(text.prefix(40))" : "send \(timing.map { "(\($0)) " } ?? "")\(text.prefix(40))") + (images.isEmpty ? "" : " +\(images.count) attachments")
        case .stop: "stop"
        case .stopLoop: "stop loop"
        case .respond(_, _, _, let allow): allow ? "allow" : "deny"
        case .withdraw: "withdraw"
        case .sendNow: "send queued now"
        case .answer(_, _, _, let answers): "answer \(answers.values.sorted().joined(separator: "; "))"
        case .skipQuestion: "skip question"
        case .approvePlan(_, _, _, let mode, _): "approve plan \(mode)"
        case .keepPlanning: "keep planning"
        case .answerQuestion(_, _, _, let accept): accept ? "accept question" : "decline question"
        case .newThread: "new thread"
        case .setModel(_, _, let m): "model \(m ?? "default")"
        case .setEffort(_, _, let e): "effort \(e ?? "default")"
        case .setMode(_, _, let m): "mode \(m)"
        case .rename(_, _, let t): "rename \(t)"
        case .pin(_, _, let on): on ? "pin" : "unpin"
        case .settle(_, _, let on): on ? "settle" : "unsettle"
        case .delete: "delete"
        case .askAside(_, _, let text): "ask aside \(text.prefix(40))"
        case .mergePull(_, let url, let method, let auto): "merge \(url) \(method)\(auto ? " auto" : "")"
        case .browserInput(_, _, let input): "browser \(input)"
        case .runAutomation(_, let autoID, _): "run automation \(autoID.prefix(8))"
        case .toggleAutomation(_, let autoID, let on): "\(on ? "enable" : "pause") automation \(autoID.prefix(8))"
        case .pauseAllAutomations(_, let paused): paused ? "pause all automations" : "resume all automations"
        case .setHideAutomationThreads(_, let hide): hide ? "hide automation threads" : "show automation threads"
        case .saveAutomation(_, let draft): "save automation \(draft.name)"
        case .deleteAutomation(_, let autoID): "delete automation \(autoID.prefix(8))"
        default: "\(self)"
        }
    }

    var json: String {
        let object: [String: Any] = switch self {
        case .subscribeApp(let threads, let options, let automations, let compact, let changes, let live, let lean, let delta, let later, let commandsLater):
            (["type": "subscribe_app", "threads_hash": threads, "options_hash": options, "automations_hash": automations].compactMapValues { $0 } as [String: Any])
                .merging(compact ? ["compact_commands": true] : [:]) { $1 }.merging(changes ? ["automation_changes": true] : [:]) { $1 }
                .merging(live ? ["threads_live": true] : [:]) { $1 }.merging(lean ? ["lean": true] : [:]) { $1 }
                .merging(delta ? ["threads_delta": true] : [:]) { $1 }.merging(later ? ["settled_later": true] : [:]) { $1 }
                .merging(commandsLater ? ["commands_later": true] : [:]) { $1 }
        case .commands(let hash):
            (["type": "commands", "hash": hash].compactMapValues { $0 } as [String: Any])
        case .settledThreads(let project):
            ["type": "settled_threads", "project": project.map { $0 as Any } ?? NSNull()]
        case .subscribeThread(let t, let limit, let known, let knownRev, let slim, let patches, let lean):
            ["type": "subscribe_thread", "thread": t, "limit": limit, "known": known.map { $0 as Any } ?? NSNull()]
                .merging(knownRev.map { ["known_rev": $0 as Any] } ?? [:]) { $1 }.merging(slim ? ["slim": true] : [:]) { $1 }
                .merging(patches ? ["patches": true] : [:]) { $1 }.merging(lean ? ["lean": true] : [:]) { $1 }
        case .unsubscribeThread: ["type": "unsubscribe_thread"]
        case .unsubscribe(let t): ["type": "unsubscribe_thread", "thread": t]
        case .page(let t, let before, let limit, let slim, let lean): ["type": "page", "thread": t, "before_seq": before, "limit": limit].merging(slim ? ["slim": true] : [:]) { $1 }.merging(lean ? ["lean": true] : [:]) { $1 }
        case .send(let id, let t, let text, let now, let images, let timing):
            (["type": "send", "id": id, "thread": t, "text": text, "now": now, "timing": timing.map { $0 as Any } ?? NSNull()] as [String: Any])
                .merging(OutgoingAttachment.wire(images)) { $1 }
        case .stop(let id, let t): ["type": "stop", "id": id, "thread": t]
        case .stopLoop(let id, let t): ["type": "stop_loop", "id": id, "thread": t]
        case .respond(let id, let t, let request, let allow): ["type": "respond", "id": id, "thread": t, "request_id": request, "allow": allow]
        case .withdraw(let id, let t, let message): ["type": "withdraw", "id": id, "thread": t, "message": message]
        case .sendNow(let id, let t, let message): ["type": "send_now", "id": id, "thread": t, "message": message]
        case .answer(let id, let t, let request, let answers): ["type": "answer", "id": id, "thread": t, "request_id": request, "answers": answers]
        case .skipQuestion(let id, let t, let request): ["type": "skip_question", "id": id, "thread": t, "request_id": request]
        case .approvePlan(let id, let t, let request, let mode, let feedback):
            ["type": "approve_plan", "id": id, "thread": t, "request_id": request, "mode": mode, "feedback": feedback ?? ""]
        case .keepPlanning(let id, let t, let request, let feedback): ["type": "keep_planning", "id": id, "thread": t, "request_id": request, "feedback": feedback ?? ""]
        case .answerQuestion(let id, let t, let request, let accept): ["type": "answer_question", "id": id, "thread": t, "request_id": request, "accept": accept]
        case .newThread(let id, let project, let text, let model, let effort, let mode, let agent, let images):
            ["type": "new_thread", "id": id, "project": project, "text": text ?? "", "model": model.map { $0 as Any } ?? NSNull(),
             "effort": effort.map { $0 as Any } ?? NSNull(), "mode": mode.map { $0 as Any } ?? NSNull(),
             "agent": agent.map { $0 as Any } ?? NSNull()].merging(OutgoingAttachment.wire(images)) { $1 }
        case .setModel(let id, let t, let model): ["type": "set_model", "id": id, "thread": t, "model": model.map { $0 as Any } ?? NSNull()]
        case .setEffort(let id, let t, let effort): ["type": "set_effort", "id": id, "thread": t, "effort": effort.map { $0 as Any } ?? NSNull()]
        case .setMode(let id, let t, let mode): ["type": "set_mode", "id": id, "thread": t, "mode": mode]
        case .rename(let id, let t, let title): ["type": "rename", "id": id, "thread": t, "title": title]
        case .pin(let id, let t, let on): ["type": "pin", "id": id, "thread": t, "on": on]
        case .settle(let id, let t, let on): ["type": "settle", "id": id, "thread": t, "on": on]
        case .delete(let id, let t): ["type": "delete", "id": id, "thread": t]
        case .toolResult(let t, let seq): ["type": "tool_result", "thread": t, "seq": seq]
        case .subagent(let t, let seq, let from): ["type": "subagent", "thread": t, "seq": seq].merging(from.map { ["from_step": $0 as Any] } ?? [:]) { $1 }
        case .media(let t, let seq, let index, let width): ["type": "media", "thread": t, "seq": seq, "index": index].merging(width.map { ["width": $0 as Any] } ?? [:]) { $1 }
        case .diagram(let key, let source): ["type": "diagram", "key": key, "source": source]
        case .search(let query): ["type": "search", "query": query]
        case .files(let t, let query): ["type": "files", "thread": t, "query": query]
        case .askAside(let id, let t, let text): ["type": "ask_aside", "id": id, "thread": t, "text": text]
        case .pulls(let project, let fresh): ["type": "pulls", "project": project, "fresh": fresh]
        case .pull(let url): ["type": "pull", "url": url]
        case .pullFiles(let url): ["type": "pull_files", "url": url]
        case .pullPatch(let url, let path): ["type": "pull_patch", "url": url, "path": path]
        case .mergePull(let id, let url, let method, let auto): ["type": "merge_pull", "id": id, "url": url, "method": method, "auto": auto]
        case .listDir(let t, let path): ["type": "list_dir", "thread": t, "path": path]
        case .readFile(let t, let path, let from, let count, let known):
            ["type": "read_file", "thread": t, "path": path, "from": from, "count": count, "known": known.map { $0 as Any } ?? NSNull()]
        case .changes(let t): ["type": "changes", "thread": t]
        case .changePatch(let t, let path): ["type": "change_patch", "thread": t, "path": path]
        case .transcribe(let key, let t, let audio): ["type": "transcribe", "key": key, "thread": t.map { $0 as Any } ?? NSNull(), "audio": audio.base64EncodedString()]
        case .watchBrowser(let t, let width): ["type": "watch_browser", "thread": t, "width": width]
        case .unwatchBrowser: ["type": "unwatch_browser"]
        case .browserAck(let seq): ["type": "browser_ack", "seq": seq]
        case .browserInput(let id, let t, let input): ["type": "browser_input", "id": id, "thread": t, "input": input.object]
        case .runAutomation(let id, let automationID, let data):
            ["type": "run_automation", "id": id, "automation_id": automationID, "data": data.map { $0 as Any } ?? NSNull()]
        case .toggleAutomation(let id, let automationID, let enabled):
            ["type": "toggle_automation", "id": id, "automation_id": automationID, "enabled": enabled]
        case .pauseAllAutomations(let id, let paused):
            ["type": "pause_all_automations", "id": id, "paused": paused]
        case .setHideAutomationThreads(let id, let hide):
            ["type": "set_hide_automation_threads", "id": id, "hide": hide]
        case .saveAutomation(let id, let draft):
            ["type": "save_automation", "id": id, "draft": draft.object]
        case .deleteAutomation(let id, let automationID):
            ["type": "delete_automation", "id": id, "automation_id": automationID]
        }
        let data = try! JSONSerialization.data(withJSONObject: object)
        return String(decoding: data, as: UTF8.self)
    }
}
