// What the phone knows about the Mac: projects, threads, and the open thread's rows. State
// lives here; views draw it.

import Foundation
import Observation
import UIKit

@Observable @MainActor
final class Store: Identifiable {
    /// One Mac: the phone holds a Store for each it knows (`Fleet`), all connected; only the one
    /// shown watches a thread.
    nonisolated let id = UUID()
    var state: Connection.State = .connecting
    var serverName: String?
    /// The name you gave this Mac on the phone (Macs → Rename), over the one it tells: two
    /// accounts on one Mac both call it the same.
    var nickname: String?
    var projects: [Project] = []
    private(set) var threads: [String: ThreadInfo] = [:]
    /// Thread IDs in the order the Mac lists them.
    private var order: [String] = []
    /// The navigation stack: thread IDs.
    var path: [String] = [] {
        didSet {
            if let open = path.last, let project = threads[open]?.projectId { usedProject(project) }
            // Left from a PR's page or the browser over it (back to the list at once): the thread closes too.
            if let t = transcript, !path.contains(t.threadID) { openPull = nil; openBrowser = nil; close(t) }
        }
    }
    /// A thread opened from anywhere: over the thread list (the fleet turns to Threads).
    func show(_ thread: String) {
        onShow?()
        path = [thread]
    }
    @ObservationIgnored var onShow: (() -> Void)?
    /// The Mac the phone shows (the fleet says).
    @ObservationIgnored var shown = false {
        // A Mac not on screen tries again less often.
        didSet { connection.backoffCap = shown ? 8 : 60 }
    }
    /// The Mac said who it is (its name is kept with its address).
    @ObservationIgnored var onHello: (() -> Void)?
    /// The Mac's lasting ID (from its pairing link, then each `hello`): how the phone knows a Mac
    /// it paired with before, at whatever address.
    var macID: String?
    /// The Mac paired this phone: its token, kept in place of the pairing code.
    @ObservationIgnored var onPaired: ((String) -> Void)?
    /// Connecting with a pairing code (it works once): a refusal means it's used or out of date.
    var pairing = false
    /// Why pairing didn't work, shown on its row.
    var pairingFailed: String?

    /// Where it connects, for showing: host and port, never its token or pairing code; the
    /// address it reached the Mac at once connected.
    var shownAddress: String {
        guard let url = URL(string: serverAddress), let host = route ?? url.host() else { return serverAddress }
        return url.port.map { "\(host):\($0)" } ?? host
    }

    /// Every address the Mac may be reached at (its pairing link, then each `hello`), tried at
    /// once on every connect.
    var hosts: [String] = [] {
        didSet { connection.hosts = hosts }
    }
    /// The address the open connection reached the Mac at.
    var route: String?
    /// Reached over Tailscale (its MagicDNS name, or 100.64.0.0/10) rather than the local network.
    var viaTailscale: Bool {
        if route?.lowercased().hasSuffix(".ts.net") == true { return true }
        guard let parts = route?.split(separator: ".").compactMap({ Int($0) }), parts.count == 4 else { return route?.lowercased().hasPrefix("fd7a:115c:a1e0") ?? false }
        return parts[0] == 100 && (64..<128).contains(parts[1])
    }

    /// What the Mac is called here: the name you gave it, else its name once heard, else its
    /// address's host.
    var displayName: String {
        nickname ?? serverName ?? URL(string: serverAddress)?.host() ?? serverAddress
    }

    /// Threads on this Mac waiting on you.
    var waitingCount: Int { threads.values.filter(\.isWaiting).count }
    var runningCount: Int { threads.values.filter(\.isRunning).count }
    var serverAddress: String
    /// 1: the dev server, read-only; 2: the Mac app's server, which takes actions.
    var serverProtocol = 0
    /// Protocol 16: what the Mac does beyond its protocol number (`hello.features`).
    @ObservationIgnored var features: Set<String> = []
    /// `list_hash`: the hashes of the list, options and automations as held (kept with the
    /// cache), sent back so the Mac skips what's unchanged.
    @ObservationIgnored var threadsHash: String?
    @ObservationIgnored var optionsHash: String?
    @ObservationIgnored var automationsHash: String?
    /// `settled_later`: per project, settled threads the list left out (asked for with
    /// `loadSettled`); kept with the cache.
    var settledMore: [String: Int] = [:]
    /// The projects whose settled threads were asked for and haven't come (nil: every project).
    @ObservationIgnored private var settledAsked: Set<String?> = []
    /// `commands_later`: what the slash commands held hash to, what the Mac's hash to (asked for
    /// when the menu opens and they differ), and whether they're asked for now.
    @ObservationIgnored var commandsHash: String?
    @ObservationIgnored var commandsWanted: String?
    @ObservationIgnored private var commandsAsked = false
    /// The open thread's live state (protocol 2).
    var live: Live?
    /// Why the last action didn't happen, shown until dismissed.
    var actionError: String?
    /// Actions sent and not yet answered: what to put back if one fails, and what to send again
    /// after the connection dropped.
    private var pending = Unanswered()
    var canAct: Bool { serverProtocol >= 2 && state == .connected }
    /// What the Mac offers whether or not it's connected this moment (from the last connection,
    /// or the cache): what's drawn, so a reconnect changes nothing on screen.
    var offersActions: Bool { serverProtocol >= 2 }
    var offersControl: Bool { serverProtocol >= 3 }
    var offersSearch: Bool { serverProtocol >= 5 }
    /// Protocol 3: answering questions and plans, new threads, model, effort and mode, thread
    /// actions, pictures, whole tool output.
    var canControl: Bool { serverProtocol >= 3 && state == .connected }
    /// The models and permission modes the Mac offers (protocol 3).
    var models: [ModelOption] = []
    var modes: [String] = []
    /// Protocol 11: the other agents a new thread can run on (Antigravity), with their models.
    var agents: [AgentOption] = []
    /// Protocol 15: Send queues while Claude works (the Mac's setting); else it steers.
    var queueWhileWorking = false
    /// Protocol 17: what new threads start with on this Mac (its Settings).
    var defaults = NewThreadDefaults()
    /// Protocol 11: their usage limits.
    var agentLimits: [AgentLimits] = []
    var offersAgents: Bool { serverProtocol >= 11 }
    /// Any file goes with a message, not only pictures (`hello.features`' `uploads`).
    var offersUploads: Bool { offersControl && takesUploads }
    /// Drawn from, unlike `features`: set as each hello comes.
    private(set) var takesUploads = false
    /// Protocol 12: automations on this Mac.
    var offersAutomations: Bool { serverProtocol >= 12 }
    var offersLoops: Bool { serverProtocol >= 14 }
    var automations: [AutomationInfo] = []
    var automationsPaused = false
    var hideAutomationThreads = false
    /// Action IDs of `runAutomation` calls whose created thread should open automatically.
    @ObservationIgnored private var openOnRunIDs: Set<String> = []

    /// The models a thread on `agent` can use (nil: Claude's).
    func models(for agent: String?) -> [ModelOption] {
        guard let agent else { return models }
        return agents.first { $0.id == agent }?.models ?? []
    }

    /// "Claude", "Antigravity".
    func agentName(_ agent: String?) -> String {
        guard let agent else { return "Claude" }
        return agents.first { $0.id == agent }?.name ?? agent.capitalized
    }
    /// Rows' whole tool input and result, asked for from a row's sheet, by "thread#seq".
    var whole: [String: WholeOutput] = [:]
    /// Sub-agents' whole runs, asked for from their sheet, by "thread#seq".
    var subagentRuns: [String: SubagentRun] = [:]
    /// Where each held run's steps start (`subagent_from`): the step number of its first.
    @ObservationIgnored private var subagentBases: [String: Int] = [:]
    /// Protocol 5: each project's slash commands, the usage limits, the last search's hits, and
    /// the open composer's `@` matches.
    var commands: [String: [SlashCommand]] = [:]
    var limits: [LimitWindow] = []
    /// The subscription they belong to, when the Mac says (0.1.8 and later).
    var subscription: Subscription?
    /// The Mac's battery, when it has one (0.1.11 and later).
    var power: Power?
    var searchQuery = ""
    var searchHits: [SearchHit] = []
    var fileMatches: (thread: String, query: String, files: [String])?
    var canSearch: Bool { serverProtocol >= 5 && state == .connected }
    /// Ever connected since launch: tells "can't reach the Mac" apart from "connecting".
    var everConnected = false

    struct WholeOutput: Equatable {
        let input: String?
        let result: String?
        /// A thinking row's whole text (protocol 16, `slim`).
        var text: String? = nil
    }

    @ObservationIgnored let connection: Connection
    /// The open thread's rows; not observed, the transcript applies its updates itself.
    @ObservationIgnored private(set) var transcript: TranscriptModel?
    /// `YH_SELECT`: a thread (title or id) opened once the list arrives; `active`, the first
    /// thread that's working, whenever that is.
    @ObservationIgnored private var selectOnLoad: String?
    /// A thread made from here, opened once the list has it.
    @ObservationIgnored private var openWhenListed: String?

    static let defaultAddress = "ws://127.0.0.1:7878/"

    /// `selects`: `YH_SELECT` is for this one (the Mac shown at launch).
    init(address: String, name: String? = nil, nickname: String? = nil, macID: String? = nil, hosts: [String] = [], selects: Bool = false) {
        serverAddress = address
        self.hosts = hosts
        serverName = name
        self.nickname = nickname
        self.macID = macID
        if selects { selectOnLoad = ProcessInfo.processInfo.environment["YH_SELECT"] }
        connection = Connection(url: URL(string: address) ?? URL(string: Store.defaultAddress)!)
        pairing = address.contains("pair=")
        connection.hosts = hosts
        connection.onState = { [weak self] in
            guard let self else { return }
            state = $0
            if $0 == .connected {
                everConnected = true
                route = connection.host
                Perf.shared.log("ROUTE \(displayName) via \(route ?? "?")\(viaTailscale ? " (Tailscale)" : "")")
            } else {
                route = nil
                // Recordings the Mac was writing out won't be answered on this connection.
                for done in transcribing.values { done.resume(returning: .failure(.init(message: "The connection to your Mac dropped."))) }
                transcribing.removeAll()
            }
            // A pairing code the Mac refused won't work on a retry: stop, and say what to do.
            if pairing, case .waiting(let reason, _) = $0, reason.contains("refused") {
                pairingFailed = "That code is used or out of date. Show a new one on the Mac (Settings → Phone)."
                disconnect()
            }
        }
        connection.onMessages = { [weak self] in self?.apply($0) }
        restoreCache()
        connection.connect()
    }

    // MARK: Voice input on the Mac (protocol 9)

    /// Recordings the Mac is writing out, by key.
    @ObservationIgnored private var transcribing: [String: CheckedContinuation<Result<String, Dictation.Failed>, Never>] = [:]

    var transcribesOnMac: Bool { serverProtocol >= 9 }

    /// A recording (16 kHz mono 16-bit samples) written out by the Mac's voice model.
    func transcribe(_ audio: Data, thread: String?) async -> Result<String, Dictation.Failed> {
        guard canAct, transcribesOnMac else { return .failure(.init(message: "Your Mac isn't connected, or is too old to write out speech: update YourHarness there.")) }
        let key = UUID().uuidString
        Perf.shared.log("DICTATION sent \(audio.count / 32_000) s to the Mac")
        return await withCheckedContinuation { done in
            transcribing[key] = done
            connection.send(.transcribe(key: key, thread: thread, audio: audio))
            Task { [weak self] in
                try? await Task.sleep(for: .seconds(120))
                self?.transcribing.removeValue(forKey: key)?.resume(returning: .failure(.init(message: "Your Mac didn't answer.")))
            }
        }
    }

    /// Shown now: pictures and diagrams in rows are asked of this Mac as they're shown.
    func becomeCurrent() {
        MediaCache.shared.ask = { [weak self] thread, seq, index in
            guard let self else { return }
            // Sized for this screen by a Mac that scales pictures (`media_width`).
            let width = features.contains("media_width") ? Int(UIScreen.main.nativeBounds.width) : nil
            Perf.shared.log("MEDIA ask \(seq)#\(index)\(width.map { " width \($0)" } ?? "")")
            connection.send(.media(thread: thread, seq: seq, index: index, width: width))
        }
        DiagramCache.shared.ask = { [weak self] key, source in self?.connection.send(.diagram(key: key, source: source)) }
    }

    /// Paired: from now on it connects with its token (the connection open goes on as it is).
    func paired(address: String) {
        serverAddress = address
        pairing = false
        pairingFailed = nil
        connection.retarget(URL(string: address)!)
    }

    /// Removed from the list: no more connecting.
    func disconnect() {
        connection.close()
        state = .waiting(reason: "Removed", retryIn: 0)
    }

    func reconnect() {
        connection.connect()
    }

    /// Pull to refresh: asked again on the connection there is (only what changed comes, with
    /// `list_hash`); a new connection only when there's none.
    func refresh() {
        if state == .connected, features.contains("list_hash") {
            subscribeApp()
        } else {
            reconnect()
        }
    }

    /// The settled threads the list left out (`settled_later`): a project's (`nil`: every
    /// project's, as a search needs them), once until they come.
    func loadSettled(_ project: String?) {
        let wanted = project.map { (settledMore[$0] ?? 0) > 0 } ?? settledMore.values.contains { $0 > 0 }
        guard wanted, state == .connected, features.contains("settled_later"), !settledAsked.contains(project), !settledAsked.contains(nil) else { return }
        settledAsked.insert(project)
        Perf.shared.log("LIST settled ask \(displayName): \(project ?? "all")")
        connection.send(.settledThreads(project: project))
    }

    /// The list, options and automations, with the hashes of what's held when the Mac takes them.
    private func subscribeApp() {
        settledAsked = []
        commandsAsked = false
        if features.contains("list_hash") {
            Perf.shared.log("LIST ask \(displayName): holding list \(threadsHash != nil), options \(optionsHash != nil), automations \(automationsHash != nil)")
            connection.send(.subscribeApp(threadsHash: threadsHash, optionsHash: optionsHash, automationsHash: automationsHash, compactCommands: features.contains("commands_table"), automationChanges: features.contains("automation_changes"), threadsLive: features.contains("threads_live"), lean: features.contains("lean_rows"), threadsDelta: features.contains("threads_delta"), settledLater: features.contains("settled_later"), commandsLater: features.contains("commands_later")))
        } else {
            connection.send(.subscribeApp())
        }
    }

    /// Rows cut for the transcript (protocol 16), from a Mac that cuts them.
    var slim: Bool { features.contains("slim") }
    /// A growing reply as the text added (protocol 16), from a Mac that sends that.
    var rowPatches: Bool { features.contains("patches") }
    /// Feature `lean_rows`: rows without what the phone doesn't use (ids, dates but a marker's).
    var lean: Bool { features.contains("lean_rows") }

    /// `known_rev` for a thread's held rows, when the Mac takes it.
    private func knownRev(_ model: TranscriptModel) -> Int? {
        let rev = features.contains("known_rev") && model.known != nil ? model.savedRev : nil
        if let rev { Perf.shared.log("RESUME ask \(model.threadID.prefix(8)) from \(model.known ?? 0), saved \(rev)") }
        return rev
    }

    // MARK: Threads

    struct Section: Identifiable {
        let project: Project
        let live: [ThreadInfo]
        let settled: [ThreadInfo]
        /// How deep each thread an agent started sits under the one that started it.
        var depth: [String: Int] = [:]
        /// Settled threads the list left out (`settled_later`).
        var more = 0
        var id: String { project.id }
    }

    /// The threads in their order with the ones an agent started under theirs, oldest first, as
    /// the Mac's sidebar nests them. One whose parent isn't listed stays at the top.
    static func nested<T>(_ items: [T], id: (T) -> String, parent: (T) -> String?, created: (T) -> Double) -> [(T, Int)] {
        let ids = Set(items.map(id))
        var children: [String: [T]] = [:]
        var roots: [T] = []
        for t in items {
            if let p = parent(t), p != id(t), ids.contains(p) {
                children[p, default: []].append(t)
            } else {
                roots.append(t)
            }
        }
        for key in children.keys { children[key]?.sort { created($0) < created($1) } }
        var out: [(T, Int)] = []
        for root in roots {
            var stack = [(root, 0)]
            while let (t, depth) = stack.popLast() {
                out.append((t, depth))
                let kids = children.removeValue(forKey: id(t)) ?? []
                stack.append(contentsOf: kids.reversed().map { ($0, depth + 1) })
            }
        }
        // A loop of parents (never made, but the records are data): still listed.
        out.append(contentsOf: children.values.flatMap { $0 }.map { ($0, 0) })
        return out
    }

    /// As the Mac's sidebar has them: per project, pinned first, then newest made first, the
    /// threads an agent started under theirs; settled ones on a shelf of their own. When "Do not show threads from automations" is on, automation
    /// threads stay hidden unless they are waiting for approval or currently open.
    var sections: [Section] {
        let all = order.compactMap { threads[$0] }.filter { t in
            !hideAutomationThreads || !t.isAutomationThread || t.isWaiting || path.contains(t.id)
        }
        return projects.compactMap { project in
            let mine = all.filter { $0.projectId == project.id }
            // A project with no threads yet still shows, as the Mac's sidebar has it: its header
            // starts one, and its PRs are there.
            let live = Self.nested(
                mine.filter { !$0.settled }.sorted { ($0.pinned ? 1 : 0, $0.createdAt) > ($1.pinned ? 1 : 0, $1.createdAt) },
                id: \.id, parent: \.parentId, created: \.createdAt)
            let settled = Self.nested(
                mine.filter(\.settled).sorted { ($0.settledAt ?? $0.updatedAt) > ($1.settledAt ?? $1.updatedAt) },
                id: \.id, parent: \.parentId, created: \.createdAt)
            var depth: [String: Int] = [:]
            for (t, d) in live + settled where d > 0 { depth[t.id] = d }
            return Section(project: project, live: live.map(\.0), settled: settled.map(\.0), depth: depth, more: settledMore[project.id] ?? 0)
        }
    }

    func projectName(of thread: ThreadInfo) -> String? {
        projects.first { $0.id == thread.projectId }?.name
    }

    // MARK: The open thread

    func open(_ threadID: String) -> TranscriptModel {
        if let t = transcript, t.threadID == threadID { return t }
        // A Mac not shown watches nothing: its screens can show again for a moment as a switch
        // takes them down, and mustn't pull the thread's rows.
        guard shown else { return TranscriptModel(threadID: threadID, askEarlier: { _ in }, resubscribe: {}) }
        let model = TranscriptModel(
            threadID: threadID,
            askEarlier: { [weak self] before in self?.connection.send(.page(threadID, beforeSeq: before, limit: TranscriptModel.pageSize, slim: self?.slim ?? false, lean: self?.lean ?? false)) },
            resubscribe: { [weak self] in self?.resume(threadID) })
        transcript = model
        live = nil
        Perf.shared.log("WATCH \(displayName) \(threadID.prefix(8))")
        let file = Self.rowsFile(threadID)
        guard offersSearch, ProcessInfo.processInfo.environment["YH_PHONE_CACHE"] != "0", FileManager.default.fileExists(atPath: file.path) else {
            connection.send(.subscribeThread(threadID, limit: TranscriptModel.firstScreen, slim: slim, patches: rowPatches, lean: lean))
            return model
        }
        // The rows it showed last time, read and parsed off the main thread, drawn at once; then
        // the Mac sends only what changed after them (protocol 5's `known`).
        Task { @MainActor [weak self] in
            let cached = await Task.detached(priority: .userInitiated) { Self.readRows(file) }.value
            guard let self, transcript === model else { return }
            if let cached, !model.loaded {
                model.applySnapshot(firstSeq: cached.firstSeq, count: cached.count, rows: cached.rows, savedRev: cached.savedRev)
                Perf.shared.log("CACHE \(cached.rows.count) rows of \(threadID.prefix(8))")
            }
            guard !away else { return }
            connection.send(.subscribeThread(threadID, limit: TranscriptModel.firstScreen, known: model.known, knownRev: knownRev(model), slim: slim, patches: rowPatches, lean: lean))
        }
        return model
    }

    // MARK: Each thread's last rows

    /// Kept per thread (its ID is unique across Macs): enough that the Mac's resume, which starts
    /// 40 rows before what's held, lands inside them.
    private static let rowsKept = 60

    private static func rowsFile(_ thread: String) -> URL {
        let safe = String(thread.map { $0.isLetter || $0.isNumber || $0 == "-" ? $0 : "_" })
        return FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0].appending(path: "threads/\(safe).json")
    }

    private struct CachedRows: Codable {
        var firstSeq: Int
        var count: Int
        var rows: [Row]
        /// The `saved_rev` of the snapshot they came from (`known_rev`).
        var savedRev: Int?
    }

    private nonisolated static func readRows(_ file: URL) -> (firstSeq: Int, count: Int, rows: [RowModel], savedRev: Int?)? {
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        guard let data = try? Data(contentsOf: file), let c = try? d.decode(CachedRows.self, from: data), !c.rows.isEmpty,
              c.firstSeq == c.rows[0].seq else { return nil }
        return (c.firstSeq, c.count, c.rows.map(RowModel.init), c.savedRev)
    }

    /// The thread's newest rows written for next time, off the main thread.
    private func saveRows(of model: TranscriptModel) {
        guard model.loaded, offersSearch, !model.rows.isEmpty else { return }
        let rows = model.rows.suffix(Self.rowsKept).map(\.row)
        let c = CachedRows(firstSeq: rows[rows.startIndex].seq, count: model.count, rows: Array(rows), savedRev: model.savedRev)
        let file = Self.rowsFile(model.threadID)
        Task.detached(priority: .utility) {
            let e = JSONEncoder()
            e.keyEncodingStrategy = .convertToSnakeCase
            guard let data = try? e.encode(c) else { return }
            try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? data.write(to: file, options: .atomic)
        }
    }

    /// Off screen (the app in the background, the phone locked): the open thread and its side
    /// chat stop streaming, and pick up what changed, from the rows held, once back.
    @ObservationIgnored private var away = false

    func setAway(_ away: Bool) {
        guard self.away != away else { return }
        self.away = away
        if away, let t = transcript { saveRows(of: t) }
        if away { saveCacheSoon(now: true) }
        Perf.shared.log("\(away ? "AWAY" : "BACK") \(displayName)")
        // Closed while away (nothing reads it, and iOS may suspend the app any moment); opened
        // again on return, where `hello` subscribes again with what's held (hashes, `known_rev`).
        if away {
            connection.suspend()
        } else {
            connection.resume()
        }
    }

    /// The network changed (Wi‑Fi to cellular, a VPN, a tailnet route): is the socket still there?
    func networkChanged() {
        guard !away else { return }
        connection.check()
    }

    /// A thread watched again from the rows it holds (a gap in what came): only what it lacks and
    /// what changed comes, not a first screen anew.
    private func resume(_ threadID: String) {
        guard let model = model(of: threadID) else { return }
        Perf.shared.log("GAP \(threadID.prefix(8)): resuming from \(model.known ?? 0)")
        connection.send(.subscribeThread(threadID, limit: TranscriptModel.firstScreen, known: model.known, knownRev: knownRev(model), slim: slim, patches: rowPatches, lean: lean))
    }

    /// The threads on screen watched again (a reconnect, back from the background): protocol 5
    /// sends only what changed from the rows held.
    private func resubscribe() {
        for model in [transcript, aside].compactMap({ $0 }) {
            model.resubscribing()
            connection.send(.subscribeThread(model.threadID, limit: TranscriptModel.firstScreen, known: serverProtocol >= 5 ? model.known : nil, knownRev: serverProtocol >= 5 ? knownRev(model) : nil, slim: slim, patches: rowPatches, lean: lean))
        }
        if let thread = browserThread, offersBrowser { connection.send(.watchBrowser(thread: thread, width: Self.frameWidth)) }
    }

    // MARK: Protocol 7: the thread's browser

    /// The Mac streams its threads' browsers.
    var offersBrowser: Bool { serverProtocol >= 7 }
    /// The thread whose browser is pushed over it.
    var openBrowser: String?
    /// The browser watched, its tabs and the newest picture of its shown tab.
    private(set) var browserThread: String?
    private(set) var browserState: BrowserState?
    private(set) var browserFrame: UIImage?
    /// Each open thread's browser in a few words: pages open, and when the agent last opened one.
    var browserSummaries: [String: BrowserSummary] = [:]
    /// Pictures drawn since the browser opened, for logs and tests.
    @ObservationIgnored private(set) var browserFrames = 0

    /// The most pixels across a picture can use: the screen's longer side, at most 1600.
    static var frameWidth: Int {
        let screen = UIApplication.shared.connectedScenes.compactMap { ($0 as? UIWindowScene)?.screen }.first
        let native = screen?.nativeBounds.size ?? CGSize(width: 1206, height: 2622)
        return Int(min(1600, max(native.width, native.height)))
    }

    func watchBrowser(_ thread: String) {
        guard browserThread != thread else { return }
        browserThread = thread
        browserState = nil
        browserFrame = nil
        browserFrames = 0
        Perf.shared.log("BROWSER watch \(thread.prefix(8))")
        if state == .connected, offersBrowser, !away { connection.send(.watchBrowser(thread: thread, width: Self.frameWidth)) }
    }

    func unwatchBrowser() {
        guard browserThread != nil else { return }
        Perf.shared.log("BROWSER unwatch, \(browserFrames) frames")
        browserThread = nil
        browserState = nil
        browserFrame = nil
        if state == .connected { connection.send(.unwatchBrowser) }
    }

    /// A tap, scroll, typing or going somewhere in the watched browser; errors show as an action's do.
    func browserInput(_ input: BrowserInput, in thread: String) {
        guard canAct else { actionError = "Not connected to your Mac yet. Try again in a moment."; return }
        let action = FromApp.browserInput(id: Self.newID(), thread: thread, input: input)
        pending.add(action)
        connection.send(action)
    }

    /// Another Mac shown in its place: its open thread and side chat stop streaming (opened again,
    /// from the rows kept, if it comes back).
    func leaveScreen() {
        if let t = transcript { close(t) }
        if let a = aside { close(aside: a) }
    }

    func close(_ model: TranscriptModel) {
        guard transcript === model else { return }
        saveRows(of: model)
        transcript = nil
        live = nil
        Perf.shared.log("UNWATCH \(displayName) \(model.threadID.prefix(8))")
        connection.send(.unsubscribeThread)
    }

    // MARK: Actions (protocol 2), as the Mac's own buttons take them

    /// Your message: starts a turn, or while one is under way steers into it or queues for its
    /// end, as the Mac's setting says (`queueWhileWorking`) unless `timing` says (`steer`,
    /// `queue`; protocol 15). `now` stops the turn for it.
    func send(_ text: String, to thread: String, now: Bool = false, images: [OutgoingAttachment] = [], timing: String? = nil) {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty || !images.isEmpty else { return }
        act(.send(id: Self.newID(), thread: thread, text: text, now: now, images: images, timing: serverProtocol >= 15 ? timing : nil))
    }

    // MARK: Protocol 3

    /// Claude's question answered: each question's text, and the options chosen (joined) or
    /// what was written.
    func answer(_ request: Request, answers: [String: String], in thread: String) {
        act(.answer(id: Self.newID(), thread: thread, requestID: request.id, answers: answers))
    }

    func skip(_ request: Request, in thread: String) {
        act(.skipQuestion(id: Self.newID(), thread: thread, requestID: request.id))
    }

    func approvePlan(_ request: Request, mode: String, feedback: String, in thread: String) {
        act(.approvePlan(id: Self.newID(), thread: thread, requestID: request.id, mode: mode, feedback: feedback.isEmpty ? nil : feedback))
    }

    func keepPlanning(_ request: Request, feedback: String, in thread: String) {
        act(.keepPlanning(id: Self.newID(), thread: thread, requestID: request.id, feedback: feedback.isEmpty ? nil : feedback))
    }

    func answerQuestion(_ question: MCPQuestion, accept: Bool, in thread: String) {
        act(.answerQuestion(id: Self.newID(), thread: thread, requestID: question.id, accept: accept))
    }

    /// A new thread in `project` with its first message; opened once the Mac has made it. Until
    /// it's sent nothing exists on the Mac: what's typed waits here (`newThreadDrafts`).
    /// `model`, `effort` and `mode` (the project's) as its sheet chose them; nil leaves the Mac's.
    /// `agent`: the one it runs on (nil: Claude); `images` go with the first message.
    func newThread(in project: String, text: String? = nil, model: String? = nil, effort: String? = nil, mode: String? = nil,
                   agent: String? = nil, images: [OutgoingAttachment] = []) {
        newThreadDrafts[project] = nil
        usedProject(project)
        act(.newThread(id: Self.newID(), project: project, text: text, model: model, effort: effort, mode: mode,
                       agent: offersAgents ? agent : nil, images: images))
    }

    /// The project New Thread starts in: the last one used on this Mac from here (a thread opened
    /// or started in it), else the one with the latest activity, else the first.
    var newThreadProject: Project? {
        let last = UserDefaults.standard.string(forKey: lastProjectKey)
        return projects.first { $0.id == last }
            ?? threads.values.max { $0.updatedAt < $1.updatedAt }.flatMap { t in projects.first { $0.id == t.projectId } }
            ?? projects.first
    }
    private var lastProjectKey: String { "lastProject.\(macID ?? shownAddress)" }
    private func usedProject(_ project: String) { UserDefaults.standard.set(project, forKey: lastProjectKey) }

    /// What's typed in each project's new thread, not sent yet: kept while the app runs.
    var newThreadDrafts: [String: String] = [:]
    /// The agent, model and effort chosen in each project's New Thread ("" for Claude and for
    /// Default), and the pictures waiting with its draft: kept with a draft only, else New Thread
    /// starts from the Mac's defaults.
    var newThreadChoices: [String: (agent: String, model: String, effort: String)] = [:]
    var newThreadImages: [String: [OutgoingAttachment]] = [:]

    func setModel(_ model: String?, of thread: String) { act(.setModel(id: Self.newID(), thread: thread, model: model)) }
    func setEffort(_ effort: String?, of thread: String) { act(.setEffort(id: Self.newID(), thread: thread, effort: effort)) }
    func setMode(_ mode: String, of thread: String) { act(.setMode(id: Self.newID(), thread: thread, mode: mode)) }
    func rename(_ thread: String, to title: String) { act(.rename(id: Self.newID(), thread: thread, title: title)) }
    func pin(_ thread: String, _ on: Bool) { act(.pin(id: Self.newID(), thread: thread, on: on)) }
    func settle(_ thread: String, _ on: Bool) { act(.settle(id: Self.newID(), thread: thread, on: on)) }

    func delete(_ thread: String) {
        if path.last == thread { path.removeLast() }
        act(.delete(id: Self.newID(), thread: thread))
    }

    /// A row's whole tool input and result, into `whole`.
    func askWhole(thread: String, seq: Int) {
        guard canControl, whole["\(thread)#\(seq)"] == nil else { return }
        connection.send(.toolResult(thread: thread, seq: seq))
    }

    /// A sub-agent's run, into `subagentRuns`: from a Mac that sends only what's new
    /// (`subagent_from`), the steps from the last one held on (it may have its result now).
    func askSubagent(thread: String, seq: Int) {
        guard serverProtocol >= 4, state == .connected else { return }
        let key = "\(thread)#\(seq)"
        let from = features.contains("subagent_from") ? subagentRuns[key].map { (subagentBases[key] ?? 0) + max($0.steps.count - 1, 0) } : nil
        connection.send(.subagent(thread: thread, seq: seq, fromStep: from))
    }

    /// The project a thread is in, and its permission mode.
    func project(of thread: String) -> Project? {
        guard let t = threads[thread] else { return nil }
        return projects.first { $0.id == t.projectId }
    }

    func stop(_ thread: String) {
        act(.stop(id: Self.newID(), thread: thread))
    }

    /// Ends the thread's `/loop` (protocol 14), as the Mac's Loop strip's Stop does.
    func stopLoop(_ thread: String) {
        act(.stopLoop(id: Self.newID(), thread: thread))
    }

    func respond(_ request: Request, allow: Bool, in thread: String) {
        act(.respond(id: Self.newID(), thread: thread, requestID: request.id, allow: allow))
    }

    func withdraw(_ queued: Queued, in thread: String) {
        act(.withdraw(id: Self.newID(), thread: thread, message: queued.id))
    }

    func sendNow(_ queued: Queued, in thread: String) {
        act(.sendNow(id: Self.newID(), thread: thread, message: queued.id))
    }

    /// A message that failed to send, given back to the composer that sent it.
    var returnedDraft: (thread: String, text: String)?

    private func act(_ action: FromApp) {
        guard canAct, action.actionID != nil else {
            actionError = offersActions ? "Not connected to your Mac yet. Try again in a moment." : "The Mac isn't taking actions over this connection."
            if case .send(_, let thread, let text, _, _, _) = action { returnedDraft = (thread, text) }
            return
        }
        pending.add(action)
        connection.send(action)
    }

    /// A new connection: what the last one left unanswered goes again. An older Mac might do it
    /// twice, so there it's left as it is.
    private func sendAgain() {
        guard features.contains("resend"), !pending.isEmpty else { return }
        let (send, late) = pending.again()
        for action in send {
            Perf.shared.log("AGAIN \(action.name)")
            connection.send(action)
        }
        for action in late {
            Perf.shared.log("TOO LATE \(action.name)")
            actionError = "The connection dropped before your Mac answered. Check whether it was done before trying again."
            switch action {
            case .send(_, let thread, let text, _, _, _): returnedDraft = (thread, text)
            case .mergePull(_, let url, _, _): pullPages[url]?.merging = false
            default: break
            }
        }
    }

    private static func newID() -> String { UUID().uuidString.lowercased() }

    // MARK: Protocol 5

    /// Each project's open PRs as last answered, and the projects being asked about.
    var pulls: [String: PullsAnswer] = [:]
    var askingPulls: Set<String> = []

    /// A project's PRs from the Mac (`fresh`: asked of GitHub again, not the last minute's).
    func askPulls(_ project: String, fresh: Bool = false) {
        guard canSearch else { return }
        askingPulls.insert(project)
        connection.send(.pulls(project: project, fresh: fresh))
    }

    // MARK: Protocol 6

    /// Each PR's review page as last answered, by its URL (`PullLink.url`).
    var pullPages: [String: PullPage] = [:]
    /// The PR a link tap opened: pushed over the thread.
    var openPull: PullLink?
    /// The Mac reads and merges PRs for their review page.
    var offersPullReview: Bool { serverProtocol >= 6 }

    struct PullPage: Equatable {
        var detail: PullDetail?
        var error: String?
        var loading = false
        var merging = false
        var mergeError: String?
    }

    /// Each PR's files changed, by its URL, and each file's diff, by "url\npath".
    var pullFiles: [String: PullFilesPage] = [:]
    var patches: [String: PatchPage] = [:]

    struct PullFilesPage: Equatable {
        var files: [PullFile]?
        var error: String?
        var loading = false
    }

    struct PatchPage: Equatable {
        var lines: [DiffLine]?
        var error: String?
    }

    static func patchKey(_ url: String, _ path: String) -> String { url + "\n" + path }

    /// A PR's files changed, read again (their diffs are kept on the Mac for `askPatch`).
    func askPullFiles(_ link: PullLink) {
        guard offersPullReview, state == .connected else { return }
        pullFiles[link.url, default: PullFilesPage()].loading = true
        connection.send(.pullFiles(url: link.url))
    }

    /// One file's diff.
    func askPatch(_ link: PullLink, path: String) {
        guard offersPullReview, state == .connected else {
            patches[Self.patchKey(link.url, path)] = PatchPage(error: "Not connected to your Mac yet.")
            return
        }
        connection.send(.pullPatch(url: link.url, path: path))
    }

    /// A PR read again from its forge.
    func askPull(_ link: PullLink) {
        guard offersPullReview, state == .connected else {
            pullPages[link.url, default: PullPage()].error = "Not connected to your Mac yet."
            return
        }
        pullPages[link.url, default: PullPage()].loading = true
        connection.send(.pull(url: link.url))
    }

    /// Merges a PR (`auto`: once its checks and reviews allow); its page is read again after.
    func mergePull(_ link: PullLink, method: String, auto: Bool) {
        pullPages[link.url, default: PullPage()].merging = true
        pullPages[link.url]?.mergeError = nil
        guard canAct else {
            pullPages[link.url]?.merging = false
            pullPages[link.url]?.mergeError = "Not connected to your Mac yet. Try again in a moment."
            return
        }
        let action = FromApp.mergePull(id: Self.newID(), url: link.url, method: method, auto: auto)
        pending.add(action)
        connection.send(action)
    }

    // MARK: Protocol 8: the thread's folder, read only

    /// The Mac shows the thread's folder: its tree, files, what changed.
    var offersFiles: Bool { serverProtocol >= 8 }
    /// A file a link tapped opened: pushed over the thread.
    var openFile: FileTarget?
    /// The thread whose folder is open (the Files button): pushed over it.
    var openFiles: String?

    struct DirPage: Equatable {
        var entries: [DirEntry]?
        var error: String?
    }

    /// A file as read so far: its lines by number, a page at a time.
    struct FileDoc {
        var kind: String?
        var size = 0
        var modified: Double?
        var total = 0
        var lines: [Int: FileLine] = [:]
        /// The pages asked for (by first line), so each is asked once.
        var asked: Set<Int> = []
        var note: String?
        var image: UIImage?
        var error: String?
        /// Bumped when the file changed on the Mac and was read again.
        var revision = 0
    }

    struct ChangesPage: Equatable {
        var files: [PullFile]?
        var branch: String?
        var error: String?
        var loading = false
    }

    var dirs: [String: DirPage] = [:]
    var fileDocs: [String: FileDoc] = [:]
    var changes: [String: ChangesPage] = [:]
    var changePatches: [String: PatchPage] = [:]
    static let filePage = 1000

    static func fileKey(_ thread: String, _ path: String) -> String { thread + "\n" + path }

    func askDir(_ path: String, in thread: String) {
        guard offersFiles, state == .connected else {
            dirs[Self.fileKey(thread, path)] = DirPage(entries: dirs[Self.fileKey(thread, path)]?.entries, error: "Not connected to your Mac yet.")
            return
        }
        connection.send(.listDir(thread: thread, path: path))
    }

    /// The page holding `line` of a file, unless it's held or asked for already.
    func askFileLines(_ path: String, around line: Int, in thread: String) {
        let key = Self.fileKey(thread, path)
        let first = max(0, line / Self.filePage * Self.filePage)
        guard offersFiles, state == .connected else {
            if fileDocs[key]?.kind == nil { fileDocs[key, default: FileDoc()].error = "Not connected to your Mac yet." }
            return
        }
        guard fileDocs[key]?.asked.contains(first) != true else { return }
        fileDocs[key, default: FileDoc()].asked.insert(first)
        connection.send(.readFile(thread: thread, path: path, from: first, count: Self.filePage, known: nil))
    }

    /// Whether the file changed on the Mac: its first page comes again if it did.
    func checkFile(_ path: String, in thread: String) {
        let key = Self.fileKey(thread, path)
        guard offersFiles, state == .connected, let modified = fileDocs[key]?.modified else { return }
        connection.send(.readFile(thread: thread, path: path, from: 0, count: Self.filePage, known: modified))
    }

    /// Forgets a file closed, so opening it again reads it anew.
    func dropFile(_ path: String, in thread: String) {
        fileDocs[Self.fileKey(thread, path)] = nil
    }

    func askChanges(in thread: String) {
        guard offersFiles, state == .connected else {
            changes[thread, default: ChangesPage()].error = "Not connected to your Mac yet."
            return
        }
        changes[thread, default: ChangesPage()].loading = true
        connection.send(.changes(thread: thread))
    }

    func askChangePatch(_ path: String, in thread: String) {
        guard offersFiles, state == .connected else {
            changePatches[Self.fileKey(thread, path)] = PatchPage(error: "Not connected to your Mac yet.")
            return
        }
        connection.send(.changePatch(thread: thread, path: path))
    }

    private func receive(file page: FilePage?, error: String?, path: String, thread: String) {
        let key = Self.fileKey(thread, path)
        var doc = fileDocs[key] ?? FileDoc()
        guard let page else {
            doc.error = error
            fileDocs[key] = doc
            Perf.shared.log("FILE \(path) ! \(error ?? "")")
            return
        }
        if page.unchanged { return }
        // Changed since it was read: what's held goes, the rest is asked again as it shows.
        if let held = doc.modified, held != page.modified {
            doc.lines = [:]
            doc.asked = [page.from]
            doc.revision += 1
            Perf.shared.log("FILE changed \(path)")
        }
        doc.kind = page.kind
        doc.size = page.size
        doc.modified = page.modified
        doc.total = page.total
        doc.note = page.note
        doc.image = page.image
        doc.error = nil
        for (i, line) in page.lines.enumerated() { doc.lines[page.from + i] = line }
        fileDocs[key] = doc
        Perf.shared.log("FILE \(path) \(page.kind) lines \(page.from)..\(page.from + page.lines.count) of \(page.total)")
    }

    /// Searches every thread's words; hits arrive in `searchHits`. Titles are matched here.
    func search(_ query: String) {
        let query = query.trimmingCharacters(in: .whitespaces)
        searchQuery = query
        searchHits = []
        guard canSearch, query.count >= 2 else { return }
        connection.send(.search(query: query))
    }

    /// Files in a thread's folder matching what follows `@`; into `fileMatches`.
    func findFiles(_ query: String, in thread: String) {
        guard canSearch else { return }
        connection.send(.files(thread: thread, query: query))
    }

    /// The slash commands asked for when the menu opens and the Mac's differ from those held
    /// (`commands_later`).
    func wantCommands() {
        guard let wanted = commandsWanted, wanted != commandsHash, !commandsAsked, features.contains("commands_later") else { return }
        commandsAsked = true
        Perf.shared.log("COMMANDS ask \(displayName)")
        connection.send(.commands(hash: commandsHash))
    }

    /// The slash commands a thread's composer offers.
    func commands(for thread: String) -> [SlashCommand] {
        // `/mcp` opens a sheet on the Mac; `/btw` always works, even before Claude listed the rest.
        let listed = threads[thread].flatMap { commands[$0.projectId] } ?? []
        let mine = listed.filter { $0.name != "mcp" }
        return mine.contains { $0.name == "btw" } ? mine : [SlashCommand(name: "btw", hint: "<question>", description: "Ask a side question. Claude sees this thread; nothing is added to it.")] + mine
    }

    /// The side chat beside a thread (`/btw`): its rows, its live state.
    @ObservationIgnored private(set) var aside: TranscriptModel?
    var asideLive: Live?

    static func asideID(of thread: String) -> String { "side:\(thread)" }

    func openAside(of thread: String) -> TranscriptModel {
        let id = Self.asideID(of: thread)
        if let a = aside, a.threadID == id { return a }
        if let a = aside { close(aside: a) }
        let model = TranscriptModel(
            threadID: id,
            askEarlier: { [weak self] before in self?.connection.send(.page(id, beforeSeq: before, limit: TranscriptModel.pageSize, slim: self?.slim ?? false, lean: self?.lean ?? false)) },
            resubscribe: { [weak self] in self?.resume(id) })
        aside = model
        asideLive = nil
        connection.send(.subscribeThread(id, limit: TranscriptModel.firstScreen, slim: slim, patches: rowPatches, lean: lean))
        return model
    }

    func close(aside model: TranscriptModel) {
        guard aside === model else { return }
        aside = nil
        asideLive = nil
        connection.send(.unsubscribe(model.threadID))
    }

    /// A question asked beside the thread, without disturbing its turn.
    func askAside(_ text: String, in thread: String) {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        act(.askAside(id: Self.newID(), thread: thread, text: text))
    }

    // MARK: Protocol 12: Automations

    func runAutomation(_ automationID: String, data: String? = nil, openThread: Bool = true) {
        guard canAct else { actionError = "Not connected to your Mac yet. Try again in a moment."; return }
        let id = Self.newID()
        if openThread { openOnRunIDs.insert(id) }
        let action = FromApp.runAutomation(id: id, automationID: automationID, data: data)
        pending.add(action)
        connection.send(action)
    }

    func toggleAutomation(_ automationID: String, enabled: Bool) {
        act(.toggleAutomation(id: Self.newID(), automationID: automationID, enabled: enabled))
    }

    func setAutomationsPaused(_ paused: Bool) {
        act(.pauseAllAutomations(id: Self.newID(), paused: paused))
    }

    func setHideAutomationThreads(_ hide: Bool) {
        act(.setHideAutomationThreads(id: Self.newID(), hide: hide))
    }

    func saveAutomation(_ draft: AutomationDraft) {
        act(.saveAutomation(id: Self.newID(), draft: draft))
    }

    func deleteAutomation(_ automationID: String) {
        act(.deleteAutomation(id: Self.newID(), automationID: automationID))
    }

    // MARK: Messages

    private func apply(_ batch: [ToApp]) {
        let rows = batch.reduce(0) { n, m in
            switch m {
            case .snapshot(_, _, _, let r, _), .rowsChanged(_, _, let r), .pageRows(_, let r): n + r.count
            default: n
            }
        }
        Perf.shared.measure(rows: rows) { applyNow(batch) }
    }

    private func applyNow(_ batch: [ToApp]) {
        var rowsByThread: [String: [RowModel]] = [:]
        var volatileOnly = 0
        for message in batch {
            switch message {
            case .hello(let version, let server, _, let mac, let hosts, let features):
                serverName = server
                if let mac { macID = mac }
                if !hosts.isEmpty, hosts != self.hosts { self.hosts = hosts }
                serverProtocol = version
                self.features = features
                if takesUploads != features.contains("uploads") { takesUploads.toggle() }
                // Pages asked of the last connection may never have come: asked again as they show.
                for (key, doc) in fileDocs { fileDocs[key]?.asked = Set(doc.lines.keys.map { $0 / Self.filePage * Self.filePage }) }
                onHello?()
                subscribeApp()
                if !away { resubscribe() }
                sendAgain()
                // Pictures and diagrams asked on a connection that dropped: asked again.
                if shown {
                    MediaCache.shared.askAgain()
                    DiagramCache.shared.askAgain()
                }
            case .threads(let projects, let list, let hash, let more):
                threadsHash = hash
                if settledMore != more { settledMore = more }
                // Only what changed: the list the cache drew stays as it is when the Mac agrees.
                if self.projects != projects { self.projects = projects }
                let ids = list.map(\.id)
                if order != ids { order = ids }
                let byID = Dictionary(list.map { ($0.id, $0) }, uniquingKeysWith: { $1 })
                if threads != byID { threads = byID }
                selectIfAsked()
                if let wanted = openWhenListed, threads[wanted] != nil { path = [wanted]; openWhenListed = nil }
            case .threadUpserted(let thread, let listHash):
                // A change in the middle of a batch carries no hash: none held until one comes.
                threadsHash = listHash
                // Only what's working changed (or when it was saved): not worth writing the cache.
                let stable = { (t: ThreadInfo) -> ThreadInfo in
                    let idle = t.with(live: nil)
                    return ThreadInfo(id: idle.id, projectId: idle.projectId, title: idle.title, createdAt: idle.createdAt, updatedAt: 0, pinned: idle.pinned, settled: idle.settled, model: idle.model, effort: idle.effort, active: false, running: false, waiting: false, jobs: 0, agent: idle.agent, automationId: idle.automationId, parentId: idle.parentId, settledAt: idle.settledAt, loop: nil)
                }
                if let old = threads[thread.id], stable(old) == stable(thread) { volatileOnly += 1 }
                if threads[thread.id] == nil { order.append(thread.id) }
                threads[thread.id] = thread
                selectIfAsked()
                if openWhenListed == thread.id { path = [thread.id]; openWhenListed = nil }
            case .commands(let commands, let hash, let same):
                commandsAsked = false
                if !same, self.commands != commands { self.commands = commands }
                commandsHash = hash
                Perf.shared.log("COMMANDS \(displayName): \(same ? "same" : "\(commands.values.map(\.count).reduce(0, +)) in \(commands.count) projects")")
            case .settledThreads(let project, let list):
                // Added to the list (a copy held stays as the Mac has it now); the shelf counts them.
                settledAsked.remove(project)
                for t in list {
                    if threads[t.id] == nil { order.append(t.id) }
                    if threads[t.id] != t { threads[t.id] = t }
                }
                if let project { settledMore[project] = nil } else { settledMore = [:] }
                Perf.shared.log("LIST settled \(displayName): \(list.count) for \(project ?? "all")")
            case .threadRemoved(let id, let listHash):
                threadsHash = listHash
                try? FileManager.default.removeItem(at: Self.rowsFile(id))
                threads[id] = nil
                order.removeAll { $0 == id }
            case .threadsDelta(let upserted, let removed, let live, let hash):
                // The list held, with what changed since: what's working now in place of what
                // the cache says, then threads changed or added, then threads gone.
                threadsHash = hash
                let working = Dictionary(live.map { ($0.id, $0) }, uniquingKeysWith: { $1 })
                var updated = threads.mapValues { $0.with(live: working[$0.id]) }
                for t in upserted {
                    if updated[t.id] == nil, !order.contains(t.id) { order.append(t.id) }
                    updated[t.id] = t
                }
                for id in removed {
                    updated[id] = nil
                    try? FileManager.default.removeItem(at: Self.rowsFile(id))
                }
                if !removed.isEmpty { order.removeAll { removed.contains($0) } }
                if threads != updated { threads = updated }
                Perf.shared.log("LIST delta \(displayName): \(upserted.count) changed, \(removed.count) gone, \(live.count) working")
                selectIfAsked()
                if let wanted = openWhenListed, threads[wanted] != nil { path = [wanted]; openWhenListed = nil }
            case .threadsLive(let live):
                // Only what's working changed (and when saved): the list's hash stays.
                for l in live {
                    guard let t = threads[l.id] else { continue }
                    var updated = t.with(live: l)
                    if let at = l.updatedAt { updated = updated.saved(at: at) }
                    if updated != t { threads[l.id] = updated }
                }
            case .threadsSame(let hash, let live):
                // The list as held; what's working now in place of what the cache says.
                threadsHash = hash
                let working = Dictionary(live.map { ($0.id, $0) }, uniquingKeysWith: { $1 })
                let updated = threads.mapValues { $0.with(live: working[$0.id]) }
                if threads != updated { threads = updated }
                Perf.shared.log("LIST same \(displayName): \(live.count) working")
                selectIfAsked()
                if let wanted = openWhenListed, threads[wanted] != nil { path = [wanted]; openWhenListed = nil }
            case .snapshot(let thread, let firstSeq, let count, let rows, let savedRev):
                if let t = model(of: thread) {
                    flush(&rowsByThread, into: t)
                    t.applySnapshot(firstSeq: firstSeq, count: count, rows: rows, savedRev: savedRev)
                    // Kept now, not only on close or away: the app can be ended without either.
                    if t === transcript { saveRows(of: t) }
                }
            case .rowsChanged(let thread, let count, let rows):
                guard let t = model(of: thread) else { continue }
                rowsByThread[thread, default: []] += rows
                t.count = max(t.count, count)
            case .rowsGap(let thread):
                // Text added to a row that isn't as it was here: asked again from what's held.
                resume(thread)
            case .pageRows(let thread, let rows):
                if let t = model(of: thread) {
                    flush(&rowsByThread, into: t)
                    t.applyPage(rows)
                }
            case .live(let thread, let state):
                if transcript?.threadID == thread, live != state { live = state }
                if aside?.threadID == thread, asideLive != state { asideLive = state }
            case .options(let models, let modes, let commands, let agents, let queues, let defaults, let hash, let commandsHash):
                optionsHash = hash
                // Left out (`commands_later`): the ones held stay until the menu asks for these.
                commandsWanted = commandsHash
                if commandsHash == nil { self.commandsHash = nil }
                if queueWhileWorking != queues { queueWhileWorking = queues }
                if self.defaults != defaults { self.defaults = defaults }
                if self.models != models { self.models = models }
                if self.modes != modes { self.modes = modes }
                if commandsHash == nil, self.commands != commands { self.commands = commands }
                if self.agents != agents { self.agents = agents }
            case .limits(let windows, let subscription, let agents):
                if limits != windows { limits = windows }
                if self.subscription != subscription { self.subscription = subscription }
                if agentLimits != agents { agentLimits = agents }
            case .power(let power):
                if self.power != power { self.power = power }
            case .searchResults(let query, let hits):
                if query == searchQuery { searchHits = hits }
            case .files(let thread, let query, let files):
                fileMatches = (thread, query, files)
            case .toolResult(let thread, let seq, let input, let result, let text):
                whole["\(thread)#\(seq)"] = WholeOutput(input: input, result: result, text: text)
                Perf.shared.log("WHOLE row \(seq): input \(input?.count ?? 0), result \(result?.count ?? 0), text \(text?.count ?? 0)")
            case .subagent(let thread, let seq, let run, let first):
                let key = "\(thread)#\(seq)"
                let (merged, base) = SubagentRun.merged(held: subagentRuns[key], base: subagentBases[key] ?? 0, answer: run, first: first)
                subagentRuns[key] = merged
                subagentBases[key] = base
                Perf.shared.log("SUBAGENT row \(seq): \(run.steps.count) steps sent\(first.map { " from \($0)" } ?? ""), \(merged.steps.count) held")
            case .media(let thread, let seq, let index, let image, let data, let error):
                MediaCache.shared.deliver(thread: thread, seq: seq, index: index, image: image, data: data, error: error)
                Perf.shared.log("MEDIA got \(seq)#\(index): \(data?.count ?? 0) B\(image.map { " \(Int($0.size.width * $0.scale))x\(Int($0.size.height * $0.scale))" } ?? "")\(error.map { " ! " + $0 } ?? "")")
            case .diagram(let key, let drawing, let error, let frame):
                DiagramCache.shared.deliver(key: key, drawing: drawing, error: error, frame: frame)
            case .transcript(let key, let text, let error):
                transcribing.removeValue(forKey: key)?.resume(returning: text.map { .success($0) } ?? .failure(.init(message: error ?? "Nothing was heard.")))
            case .done(let id, let error, let made):
                let action = pending.remove(id)
                // A merge says how it went on its PR's page, not over the thread.
                if case .mergePull(_, let url, _, _)? = action {
                    pullPages[url]?.merging = false
                    pullPages[url]?.mergeError = error
                    Perf.shared.log("DONE \(action?.name ?? id)\(error.map { ": " + $0 } ?? "")")
                    continue
                }
                // A thread made from here: opened as soon as the list has it.
                if case .newThread? = action, let made, error == nil {
                    openWhenListed = made
                    if threads[made] != nil { path = [made]; openWhenListed = nil }
                }
                if case .runAutomation? = action {
                    let shouldOpen = openOnRunIDs.remove(id) != nil
                    if shouldOpen, let made, error == nil {
                        onShow?()
                        openWhenListed = made
                        if threads[made] != nil { path = [made]; openWhenListed = nil }
                    }
                }
                if let error {
                    actionError = error
                    if case .send(_, let thread, let text, _, _, _)? = action { returnedDraft = (thread, text) }
                }
                Perf.shared.log("DONE \(action?.name ?? id)\(error.map { ": " + $0 } ?? "")")
            case .pulls(let project, let answer):
                pulls[project] = answer
                askingPulls.remove(project)
                Perf.shared.log("PULLS \(answer.pulls.count) in \(projects.first { $0.id == project }?.name ?? project)")
            case .pull(let url, let detail, let error):
                var page = pullPages[url] ?? PullPage()
                page.loading = false
                if let detail { page.detail = detail; page.error = nil } else { page.error = error }
                pullPages[url] = page
                Perf.shared.log("PULL \(url) \(detail.map { "\($0.state) checks \($0.checks?.count ?? 0) comments \($0.comments?.count ?? 0) merge \($0.mergeStatus ?? "-") \(($0.mergeMethods ?? []).joined(separator: "/"))" } ?? "! \(error ?? "")")")
            case .pullFiles(let url, let files, let error):
                pullFiles[url] = PullFilesPage(files: error == nil ? files : pullFiles[url]?.files, error: error, loading: false)
                // Diffs read before are stale now: asked again when opened.
                for key in patches.keys where key.hasPrefix(url + "\n") { patches[key] = nil }
                Perf.shared.log("PULL files \(url) \(files.count)\(error.map { " ! " + $0 } ?? "")")
            case .pullPatch(let url, let path, let lines, let error):
                patches[Self.patchKey(url, path)] = PatchPage(lines: lines, error: error)
                Perf.shared.log("PULL patch \(path) \(lines?.count ?? 0) lines\(error.map { " ! " + $0 } ?? "")")
            case .browser(let thread, let state):
                if thread == browserThread, browserState != state { browserState = state }
            case .browserSummary(let thread, let summary):
                if browserSummaries[thread] != summary {
                    browserSummaries[thread] = summary
                    Perf.shared.log("BROWSER summary \(summary.tabs) tabs \(summary.url ?? "") opened \(summary.openedAt.map { "\(Int($0))" } ?? "-")")
                }
            case .browserFrame(let thread, _, let seq, let image):
                // Drawn, so the next may come; only the newest of a batch is shown.
                connection.send(.browserAck(seq: seq))
                if thread == browserThread, let image {
                    browserFrame = image
                    browserFrames += 1
                    if browserFrames == 1 || browserFrames % 20 == 0 { Perf.shared.log("BROWSER frame \(browserFrames) \(Int(image.size.width * image.scale))x\(Int(image.size.height * image.scale))") }
                }
            case .paired(_, let token):
                onPaired?(token)
                Perf.shared.log("PAIRED \(displayName)")
            case .error(let message):
                print("server: \(message)")
            case .dir(let thread, let path, let entries, let error):
                dirs[Self.fileKey(thread, path)] = DirPage(entries: error == nil ? entries : dirs[Self.fileKey(thread, path)]?.entries, error: error)
                Perf.shared.log("DIR \(path.isEmpty ? "/" : path) \(entries.count)\(error.map { " ! " + $0 } ?? "")")
            case .file(let thread, let path, let page, let error):
                receive(file: page, error: error, path: path, thread: thread)
            case .changes(let thread, let files, let branch, let error):
                changes[thread] = ChangesPage(files: error == nil ? files : changes[thread]?.files, branch: branch, error: error, loading: false)
                for key in changePatches.keys where key.hasPrefix(thread + "\n") { changePatches[key] = nil }
                Perf.shared.log("CHANGES \(files.count) on \(branch ?? "-")\(error.map { " ! " + $0 } ?? "")")
            case .changePatch(let thread, let path, let lines, let error):
                changePatches[Self.fileKey(thread, path)] = PatchPage(lines: lines, error: error)
                Perf.shared.log("CHANGE patch \(path) \(lines?.count ?? 0) lines\(error.map { " ! " + $0 } ?? "")")
            case .automations(let pausedAll, let hideThreads, let list, let hash):
                automationsHash = hash
                if automationsPaused != pausedAll { automationsPaused = pausedAll }
                if hideAutomationThreads != hideThreads { hideAutomationThreads = hideThreads }
                if automations != list { automations = list }
                Perf.shared.log("AUTOMATIONS \(list.count)\(pausedAll ? " paused" : "")\(hideThreads ? " hidden" : "")")
            case .automationsChanged(let pausedAll, let hideThreads, let upserted, let removed, let hash):
                automationsHash = hash
                if automationsPaused != pausedAll { automationsPaused = pausedAll }
                if hideAutomationThreads != hideThreads { hideAutomationThreads = hideThreads }
                automations = automations.applying(upserted: upserted, removed: removed)
                Perf.shared.log("AUTOMATIONS changed \(upserted.count), removed \(removed.count): \(automations.count)")
            case .unknown:
                break
            }
        }
        if let t = transcript { flush(&rowsByThread, into: t) }
        if let a = aside { flush(&rowsByThread, into: a) }
        if batch.filter(\.changesCache).count > volatileOnly { saveCacheSoon() }
    }

    // MARK: The cache

    /// What the thread list and composer need to draw before the Mac answers, kept per Mac: the
    /// app opens on the list as it was, and the Mac's answer changes only what differs.
    private struct Cached: Codable {
        var serverProtocol: Int
        var serverName: String?
        var projects: [Project]
        var threads: [ThreadInfo]
        var models: [ModelOption]
        var modes: [String]
        var commands: [String: [SlashCommand]]
        var agents: [AgentOption]?
        var defaults: NewThreadDefaults?
        var automations: [AutomationInfo]?
        var automationsPaused: Bool?
        var hideAutomationThreads: Bool?
        /// `list_hash`: what the list, options and automations above hash to on the Mac.
        var threadsHash: String?
        var optionsHash: String?
        var automationsHash: String?
        var settledMore: [String: Int]?
        var commandsHash: String?
        var commandsWanted: String?
    }

    /// Kept by the Mac's lasting ID and by its address (host and port, never the token): a Mac
    /// whose ID isn't known yet at launch is still found.
    private var cacheFiles: [URL] {
        var keys: [String] = []
        if let macID { keys.append(macID) }
        if let url = URL(string: serverAddress), let host = url.host() { keys.append("\(host)-\(url.port ?? 0)") }
        let dir = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0].appending(path: "macs", directoryHint: .isDirectory)
        return keys.map { key in dir.appending(path: String(key.map { $0.isLetter || $0.isNumber || $0 == "-" || $0 == "." ? $0 : "_" }) + ".json") }
    }

    @ObservationIgnored private var cacheSave: Task<Void, Never>?
    @ObservationIgnored private var cacheSavedAt: ContinuousClock.Instant?
    /// The cache is written at most this often (and at once when the app goes to the background).
    static let cacheEvery: Duration = .seconds(15)

    private func restoreCache() {
        // `YH_PHONE_CACHE=0`: start empty, as a new install does.
        guard ProcessInfo.processInfo.environment["YH_PHONE_CACHE"] != "0", !pairing,
              let data = cacheFiles.lazy.compactMap({ try? Data(contentsOf: $0) }).first else { return }
        let d = JSONDecoder()
        d.keyDecodingStrategy = .convertFromSnakeCase
        guard let c = try? d.decode(Cached.self, from: data) else { return }
        serverProtocol = c.serverProtocol
        if serverName == nil { serverName = c.serverName }
        projects = c.projects
        order = c.threads.map(\.id)
        threads = Dictionary(c.threads.map { ($0.id, $0) }, uniquingKeysWith: { $1 })
        models = c.models
        modes = c.modes
        commands = c.commands
        agents = c.agents ?? []
        defaults = c.defaults ?? NewThreadDefaults()
        automations = c.automations ?? []
        automationsPaused = c.automationsPaused ?? false
        hideAutomationThreads = c.hideAutomationThreads ?? false
        (threadsHash, optionsHash, automationsHash) = (c.threadsHash, c.optionsHash, c.automationsHash)
        settledMore = c.settledMore ?? [:]
        (commandsHash, commandsWanted) = (c.commandsHash, c.commandsWanted)
        Perf.shared.log("CACHE \(displayName): \(c.threads.count) threads")
        selectIfAsked()
    }

    /// Written a moment after a change, at most every `cacheEvery` (a waiting write takes what's
    /// newest then), and `now` when the app goes to the background; off the main thread.
    private func saveCacheSoon(now: Bool = false) {
        guard !pairing, serverProtocol > 0, !cacheFiles.isEmpty else { return }
        if now {
            cacheSave?.cancel()
            cacheSave = nil
            writeCache()
            return
        }
        guard cacheSave == nil else { return }
        let since = cacheSavedAt.map { ContinuousClock.now - $0 } ?? Self.cacheEvery
        let wait = max(.seconds(1), Self.cacheEvery - since)
        cacheSave = Task { @MainActor [weak self] in
            try? await Task.sleep(for: wait)
            guard let self, !Task.isCancelled else { return }
            cacheSave = nil
            writeCache()
        }
    }

    private func writeCache() {
        // One file, by the Mac's lasting ID once it's known (its address only until then).
        guard let file = cacheFiles.first else { return }
        cacheSavedAt = .now
        let c = Cached(serverProtocol: serverProtocol, serverName: serverName, projects: projects,
                       threads: order.compactMap { self.threads[$0] }, models: models, modes: modes, commands: commands, agents: agents, defaults: defaults,
                       automations: automations, automationsPaused: automationsPaused, hideAutomationThreads: hideAutomationThreads,
                       threadsHash: threadsHash, optionsHash: optionsHash, automationsHash: automationsHash, settledMore: settledMore,
                       commandsHash: commandsHash, commandsWanted: commandsWanted)
        Perf.shared.log("CACHE saved \(displayName)")
        Task.detached(priority: .utility) {
            let e = JSONEncoder()
            e.keyEncodingStrategy = .convertToSnakeCase
            guard let data = try? e.encode(c) else { return }
            try? FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try? data.write(to: file, options: .atomic)
        }
    }

    private func model(of thread: String) -> TranscriptModel? {
        if let t = transcript, t.threadID == thread { return t }
        if let a = aside, a.threadID == thread { return a }
        return nil
    }

    /// Row changes gathered from a batch, applied to the transcript as one update.
    private func flush(_ rows: inout [String: [RowModel]], into t: TranscriptModel) {
        if let changed = rows.removeValue(forKey: t.threadID), !changed.isEmpty {
            t.applyChanges(changed)
        }
    }

    private func selectIfAsked() {
        guard let wanted = selectOnLoad else { return }
        if wanted == "active" {
            guard let t = order.lazy.compactMap({ self.threads[$0] }).first(where: \.active) else { return }
            selectOnLoad = nil
            path = [t.id]
            return
        }
        selectOnLoad = nil
        if let t = threads[wanted] ?? threads.values.first(where: { $0.title == wanted }) {
            // `YH_SELECT_DELAY=<s>`: opened that much later, so its timings stand apart from launch's.
            let delay = ProcessInfo.processInfo.environment["YH_SELECT_DELAY"].flatMap(Double.init) ?? 0
            Task { @MainActor in
                try? await Task.sleep(for: .seconds(delay))
                Perf.shared.log("OPEN \(t.title)")
                path = [t.id]
            }
        }
    }
}

/// The open thread's rows: a run of consecutive `seq`s, the newest ones, growing upward as
/// earlier pages are read. Tells its view exactly which rows changed.
@MainActor
final class TranscriptModel {
    enum Update {
        case reload
        case changed(appended: [Int], changed: [Int])
        case prepended(Int)
        /// Rows to measure again with nothing new in them (a diagram in them was drawn).
        case remeasure([Int])
    }

    /// The rows asked when a thread opens (a screen and a little), and when scrolling up.
    static let firstScreen = 40
    static let pageSize = 100

    let threadID: String
    private(set) var rows: [RowModel] = []
    private(set) var firstSeq = 0
    var count = 0
    private(set) var loaded = false
    /// The `saved_rev` of the snapshot the rows came from (`known_rev`); none from a Mac that
    /// sends none, or a thread that held rows not saved yet.
    private(set) var savedRev: Int?
    private var asking = false
    private let askEarlier: (Int) -> Void
    private let resubscribe: () -> Void
    var onUpdate: ((Update) -> Void)?

    init(threadID: String, askEarlier: @escaping (Int) -> Void, resubscribe: @escaping () -> Void) {
        self.threadID = threadID
        self.askEarlier = askEarlier
        self.resubscribe = resubscribe
    }

    var hasEarlier: Bool { loaded && firstSeq > 0 }

    func row(_ seq: Int) -> RowModel? {
        let i = seq - firstSeq
        return rows.indices.contains(i) ? rows[i] : nil
    }

    func resubscribing() {
        asking = false
    }

    /// The rows held up to, for resuming after a reconnect (protocol 5).
    var known: Int? { loaded ? firstSeq + rows.count : nil }

    func applySnapshot(firstSeq: Int, count: Int, rows incoming: [RowModel], savedRev: Int? = nil) {
        self.savedRev = savedRev
        // Resuming: the snapshot starts inside what's held, so only what differs changes.
        let end = self.firstSeq + rows.count
        if loaded, firstSeq >= self.firstSeq, firstSeq <= end, count >= end {
            var appended: [Int] = []
            var changed: [Int] = []
            for row in incoming.sorted(by: { $0.seq < $1.seq }) {
                let i = row.seq - self.firstSeq
                if rows.indices.contains(i) {
                    if !row.row.sameContent(as: rows[i].row) {
                        rows[i] = row
                        changed.append(row.seq)
                    } else if row.rev > rows[i].rev {
                        // Same content, the server's newer number: kept so later changes compare right.
                        rows[i] = row
                    }
                } else if i == rows.count {
                    rows.append(row)
                    appended.append(row.seq)
                }
            }
            self.count = count
            asking = false
            Perf.shared.log("RESUME from \(firstSeq): \(changed.count) changed, \(appended.count) new")
            if !appended.isEmpty || !changed.isEmpty { onUpdate?(.changed(appended: appended, changed: changed)) }
            return
        }
        let rows = incoming
        self.firstSeq = firstSeq
        self.count = count
        self.rows = rows
        loaded = true
        asking = false
        onUpdate?(.reload)
    }

    func applyChanges(_ incoming: [RowModel]) {
        guard loaded else { return }
        var appended: [Int] = []
        var changed: Set<Int> = []
        for row in incoming.sorted(by: { ($0.seq, $0.rev) < ($1.seq, $1.rev) }) {
            let i = row.seq - firstSeq
            if rows.indices.contains(i) {
                if row.rev > rows[i].rev {
                    rows[i] = row
                    if !appended.contains(row.seq) { changed.insert(row.seq) }
                }
            } else if i == rows.count {
                rows.append(row)
                appended.append(row.seq)
            } else if i > rows.count {
                // A gap: rows we never got. Asked again from the rows held (the Mac sends what's
                // missing and what changed), which stay drawn meanwhile.
                resubscribe()
                return
            }
        }
        if !appended.isEmpty || !changed.isEmpty {
            onUpdate?(.changed(appended: appended, changed: changed.sorted()))
        }
    }

    func loadEarlier() {
        guard hasEarlier, !asking else { return }
        asking = true
        askEarlier(firstSeq)
    }

    func applyPage(_ page: [RowModel]) {
        asking = false
        let earlier = page.filter { $0.seq < firstSeq }.sorted { $0.seq < $1.seq }
        guard let last = earlier.last, last.seq == firstSeq - 1 else { return }
        rows.insert(contentsOf: earlier, at: 0)
        firstSeq = earlier[0].seq
        onUpdate?(.prepended(earlier.count))
    }
}
