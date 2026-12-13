// The bottom of a thread: what waits on you (a tool to allow, a plan, Claude's question, an MCP
// server's question), your queued messages, what Claude left running, what the run is doing, the thread's model, effort
// and mode, and the field you type in (with pictures). Actions go to the Mac as its own buttons
// would take them; the rows they cause arrive like any others.

import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

struct ComposerBar: View {
    let threadID: String
    @Environment(Store.self) private var store
    @Binding var draft: String
    @Binding var images: [OutgoingAttachment]
    /// The side chat's sheet, which `/btw` opens.
    @Binding var showsAside: Bool

    private var live: Live? { store.live }
    private var running: Bool { live?.running ?? store.threads[threadID]?.isRunning ?? false }
    /// Only Claude takes a message into the turn under way; Antigravity's wait for its end.
    private var steers: Bool { store.threads[threadID]?.agent == nil }
    /// While it works, Send queues for the turn's end: the Mac's setting, or an agent that
    /// can't be steered.
    private var queues: Bool { !steers || store.queueWhileWorking }
    private var prompt: String {
        guard running else { return "Message" }
        return queues ? "Message (sent once \(steers ? "Claude is" : "it's") done)" : "Message (waits for Claude's step)"
    }
    /// Long-press Send while Claude works: what Send doesn't do (protocol 15).
    private var alternate: MessageField.Alternate? {
        guard running, steers, store.serverProtocol >= 15 else { return nil }
        return queues
            ? .init(label: "Steer Into the Turn", systemImage: "arrow.turn.down.right") { send(timing: "steer") }
            : .init(label: "Queue for the Turn's End", systemImage: "clock") { send(timing: "queue") }
    }

    var body: some View {
        VStack(spacing: 8) {
            if let request = live?.requests.first {
                RequestCard(request: request, count: live?.requests.count ?? 1, threadID: threadID)
                    .id(request.id)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }
            if let question = live?.questions.first {
                MCPQuestionCard(question: question, threadID: threadID)
                    .id(question.id)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }
            ForEach(live?.queue ?? []) { queued in
                QueuedRow(queued: queued, threadID: threadID)
            }
            if let loop = live?.loop {
                LoopCard(loop: loop, running: running, threadID: threadID)
            }
            if let jobs = live?.jobs, !jobs.isEmpty {
                JobsCard(jobs: jobs)
            }
            if running {
                StatusLine(activity: live?.activity, tokens: live?.contextTokens, window: live?.contextWindow)
            }
            // The field stays while reconnecting (send shows a spinner): a reconnect moves nothing.
            if store.serverProtocol != 1 {
                if let typing { Suggestions(typing: typing, threadID: threadID, draft: $draft) }
                MessageField(draft: $draft, images: $images, prompt: prompt,
                             running: running, thread: threadID, sendSymbol: running && queues ? "clock" : "arrow.up",
                             alternate: alternate, send: { send() }, stop: { store.stop(threadID) })
            } else {
                Text(store.serverProtocol == 1 ? "Read-only: this server doesn't take actions." : "Connecting to your Mac…")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 6)
            }
        }
        .padding(.horizontal, 12)
        .padding(.top, 8)
        .padding(.bottom, 6)
        .animation(.snappy(duration: 0.25), value: live?.requests.first?.id)
        .animation(.snappy(duration: 0.25), value: live?.questions.first?.id)
        .sensoryFeedback(.impact(weight: .light), trigger: running)
        .onChange(of: store.returnedDraft?.text) { _, text in
            if let returned = store.returnedDraft, returned.thread == threadID, let text, draft.isEmpty {
                draft = text
                store.returnedDraft = nil
            }
        }
        // A demo recording pressing Send (Demo.swift).
        .onChange(of: Demo.shared.sendTick) { if !draft.isEmpty || !images.isEmpty { send() } }
    }

    /// `/btw <question>` goes to the side chat, which opens; the rest to the Mac as typed, with
    /// `timing` (`steer`, `queue`) or as the Mac's setting says.
    private func send(timing: String? = nil) {
        let text = draft.trimmingCharacters(in: .whitespacesAndNewlines)
        if images.isEmpty, store.serverProtocol >= 5, text == "/btw" || text.hasPrefix("/btw ") {
            let question = String(text.dropFirst(4)).trimmingCharacters(in: .whitespaces)
            if !question.isEmpty { store.askAside(question, in: threadID) }
            showsAside = true
        } else {
            store.send(draft, to: threadID, images: images, timing: timing)
        }
        draft = ""
        images = []
    }

    /// What's being typed that the composer can finish: a command at the start, or a file
    /// after `@`.
    private var typing: Suggestions.Typing? {
        guard store.serverProtocol >= 5 else { return nil }
        if draft.hasPrefix("/"), !draft.contains(where: \.isWhitespace) { return .command(String(draft.dropFirst())) }
        guard let last = draft.split(separator: " ", omittingEmptySubsequences: false).last, last.hasPrefix("@"), !last.contains("\n") else { return nil }
        return .file(String(last.dropFirst()))
    }
}

/// Where a message is written, in a thread and in New Thread alike: the pictures and files waiting
/// to go with it, Attach (pictures, and any file where the Mac takes `uploads`), the field with
/// voice input, and Send (Stop while Claude works and nothing's typed).
struct MessageField: View {
    @Binding var draft: String
    @Binding var images: [OutgoingAttachment]
    /// What the empty field says when nobody's dictating.
    let prompt: String
    var running = false
    /// The thread it's for (its project's words help the Mac's voice model); nil in New Thread.
    var thread: String?
    var lines: ClosedRange<Int> = 1...6
    /// The keyboard up on it as it shows (New Thread).
    var autofocus = false
    /// Send's symbol: a clock when it queues.
    var sendSymbol = "arrow.up"
    /// Another way to send, on a long press of Send (steer or queue while Claude works).
    struct Alternate {
        let label: String
        let systemImage: String
        let action: () -> Void
    }
    var alternate: Alternate? = nil
    let send: () -> Void
    var stop: () -> Void = {}
    @Environment(Store.self) private var store
    @FocusState private var focused: Bool
    @State private var picked: [PhotosPickerItem] = []
    @State private var choosingPhotos = false
    @State private var choosingFiles = false
    @State private var dictation = Dictation()
    /// What was in the field when dictation started: what's heard goes after it.
    @State private var beforeDictation = ""
    /// Settings → Voice Input: the iPhone's own model, or the Mac's.
    @AppStorage("dictation.engine") private var dictationEngine = Dictation.Engine.phone

    private var empty: Bool { draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && images.isEmpty }

    var body: some View {
        VStack(spacing: 8) {
            if !images.isEmpty { attachments }
            field
        }
        .onAppear { if autofocus { focused = true } }
        .onChange(of: picked) { _, items in
            guard !items.isEmpty else { return }
            picked = []
            Task {
                for item in items {
                    if let data = try? await item.loadTransferable(type: Data.self), let image = OutgoingAttachment.prepared(data) {
                        images.append(image)
                    }
                }
            }
        }
        .photosPicker(isPresented: $choosingPhotos, selection: $picked, maxSelectionCount: 4, matching: .images)
        .fileImporter(isPresented: $choosingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            switch result {
            case .success(let urls): attach(urls)
            case .failure(let error): store.actionError = error.localizedDescription
            }
        }
        // `YH_PHONE_ATTACH_FILE=<path>[:<path>]`: files attached as Choose Files would (tests).
        .task {
            guard let paths = ProcessInfo.processInfo.environment["YH_PHONE_ATTACH_FILE"] else { return }
            // After New Thread has put back what waited with its draft.
            try? await Task.sleep(for: .seconds(1))
            guard images.isEmpty else { return }
            attach(paths.split(separator: ":").map { URL(fileURLWithPath: String($0)) })
        }
    }

    /// Files picked in Files: pictures go as pictures (Claude sees them inline), the rest whole,
    /// up to what the Mac takes in one message.
    private func attach(_ urls: [URL]) {
        var total = images.reduce(0) { $0 + $1.data.count }
        for url in urls {
            let scoped = url.startAccessingSecurityScopedResource()
            defer { if scoped { url.stopAccessingSecurityScopedResource() } }
            let name = url.lastPathComponent
            guard let data = try? Data(contentsOf: url, options: .mappedIfSafe) else {
                store.actionError = "\(name) couldn't be read. Folders can't be attached."
                continue
            }
            let type = UTType(filenameExtension: url.pathExtension)
            let attachment = type?.conforms(to: .image) == true ? OutgoingAttachment.prepared(data) ?? OutgoingAttachment.file(name, data, type) : OutgoingAttachment.file(name, data, type)
            guard total + attachment.data.count <= OutgoingAttachment.maxBytes else {
                store.actionError = "\(name) is too big: files can be up to \(OutgoingAttachment.maxBytes >> 20) MB together."
                continue
            }
            total += attachment.data.count
            images.append(attachment)
            Perf.shared.log("ATTACH \(attachment.isPicture ? "picture" : "file") \(name) \(attachment.data.count) B")
        }
    }

    /// Pictures and files waiting to go with the message.
    private var attachments: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(Array(images.enumerated()), id: \.offset) { i, image in
                    ZStack(alignment: .topTrailing) {
                        if let name = image.name {
                            FileChip(name: name, bytes: image.data.count)
                        } else if let ui = UIImage(data: image.data) {
                            Image(uiImage: ui).resizable().scaledToFill().frame(width: 56, height: 56).clipShape(.rect(cornerRadius: 10))
                        }
                        Button {
                            images.remove(at: i)
                        } label: {
                            Image(systemName: "xmark.circle.fill").symbolRenderingMode(.palette).foregroundStyle(.white, .black.opacity(0.6))
                        }
                        .offset(x: 6, y: -6)
                        .accessibilityLabel(image.name.map { "Remove \($0)" } ?? "Remove picture")
                    }
                }
            }
            .padding(.top, 6)
            .padding(.horizontal, 4)
        }
    }

    private var field: some View {
        HStack(alignment: .bottom, spacing: 8) {
            if store.offersUploads {
                // Any file: a menu of where from. Pictures from Files go as pictures too.
                Menu {
                    Button("Photo Library", systemImage: "photo.on.rectangle") { choosingPhotos = true }
                    Button("Choose Files", systemImage: "folder") { choosingFiles = true }
                } label: {
                    Image(systemName: "paperclip")
                        .font(.system(size: 16, weight: .medium))
                        .frame(width: 38, height: 38)
                }
                .buttonStyle(.glass)
                .buttonBorderShape(.circle)
                .accessibilityLabel("Attach")
            } else if store.offersControl {
                PhotosPicker(selection: $picked, maxSelectionCount: 4, matching: .images) {
                    Image(systemName: "photo.on.rectangle")
                        .font(.system(size: 16, weight: .medium))
                        .frame(width: 38, height: 38)
                }
                .buttonStyle(.glass)
                .buttonBorderShape(.circle)
                .accessibilityLabel("Attach pictures")
            }
            HStack(alignment: .bottom, spacing: 4) {
                TextField(listening ? "Listening…" : dictation.state == .transcribing ? "Writing out on your Mac…" : dictation.state == .preparing ? "Getting dictation ready…" : prompt, text: $draft, axis: .vertical)
                    .lineLimit(lines)
                    .focused($focused)
                    .submitLabel(.send)
                    .padding(.vertical, 9)
                // Voice input, always here: tap to dictate into the field, tap again to stop.
                Button {
                    if !listening { beforeDictation = draft.trimmingCharacters(in: .whitespacesAndNewlines) }
                    dictation.toggle(mac: mac)
                } label: {
                    Group {
                        if busyDictating {
                            ProgressView().controlSize(.small)
                        } else {
                            Image(systemName: listening ? "waveform" : "mic")
                                .font(.system(size: 16, weight: .medium))
                                .foregroundStyle(listening ? Color.red : Color.secondary)
                                .symbolEffect(.variableColor.iterative, isActive: listening)
                        }
                    }
                    .frame(width: 32, height: 36)
                    .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .disabled(busyDictating)
                .accessibilityLabel(listening ? "Stop dictating" : busyDictating ? "Writing out" : "Dictate")
            }
            .padding(.leading, 14)
            .padding(.trailing, 6)
            .glassEffect(.regular.interactive(), in: .rect(cornerRadius: 20))
            if empty, running {
                Button {
                    stop()
                } label: {
                    Image(systemName: "stop.fill")
                        .font(.system(size: 15, weight: .semibold))
                        .frame(width: 38, height: 38)
                }
                .buttonStyle(.glass)
                .buttonBorderShape(.circle)
                .accessibilityLabel("Stop")
            } else {
                Button {
                    // Dictating to the Mac: stopping writes it out; the words land in the field to send.
                    if listening, dictation.toMac {
                        dictation.stop()
                        return
                    }
                    dictation.stop()
                    send()
                } label: {
                    Group {
                        if store.canAct {
                            Image(systemName: sendSymbol).font(.system(size: 16, weight: .bold))
                        } else {
                            ProgressView().controlSize(.small)
                        }
                    }
                    .frame(width: 38, height: 38)
                }
                .buttonStyle(.glassProminent)
                .buttonBorderShape(.circle)
                .disabled(empty || !store.canAct)
                .accessibilityLabel(store.canAct ? (sendSymbol == "clock" ? "Queue" : "Send") : "Connecting to your Mac")
                .contextMenu {
                    if let alternate, !empty, store.canAct {
                        Button(alternate.label, systemImage: alternate.systemImage) {
                            dictation.stop()
                            alternate.action()
                        }
                    }
                }
            }
        }
        .sensoryFeedback(.start, trigger: listening)
        .onChange(of: dictation.transcript) { _, heard in
            guard !heard.isEmpty else { return }
            draft = beforeDictation.isEmpty ? heard : beforeDictation + " " + heard
        }
        .onChange(of: dictation.state) { _, state in
            if case .unavailable(let why) = state { store.actionError = why }
        }
        // `YH_PHONE_DICTATE_FILE=<audio>`: a recording's words written into the field, as dictating them would.
        .task {
            guard let path = ProcessInfo.processInfo.environment["YH_PHONE_DICTATE_FILE"] else { return }
            try? await Task.sleep(for: .seconds(2))
            try? await Task.sleep(for: .seconds(3))
            let (engine, heard) = await dictation.transcribe(file: URL(fileURLWithPath: path), mac: mac)
            switch heard {
            case .success(let text):
                Perf.shared.log("PHONE dictated (\(engine)): \(text)")
                draft = text
            case .failure(let why):
                Perf.shared.log("PHONE dictation failed (\(engine)): \(why.message)")
            }
        }
    }

    private var listening: Bool { dictation.state == .listening }
    private var busyDictating: Bool { dictation.state == .preparing || dictation.state == .transcribing }

    /// Where the Mac writes what's said out, when Settings says so and this Mac can.
    private var mac: Dictation.Mac? {
        // `YH_PHONE_DICTATION=mac|phone` (test runs) over Settings.
        let engine = ProcessInfo.processInfo.environment["YH_PHONE_DICTATION"].flatMap(Dictation.Engine.init(rawValue:)) ?? dictationEngine
        guard engine == .mac, store.transcribesOnMac else { return nil }
        let (store, thread) = (store, thread)
        return { await store.transcribe($0, thread: thread) }
    }
}

/// Commands or files matching what's typed, above the field; a tap writes it in.
struct Suggestions: View {
    enum Typing: Equatable {
        case command(String)
        case file(String)
    }

    let typing: Typing
    let threadID: String
    @Binding var draft: String
    @Environment(Store.self) private var store

    var body: some View {
        let items = self.items
        if !items.isEmpty {
            ScrollView {
                VStack(spacing: 0) {
                    ForEach(items, id: \.insert) { item in
                        Button {
                            choose(item.insert)
                        } label: {
                            HStack(alignment: .firstTextBaseline, spacing: 8) {
                                Image(systemName: item.icon).font(.footnote).foregroundStyle(.secondary).frame(width: 18)
                                VStack(alignment: .leading, spacing: 1) {
                                    HStack(spacing: 4) {
                                        Text(item.title).font(.body.monospaced()).lineLimit(1)
                                        if let hint = item.hint { Text(hint).font(.footnote).foregroundStyle(.tertiary).lineLimit(1) }
                                    }
                                    if let detail = item.detail {
                                        Text(detail).font(.footnote).foregroundStyle(.secondary).lineLimit(2)
                                    }
                                }
                                Spacer(minLength: 0)
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7)
                            .contentShape(.rect)
                        }
                        .buttonStyle(.plain)
                        if item.insert != items.last?.insert { Divider().padding(.leading, 38) }
                    }
                }
            }
            .scrollBounceBehavior(.basedOnSize)
            .frame(maxHeight: 220)
            .fixedSize(horizontal: false, vertical: true)
            .glassEffect(in: .rect(cornerRadius: 18))
            .transition(.opacity)
        }
        Color.clear.frame(height: 0)
            .task(id: typing) {
                if case .command = typing { store.wantCommands() }
                guard case .file(let query) = typing else { return }
                try? await Task.sleep(for: .milliseconds(150))
                guard !Task.isCancelled else { return }
                store.findFiles(query, in: threadID)
            }
            .onChange(of: items.count) { _, n in
                if n > 0 { Perf.shared.log("SUGGEST \(n): \(items.prefix(3).map(\.title).joined(separator: ", "))") }
            }
    }

    private struct Item {
        let insert: String
        let title: String
        var hint: String?
        var detail: String?
        let icon: String
    }

    private var items: [Item] {
        switch typing {
        case .command(let typed):
            let all = store.commands(for: threadID)
            let starts = all.filter { $0.name.lowercased().hasPrefix(typed.lowercased()) }
            let within = typed.isEmpty ? [] : all.filter { !$0.name.lowercased().hasPrefix(typed.lowercased()) && $0.name.localizedCaseInsensitiveContains(typed) }
            return (starts + within).prefix(30).map {
                Item(insert: "/\($0.name) ", title: "/\($0.name)", hint: $0.hint?.nilIfEmpty, detail: $0.description?.nilIfEmpty, icon: "command")
            }
        case .file(let typed):
            guard let found = store.fileMatches, found.thread == threadID, found.query == typed else { return [] }
            return found.files.map {
                let name = ($0 as NSString).lastPathComponent
                let folder = ($0 as NSString).deletingLastPathComponent
                return Item(insert: "@\($0) ", title: name, detail: folder.isEmpty ? nil : folder, icon: $0.hasSuffix("/") ? "folder" : "doc")
            }
        }
    }

    private func choose(_ insert: String) {
        switch typing {
        case .command: draft = insert
        case .file:
            var words = draft.split(separator: " ", omittingEmptySubsequences: false).map(String.init)
            words.removeLast()
            draft = (words + [insert]).joined(separator: " ")
        }
    }
}

/// A file waiting to go with a message: its kind's symbol, name and size.
struct FileChip: View {
    let name: String
    let bytes: Int

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: Self.symbol(for: name))
                .font(.system(size: 20))
                .foregroundStyle(.secondary)
            VStack(alignment: .leading, spacing: 1) {
                Text(name).font(.footnote.weight(.medium)).lineLimit(1).truncationMode(.middle)
                Text(bytes.formatted(.byteCount(style: .file))).font(.caption2).foregroundStyle(.secondary)
            }
        }
        .padding(.horizontal, 10)
        .frame(maxWidth: 180, minHeight: 56, maxHeight: 56, alignment: .leading)
        .background(.fill.tertiary, in: .rect(cornerRadius: 10))
        .accessibilityElement(children: .combine)
    }

    static func symbol(for name: String) -> String {
        let type = UTType(filenameExtension: (name as NSString).pathExtension)
        if type?.conforms(to: .pdf) == true { return "doc.richtext" }
        if type?.conforms(to: .audio) == true { return "waveform" }
        if type?.conforms(to: .movie) == true { return "film" }
        if type?.conforms(to: .archive) == true { return "doc.zipper" }
        if type?.conforms(to: .spreadsheet) == true { return "tablecells" }
        if type?.conforms(to: .sourceCode) == true || type?.conforms(to: .json) == true { return "chevron.left.forwardslash.chevron.right" }
        if type?.conforms(to: .text) == true { return "doc.text" }
        return "doc"
    }
}

extension OutgoingAttachment {
    /// The most one message carries, all together (the Mac's `MAX_UPLOAD_BYTES`).
    static let maxBytes = 40 << 20

    /// Any file, whole, under its name.
    static func file(_ name: String, _ data: Data, _ type: UTType?) -> OutgoingAttachment {
        OutgoingAttachment(mediaType: type?.preferredMIMEType ?? "application/octet-stream", data: data, name: name)
    }

    /// A picture as it goes to the Mac: at most 1600 points on its longer side, JPEG.
    static func prepared(_ data: Data) -> OutgoingAttachment? {
        guard let image = UIImage(data: data) else { return nil }
        let longest = max(image.size.width, image.size.height)
        let scale = min(1, 1600 / max(longest, 1))
        let size = CGSize(width: (image.size.width * scale).rounded(), height: (image.size.height * scale).rounded())
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        let resized = UIGraphicsImageRenderer(size: size, format: format).image { _ in image.draw(in: CGRect(origin: .zero, size: size)) }
        guard let jpeg = resized.jpegData(compressionQuality: 0.8) else { return nil }
        return OutgoingAttachment(mediaType: "image/jpeg", data: jpeg)
    }
}

/// The thread's model and effort, and its project's permission mode, as the Mac's pickers set
/// them: a menu in the navigation bar, each setting a submenu showing what it is now. A thread on
/// another agent (Antigravity) lists that agent's models, and has no effort.
struct ThreadSettings: View {
    let threadID: String
    @Environment(Store.self) private var store

    private var thread: ThreadInfo? { store.threads[threadID] }
    private var models: [ModelOption] { store.models(for: thread?.agent) }
    private var model: ModelOption? { models.first { $0.id == thread?.model } }

    /// What shows under the title: provider only (model and effort stay inside this menu).
    @MainActor static func summary(_ thread: ThreadInfo?, store: Store) -> String? {
        guard let thread else { return nil }
        return Brand.providerLabel(thread.agent, store: store)
    }

    /// The model a thread with none runs, by name, as the Mac picks it: Claude's from the Mac's
    /// Settings ("Default (Opus)"), another agent's own ("Default (Gemini 3 Pro)"); else "Default".
    @MainActor static func defaultName(agent: String?, store: Store) -> String {
        guard let agent else {
            guard let id = store.defaults.model, id != "default" else { return "Default" }
            return "Default (\(store.models.first { $0.id == id }?.name ?? short(id)))"
        }
        guard let option = store.agents.first(where: { $0.id == agent }), let id = option.defaultModel else { return "Default" }
        return "Default (\(option.models.first { $0.id == id }?.name ?? id))"
    }

    /// The effort a thread with none runs, as the Mac's Settings have it ("Default (High)").
    @MainActor static func defaultEffortName(store: Store) -> String {
        store.defaults.effort.map { "Default (\(effortName($0)))" } ?? "Default"
    }

    var body: some View {
        Menu {
            Menu {
                Picker("Model", selection: Binding(get: { thread?.model ?? "" }, set: { store.setModel($0.isEmpty ? nil : $0, of: threadID) })) {
                    ModelChoices(models: models, defaultName: Self.defaultName(agent: thread?.agent, store: store))
                }
            } label: {
                Label("Model", systemImage: "sparkles")
                Text(model?.name ?? thread?.model.map(Self.short) ?? Self.defaultName(agent: thread?.agent, store: store))
            }
            if thread?.agent == nil {
                let efforts = model?.efforts ?? ["low", "medium", "high", "xhigh", "max"]
                Menu {
                    Picker("Effort", selection: Binding(get: { thread?.effort ?? "" }, set: { store.setEffort($0.isEmpty ? nil : $0, of: threadID) })) {
                        Text(Self.defaultEffortName(store: store)).tag("")
                        ForEach(efforts, id: \.self) { e in Text(Self.effortName(e)).tag(e) }
                    }
                } label: {
                    Label("Effort", systemImage: "gauge.with.dots.needle.33percent")
                    Text(thread?.effort.map(Self.effortName) ?? Self.defaultEffortName(store: store))
                }
            }
            let mode = store.project(of: threadID)?.mode ?? "auto"
            Menu {
                Picker("Permissions", selection: Binding(get: { mode }, set: { store.setMode($0, of: threadID) })) {
                    ForEach(store.modes.isEmpty ? ["auto", "ask", "acceptEdits", "plan", "bypass"] : store.modes, id: \.self) { m in
                        Text(Self.modeName(m)).tag(m)
                    }
                }
            } label: {
                Label("Permissions", systemImage: "shield")
                Text(Self.modeName(mode))
            }
        } label: {
            Image(systemName: "slider.horizontal.3")
        }
        .accessibilityLabel("Thread settings")
    }

    static func short(_ model: String) -> String { model.replacingOccurrences(of: "claude-", with: "").capitalized }
}

/// A model picker's choices: Default, the models by alias, then Claude's full versions apart.
struct ModelChoices: View {
    let models: [ModelOption]
    var defaultName = "Default"

    var body: some View {
        Text(defaultName).tag("")
        ForEach(models.filter { !$0.id.hasPrefix("claude-") && $0.id != "default" }) { m in Text(m.name).tag(m.id) }
        if models.contains(where: { $0.id.hasPrefix("claude-") }) {
            Section("Versions") {
                ForEach(models.filter { $0.id.hasPrefix("claude-") }) { m in Text(m.name).tag(m.id) }
            }
        }
    }
}

extension ThreadSettings {

    static func effortName(_ e: String) -> String {
        switch e {
        case "low": "Low"
        case "medium": "Medium"
        case "high": "High"
        case "xhigh": "Extra High"
        case "max": "Max"
        default: e.capitalized
        }
    }

    static func modeName(_ m: String) -> String {
        switch m {
        case "auto": "Auto"
        case "ask", "default": "Ask"
        case "acceptEdits": "Accept Edits"
        case "plan": "Plan"
        case "bypass", "bypassPermissions": "Bypass"
        default: m
        }
    }
}

/// What the run is doing, and how full the context is.
struct StatusLine: View {
    let activity: String?
    let tokens: Int?
    let window: Int?

    var body: some View {
        HStack(spacing: 8) {
            ProgressView().controlSize(.small)
            Text(activity ?? "Working…")
                .font(.footnote)
                .foregroundStyle(.secondary)
                .lineLimit(1)
            Spacer(minLength: 0)
            if let tokens, let window, window > 0 {
                Text("\(min(100, tokens * 100 / window))% context")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(.tertiary)
            }
        }
        .padding(.horizontal, 6)
        .accessibilityElement(children: .combine)
    }
}

/// The thread's `/loop` (protocol 14), as the Mac's Loop strip shows it: alive and waiting for
/// its next tick, counting down to it (the clock ticks here, only while on screen), and Stop.
private struct LoopCard: View {
    let loop: LoopInfo
    let running: Bool
    let threadID: String
    @Environment(Store.self) private var store

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: "repeat")
                .font(.footnote)
                .foregroundStyle(.tint)
                .frame(width: 18)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 4) {
                    Text("Loop").font(.subheadline.weight(.medium))
                    if running {
                        Text("· running now").font(.subheadline).foregroundStyle(.secondary)
                    } else if let at = loop.nextAt, at > Date().timeIntervalSince1970 {
                        Text("· next run in").font(.subheadline).foregroundStyle(.secondary)
                        Text(Date(timeIntervalSince1970: at), style: .timer)
                            .font(.subheadline.monospacedDigit())
                            .foregroundStyle(.secondary)
                    } else {
                        Text("· waiting").font(.subheadline).foregroundStyle(.secondary)
                    }
                }
                if let detail = loop.detail, !detail.isEmpty {
                    Text(detail).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            Spacer(minLength: 0)
            Button("Stop") { store.stopLoop(threadID) }
                .font(.footnote)
                .buttonStyle(.borderless)
                .accessibilityHint("Ends the loop; your next message resumes the session")
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .glassEffect(in: .rect(cornerRadius: 16))
        .accessibilityElement(children: .combine)
    }
}

/// What Claude left running, as the Mac's strip above its composer shows it: each sub-agent
/// with what it's doing (its own commands as a count), then the thread's commands and watches,
/// each with a clock. The clocks tick here, so the Mac sends nothing while they just run.
private struct JobsCard: View {
    let jobs: [Job]
    @State private var expanded = false

    /// The ones shown before "N more".
    private static let folded = 3

    private var shown: [Job] { jobs.filter { $0.agent == nil } }

    var body: some View {
        let rows = shown
        VStack(alignment: .leading, spacing: 8) {
            ForEach(expanded ? rows : Array(rows.prefix(Self.folded))) { job in
                JobRow(job: job, commands: jobs.count { $0.agent == job.id })
            }
            if rows.count > Self.folded {
                Button(expanded ? "Show Less" : "\(rows.count - Self.folded) More Running") {
                    withAnimation(.snappy(duration: 0.25)) { expanded.toggle() }
                }
                .font(.footnote)
                .buttonStyle(.borderless)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .glassEffect(in: .rect(cornerRadius: 16))
    }
}

private struct JobRow: View {
    let job: Job
    /// Commands this sub-agent started that still run.
    let commands: Int

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 10) {
            Image(systemName: symbol)
                .font(.footnote)
                .foregroundStyle(.secondary)
                .frame(width: 18)
            VStack(alignment: .leading, spacing: 1) {
                Text(job.description).font(.subheadline).lineLimit(1)
                if let detail {
                    Text(detail).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            Spacer(minLength: 0)
            // Ticks by itself, only while on screen.
            Text(Date(timeIntervalSince1970: job.startedAt), style: .timer)
                .font(.caption.monospacedDigit())
                .foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
        .accessibilityLabel("\(kindName): \(job.description)\(detail.map { ", \($0)" } ?? "")")
    }

    private var symbol: String {
        switch job.kind {
        case "agent": "person.2"
        case "watch": "eye"
        default: job.background == true ? "terminal" : "hourglass"
        }
    }

    private var kindName: String {
        switch job.kind {
        case "agent": "Sub-agent"
        case "watch": "Watch"
        default: job.background == true ? "Background command" : "Command"
        }
    }

    private var detail: String? {
        let theirs = commands == 0 ? nil : commands == 1 ? "1 command of its own" : "\(commands) commands of its own"
        let parts = [job.lastLine, theirs].compactMap { $0 }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }
}

/// Your message waiting for Claude's current step.
private struct QueuedRow: View {
    let queued: Queued
    let threadID: String
    @Environment(Store.self) private var store

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "clock").foregroundStyle(.secondary)
            Text(queued.text).font(.subheadline).lineLimit(2)
            Spacer(minLength: 0)
            Button("Send Now", systemImage: "bolt.fill") { store.sendNow(queued, in: threadID) }
                .labelStyle(.iconOnly)
                .accessibilityLabel("Send now")
            Button("Remove", systemImage: "xmark") { store.withdraw(queued, in: threadID) }
                .labelStyle(.iconOnly)
                .foregroundStyle(.secondary)
        }
        .buttonStyle(.borderless)
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .glassEffect(in: .rect(cornerRadius: 16))
    }
}

/// A card's frame: thick enough to read over the transcript scrolling beneath it.
private struct CardFrame<Content: View>: View {
    let title: String
    let symbol: String
    var trailing: String?
    @ViewBuilder let content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .firstTextBaseline) {
                Label(title, systemImage: symbol).font(.headline)
                Spacer()
                if let trailing { Text(trailing).font(.caption).foregroundStyle(.secondary) }
            }
            content
        }
        .padding(16)
        .background(.thickMaterial, in: .rect(cornerRadius: 22))
        .shadow(color: .black.opacity(0.12), radius: 14, y: 4)
    }
}

/// Buttons sharing a card's width equally.
@MainActor @ViewBuilder private func choice(_ title: String, prominent: Bool, disabled: Bool = false, action: @escaping () -> Void) -> some View {
    if prominent {
        Button(action: action) { Text(title).fontWeight(.semibold).frame(maxWidth: .infinity) }
            .buttonStyle(.glassProminent)
            .disabled(disabled)
    } else {
        Button(action: action) { Text(title).frame(maxWidth: .infinity) }
            .buttonStyle(.glass)
            .disabled(disabled)
    }
}

/// Markdown inline (bold, code, links), headings as bold lines: enough for a plan in a card.
private func inlineMarkdown(_ s: String) -> AttributedString {
    let lines = s.split(separator: "\n", omittingEmptySubsequences: false).map { line -> String in
        let trimmed = line.drop { $0 == "#" }
        guard trimmed.count < line.count, trimmed.first == " " else { return String(line) }
        return "**\(trimmed.trimmingCharacters(in: .whitespaces))**"
    }
    let text = lines.joined(separator: "\n")
    return (try? AttributedString(markdown: text, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))) ?? AttributedString(text)
}

/// A request waiting on you, as the Mac's card shows it: a tool to allow, Claude's question, a plan.
struct RequestCard: View {
    let request: Request
    let count: Int
    let threadID: String

    var body: some View {
        Group {
            switch request.tool {
            case "AskUserQuestion": QuestionCard(request: request, count: count, threadID: threadID)
            case "ExitPlanMode": PlanCard(request: request, count: count, threadID: threadID)
            default: PermissionCard(request: request, count: count, threadID: threadID)
            }
        }
        .sensoryFeedback(.warning, trigger: request.id)
    }
}

/// A tool to allow or deny.
private struct PermissionCard: View {
    let request: Request
    let count: Int
    let threadID: String
    @Environment(Store.self) private var store

    var body: some View {
        CardFrame(title: "Allow \(ToolSummary.displayName(request.tool))?", symbol: "hand.raised", trailing: count > 1 ? "1 of \(count)" : nil) {
            VStack(alignment: .leading, spacing: 6) {
                let target = ToolSummary.target(tool: request.tool, input: request.input)
                if !request.description.isEmpty, !(target?.hasSuffix(request.description) ?? false) {
                    Text(request.description).font(.subheadline).lineLimit(3)
                }
                if let target {
                    Text(target)
                        .font(.footnote.monospaced())
                        .foregroundStyle(.secondary)
                        .lineLimit(4)
                        .padding(8)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(.quaternary.opacity(0.5), in: .rect(cornerRadius: 8))
                }
            }
            HStack(spacing: 10) {
                choice("Deny", prominent: false) { store.respond(request, allow: false, in: threadID) }
                choice("Allow", prominent: true) { store.respond(request, allow: true, in: threadID) }
            }
            .controlSize(.large)
        }
    }
}

/// One of Claude's questions, as `AskUserQuestion` asks it.
struct AskedQuestion: Identifiable {
    let id: Int
    let question: String
    let header: String?
    let multi: Bool
    let options: [(label: String, description: String?)]

    static func parse(_ input: String) -> [AskedQuestion] {
        guard let object = (try? JSONSerialization.jsonObject(with: Data(input.utf8))) as? [String: Any],
              let list = object["questions"] as? [[String: Any]] else { return [] }
        return list.enumerated().compactMap { i, q in
            guard let question = q["question"] as? String else { return nil }
            let options: [(label: String, description: String?)] = (q["options"] as? [[String: Any]] ?? []).compactMap { o in
                guard let label = o["label"] as? String else { return nil }
                let description = (o["description"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines)
                return (label, description.flatMap { $0.isEmpty || $0.caseInsensitiveCompare(label) == .orderedSame ? nil : $0 })
            }
            return AskedQuestion(id: i, question: question, header: q["header"] as? String, multi: q["multiSelect"] as? Bool ?? false, options: options)
        }
    }

    /// Each question's text, and its options chosen (in their order) and what was written, joined.
    static func answers(_ questions: [AskedQuestion], chosen: [Int: Set<Int>], written: [Int: String]) -> [String: String] {
        var out: [String: String] = [:]
        for q in questions {
            var parts = chosen[q.id, default: []].sorted().compactMap { q.options.indices.contains($0) ? q.options[$0].label : nil }
            let other = (written[q.id] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            if !other.isEmpty { parts.append(other) }
            out[q.question] = parts.joined(separator: ", ")
        }
        return out
    }
}

/// Claude asks: pick options (one, or several where it allows) or write your own answer;
/// Answer once every question has one, or Skip.
private struct QuestionCard: View {
    let request: Request
    let count: Int
    let threadID: String
    @Environment(Store.self) private var store
    @State private var chosen: [Int: Set<Int>] = [:]
    @State private var written: [Int: String] = [:]

    var body: some View {
        let questions = AskedQuestion.parse(request.input)
        CardFrame(title: questions.count > 1 ? "Claude asks \(questions.count) questions" : "Claude asks", symbol: "questionmark.bubble", trailing: count > 1 ? "1 of \(count)" : nil) {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    ForEach(questions) { q in question(q) }
                }
            }
            .frame(maxHeight: 300)
            .scrollBounceBehavior(.basedOnSize)
            HStack(spacing: 10) {
                choice("Skip", prominent: false) { store.skip(request, in: threadID) }
                choice("Answer", prominent: true, disabled: !questions.allSatisfy(answered)) {
                    store.answer(request, answers: AskedQuestion.answers(questions, chosen: chosen, written: written), in: threadID)
                }
            }
            .controlSize(.large)
        }
    }

    @ViewBuilder private func question(_ q: AskedQuestion) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            if let header = q.header {
                Text(header.uppercased()).font(.caption2.weight(.semibold)).foregroundStyle(.secondary)
            }
            Text(q.question).font(.subheadline.weight(.semibold))
            ForEach(Array(q.options.enumerated()), id: \.offset) { oi, option in
                let on = chosen[q.id, default: []].contains(oi)
                Button {
                    toggle(q, oi)
                } label: {
                    HStack(alignment: .top, spacing: 10) {
                        Marker(on: on, multi: q.multi).padding(.top, 1)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(option.label).font(.subheadline)
                            if let d = option.description { Text(d).font(.caption).foregroundStyle(.secondary) }
                        }
                        Spacer(minLength: 0)
                    }
                    .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(on ? .isSelected : [])
            }
            TextField(q.options.isEmpty ? "Your answer" : "Or write your own", text: Binding(
                get: { written[q.id] ?? "" },
                set: { text in
                    written[q.id] = text
                    // A written answer replaces a single choice.
                    if !q.multi, !text.trimmingCharacters(in: .whitespaces).isEmpty { chosen[q.id] = [] }
                }), axis: .vertical)
                .font(.subheadline)
                .lineLimit(1...3)
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .background(.quaternary.opacity(0.5), in: .rect(cornerRadius: 10))
        }
    }

    private func toggle(_ q: AskedQuestion, _ option: Int) {
        var set = chosen[q.id, default: []]
        if q.multi {
            if set.contains(option) { set.remove(option) } else { set.insert(option) }
        } else {
            set = set.contains(option) ? [] : [option]
            written[q.id] = ""
        }
        chosen[q.id] = set
    }

    private func answered(_ q: AskedQuestion) -> Bool {
        !chosen[q.id, default: []].isEmpty || !(written[q.id] ?? "").trimmingCharacters(in: .whitespaces).isEmpty
    }
}

/// An option's mark: a circle for one choice, a box for several; filled when chosen.
private struct Marker: View {
    let on: Bool
    let multi: Bool

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: multi ? 5 : 10, style: .continuous)
        ZStack {
            shape.fill(on ? Color.accentColor : Color.clear)
            shape.strokeBorder(on ? Color.accentColor : Color(uiColor: .tertiaryLabel), lineWidth: 1.5)
            if on {
                Image(systemName: "checkmark").font(.system(size: 11, weight: .bold)).foregroundStyle(.white)
            }
        }
        .frame(width: 20, height: 20)
    }
}

/// Claude's plan: approve it into a permission mode (which becomes the project's), or keep
/// planning with what to change.
private struct PlanCard: View {
    let request: Request
    let count: Int
    let threadID: String
    @Environment(Store.self) private var store
    @State private var feedback = ""

    private var plan: String {
        let object = (try? JSONSerialization.jsonObject(with: Data(request.input.utf8))) as? [String: Any]
        return object?["plan"] as? String ?? request.description
    }

    /// Auto when the thread's model can use it, else Accept Edits.
    private var recommended: String {
        let model = store.models(for: store.threads[threadID]?.agent).first { $0.id == store.threads[threadID]?.model }
        return (model?.auto ?? true) ? "auto" : "acceptEdits"
    }

    var body: some View {
        CardFrame(title: "Plan ready", symbol: "list.bullet.clipboard", trailing: count > 1 ? "1 of \(count)" : nil) {
            ScrollView {
                Text(inlineMarkdown(plan))
                    .font(.subheadline)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .textSelection(.enabled)
            }
            .frame(maxHeight: 220)
            .scrollBounceBehavior(.basedOnSize)
            TextField("Feedback for Claude (optional)", text: $feedback, axis: .vertical)
                .font(.subheadline)
                .lineLimit(1...3)
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .background(.quaternary.opacity(0.5), in: .rect(cornerRadius: 10))
            HStack(spacing: 10) {
                choice("Keep Planning", prominent: false) { store.keepPlanning(request, feedback: feedback, in: threadID) }
                Menu {
                    Button("Approve, Auto") { store.approvePlan(request, mode: "auto", feedback: feedback, in: threadID) }
                    Button("Approve, Accept Edits") { store.approvePlan(request, mode: "acceptEdits", feedback: feedback, in: threadID) }
                    Button("Approve, Ask") { store.approvePlan(request, mode: "ask", feedback: feedback, in: threadID) }
                } label: {
                    Text("Approve").fontWeight(.semibold).frame(maxWidth: .infinity)
                } primaryAction: {
                    store.approvePlan(request, mode: recommended, feedback: feedback, in: threadID)
                }
                .buttonStyle(.glassProminent)
            }
            .controlSize(.large)
        }
    }
}

/// An MCP server's question mid-call: a form accepted with its defaults, or a page to visit.
private struct MCPQuestionCard: View {
    let question: MCPQuestion
    let threadID: String
    @Environment(Store.self) private var store

    var body: some View {
        CardFrame(title: "\(question.server) asks", symbol: "questionmark.bubble") {
            Text(question.message).font(.subheadline)
            if question.mode == "url", let url = question.url.flatMap(URL.init(string:)) {
                Link(destination: url) {
                    Label(url.host() ?? "Open the page", systemImage: "safari")
                        .font(.footnote)
                }
            }
            HStack(spacing: 10) {
                choice("Decline", prominent: false) { store.answerQuestion(question, accept: false, in: threadID) }
                choice(question.mode == "url" ? "Done" : "Accept", prominent: true) { store.answerQuestion(question, accept: true, in: threadID) }
            }
            .controlSize(.large)
        }
    }
}

extension String {
    var nilIfEmpty: String? { isEmpty ? nil : self }
}
