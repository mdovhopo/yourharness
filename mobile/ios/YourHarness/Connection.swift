// The WebSocket to the Mac. Frames are decoded off the main thread into an inbox without waiting
// on the main thread; a drain off it joins changes to a row that came close together (a reply
// streaming in), prepares the rows left (Markdown parsed once each), and hands the batch over in
// one go, so a burst of changes costs one update.
//
// A Mac can be reached at several addresses (its Wi‑Fi one, its Tailscale one): each connect
// tries them all at once and keeps the first that answers, so the phone finds its Mac at home
// and away alike.
//
// A socket that looks open isn't always (out of coverage, the Mac asleep, a route that died): it's
// pinged every 20 s and on every network change, and given up on when no pong comes in 2.5 s or a
// send fails. In the background it's closed (the Mac stops writing to a phone that can't read) and
// opened again at once on return: with the list's hash and `known_rev` that costs a few bytes.

import Foundation
import UIKit

@MainActor
final class Connection {
    enum State: Equatable {
        case connecting
        case connected
        case waiting(reason: String, retryIn: Int)
    }

    var onState: (State) -> Void = { _ in }
    var onMessages: ([ToApp]) -> Void = { _ in }

    private(set) var url: URL
    /// Other hosts the Mac answers at, tried alongside `url`'s.
    var hosts: [String] = []
    /// The host the open connection went to.
    private(set) var host: String?
    private var task: URLSessionWebSocketTask?
    /// Tries still going, before one answers; the rest are dropped when one does.
    private var trying: [URLSessionWebSocketTask] = []
    private var lastError: Error?
    /// Bumped on every new socket, so a closed one's late callbacks are dropped.
    private var generation = 0
    private var failures = 0
    /// Frames read, waiting to be drained into a batch (filled off the main thread).
    private let inbox = Inbox()
    /// Closed while the app is in the background: no tries until `resume`.
    private var suspended = false
    /// The ping waiting on its pong, and the keepalive loop.
    private var pingDeadline: Task<Void, Never>?
    private var keepalive: Task<Void, Never>?
    /// A Mac not on screen tries again at most this often (every 8 s for the one shown).
    var backoffCap = 8

    static let pingEvery: Duration = .seconds(20)
    static let pongWithin: Duration = .milliseconds(2500)

    init(url: URL) {
        self.url = url
    }

    func connect(to url: URL? = nil) {
        if let url { self.url = url }
        dropAll()
        generation += 1
        suspended = false
        open()
    }

    /// Is the socket still there? Connected: a ping, the socket given up on without its pong in
    /// time. Not connected: tried now, not at the end of its wait (back on screen, a network change).
    func check() {
        guard !suspended else { return }
        guard let task else {
            guard trying.isEmpty else { return }
            Perf.shared.log("CONNECT now (was waiting)")
            failures = 0
            generation += 1
            open()
            return
        }
        guard pingDeadline == nil else { return }
        let generation = generation
        let asked = ContinuousClock.now
        task.sendPing { [weak self] error in
            Task { @MainActor in self?.ponged(task, generation, error, after: ContinuousClock.now - asked) }
        }
        pingDeadline = Task { [weak self] in
            try? await Task.sleep(for: Connection.pongWithin)
            guard !Task.isCancelled, let self else { return }
            pingDeadline = nil
            Perf.shared.log("PING no pong in 2.5 s: reconnecting")
            failed(URLError(.timedOut), task, generation)
        }
    }

    private func ponged(_ task: URLSessionWebSocketTask, _ generation: Int, _ error: Error?, after: Duration) {
        guard generation == self.generation, task === self.task else { return }
        pingDeadline?.cancel()
        pingDeadline = nil
        if let error {
            failed(error, task, generation)
        } else if after > .milliseconds(500) {
            Perf.shared.log("PING pong after \(after)")
        }
    }

    /// The app went to the background: the socket closed (its close frame given a moment to go
    /// out), nothing tried again until `resume`.
    func suspend() {
        guard !suspended else { return }
        suspended = true
        let id = UIApplication.shared.beginBackgroundTask(withName: "Close the connection to the Mac")
        generation += 1
        dropAll()
        onState(.waiting(reason: "Paused", retryIn: 0))
        Task { @MainActor in
            try? await Task.sleep(for: .seconds(1))
            UIApplication.shared.endBackgroundTask(id)
        }
    }

    /// Back on screen: connected again at once.
    func resume() {
        guard suspended else { return check() }
        failures = 0
        connect()
    }

    /// `url` at each host it may be reached at, its own first.
    var candidates: [URL] {
        var seen: Set<String> = []
        return ([url.host() ?? ""] + hosts).compactMap { h in
            guard !h.isEmpty, seen.insert(h).inserted else { return nil }
            var c = URLComponents(url: url, resolvingAgainstBaseURL: false)
            c?.host = h
            return c?.url
        }
    }

    /// `url` asking for what the Mac sends as one Zstandard stream (`zstd`); a Mac without it
    /// ignores the ask. Off with the `zstdOff` default, for comparing.
    /// `resume`: the stream held from the last connection, asked for again.
    nonisolated static func asking(_ url: URL, resume: [URLQueryItem] = []) -> URL {
        guard !UserDefaults.standard.bool(forKey: "zstdOff"), var c = URLComponents(url: url, resolvingAgainstBaseURL: false) else { return url }
        if !(c.queryItems ?? []).contains(ZstdStream.query) {
            c.queryItems = (c.queryItems ?? []) + [ZstdStream.query]
        }
        c.queryItems = (c.queryItems ?? []).filter { $0.name != "zstream" && $0.name != "zat" } + resume
        return c.url ?? url
    }

    /// The zstd stream of the last connection, for the next (`ZstdHeld`).
    private let zstdHeld = ZstdHeld()

    private func dropAll() {
        pingDeadline?.cancel()
        pingDeadline = nil
        keepalive?.cancel()
        keepalive = nil
        task?.cancel(with: .goingAway, reason: nil)
        task = nil
        trying.forEach { $0.cancel(with: .goingAway, reason: nil) }
        trying = []
    }

    /// Where it connects next time (a pairing code swapped for the token it earned).
    func retarget(_ url: URL) {
        self.url = url
    }

    /// Closed for good (the Mac removed from the list): late callbacks and retries dropped.
    func close() {
        generation += 1
        dropAll()
    }

    /// A send that fails gives the socket up: it isn't there any more.
    func send(_ message: FromApp) {
        guard let task else { return }
        let generation = generation
        task.send(.string(message.json)) { [weak self] error in
            guard let error else { return }
            Task { @MainActor in self?.failed(error, task, generation) }
        }
    }

    private func open() {
        let generation = generation
        onState(.connecting)
        lastError = nil
        let inbox = inbox
        let deliver: @Sendable ([Inbox.Item]) -> Void = { [weak self] batch in
            Task { @MainActor in self?.deliver(batch) }
        }
        let zstdHeld = zstdHeld
        let resume = zstdHeld.query
        for url in candidates {
            let task = URLSession.shared.webSocketTask(with: Connection.asking(url, resume: resume))
            task.maximumMessageSize = 64 << 20
            trying.append(task)
            task.resume()
            Task.detached { [weak self] in
                // Feature `zstd`: this socket's stream, read in order here: the one the Mac names
                // first (`zstream`), taken up again or new.
                var zstd: ZstdStream?
                var streamID: String?
                do {
                    while true {
                        let frame = try await task.receive()
                        switch frame {
                        case .string(let s):
                            if let (id, resumed) = Connection.zstream(s) {
                                streamID = id
                                zstd = resumed ? zstdHeld.take(id) : ZstdStream()
                                guard zstd != nil else { streamID = nil; throw URLError(.cannotDecodeContentData) }
                                continue
                            }
                            // Decoded here; handed over in batches, never waiting on the main thread.
                            inbox.add(Incoming.decode(Data(s.utf8)), from: task, generation: generation, deliver: deliver)
                        case .data(let d):
                            if zstd == nil { zstd = ZstdStream() }
                            guard let messages = zstd?.messages(d) else { streamID = nil; throw URLError(.cannotDecodeContentData) }
                            for m in messages {
                                inbox.add(Incoming.decode(m), from: task, generation: generation, deliver: deliver)
                            }
                        @unknown default: continue
                        }
                    }
                } catch {
                    // Read to its end: kept for the next connection (if this one won).
                    zstdHeld.keep(zstd, id: streamID, from: task)
                    await self?.failed(error, task, generation)
                }
            }
        }
    }

    /// The Mac's first frame on a zstd connection: which stream follows, and whether it's the one
    /// held. Nil for any other text frame.
    nonisolated static func zstream(_ text: String) -> (id: String, resumed: Bool)? {
        guard text.hasPrefix(#"{"type":"zstream""#),
              let o = try? JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any],
              let id = o["id"] as? String else { return nil }
        return (id, o["resumed"] as? Bool ?? false)
    }

    /// A drained batch: what came on the socket that's the one (the first to answer of those
    /// tried) handed over at once.
    private func deliver(_ batch: [Inbox.Item]) {
        var messages: [ToApp] = []
        for item in batch {
            guard item.generation == generation else { continue }
            // The first to answer wins; the others are let go.
            if task == nil, let i = trying.firstIndex(where: { $0 === item.from }) {
                trying.remove(at: i)
                trying.forEach { $0.cancel(with: .goingAway, reason: nil) }
                trying = []
                task = item.from
                host = item.from.originalRequest?.url?.host()
                zstdHeld.own(item.from)
            }
            guard task === item.from else { continue }
            if case .hello = item.message {
                failures = 0
                onState(.connected)
                startKeepalive(generation)
            }
            messages.append(item.message)
        }
        if !messages.isEmpty { onMessages(messages) }
    }

    /// A ping every `pingEvery` while this socket is the one.
    private func startKeepalive(_ generation: Int) {
        keepalive?.cancel()
        keepalive = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: Connection.pingEvery)
                guard !Task.isCancelled, let self, generation == self.generation, task != nil else { return }
                check()
            }
        }
    }

    private func failed(_ error: Error, _ from: URLSessionWebSocketTask, _ generation: Int) {
        guard generation == self.generation, !suspended else { return }
        Perf.shared.log("CONNECT \(from.originalRequest?.url?.host() ?? "?") failed: \((error as NSError).domain) \((error as NSError).code) \(error.localizedDescription)")
        if let i = trying.firstIndex(where: { $0 === from }) {
            // One of several tries: wait for the rest. A refusal says more than a host not there.
            trying.remove(at: i)
            if lastError == nil || Connection.describe(error).contains("refused") { lastError = error }
            guard trying.isEmpty else { return }
        } else if task !== from {
            return
        }
        let error = task === from ? error : (lastError ?? error)
        if task === from {
            // Given up on (no pong, a failed send): let it go, so a half-open socket doesn't linger.
            from.cancel(with: .goingAway, reason: nil)
            pingDeadline?.cancel()
            pingDeadline = nil
            keepalive?.cancel()
            keepalive = nil
        }
        task = nil
        host = nil
        failures += 1
        // The Mac refused it (a token it no longer knows): asking every few seconds won't change
        // that; a minute apart until it's paired again.
        let refused = (error as NSError).domain == NSURLErrorDomain && (error as NSError).code == NSURLErrorBadServerResponse
        let delay = refused ? 60 : min(backoffCap, 1 << min(failures - 1, 6))
        onState(.waiting(reason: Connection.describe(error), retryIn: delay))
        Task { [weak self] in
            try? await Task.sleep(for: .seconds(delay))
            guard let self, generation == self.generation else { return }
            open()
        }
    }

    /// Frames read and not drained yet. Filled by the receive loops, drained on a queue of its own:
    /// changes to a row joined (`Incoming.coalesced`), rows prepared, the batch handed over.
    final class Inbox: @unchecked Sendable {
        struct Item: @unchecked Sendable {
            let message: ToApp
            let from: URLSessionWebSocketTask
            let generation: Int
        }
        private let lock = NSLock()
        private var waiting: [(Incoming, URLSessionWebSocketTask, Int)] = []
        private var draining = false
        /// Replies as last had, for text added to them (touched only on `queue`).
        private var shadow = PatchShadow()
        private let queue = DispatchQueue(label: "connection inbox", qos: .userInitiated)

        func add(_ incoming: Incoming, from: URLSessionWebSocketTask, generation: Int, deliver: @escaping @Sendable ([Item]) -> Void) {
            lock.lock()
            waiting.append((incoming, from, generation))
            let start = !draining
            draining = true
            lock.unlock()
            guard start else { return }
            queue.async { [self] in drain(deliver) }
        }

        private func drain(_ deliver: @escaping @Sendable ([Item]) -> Void) {
            lock.lock()
            let taken = waiting
            waiting = []
            draining = false
            lock.unlock()
            guard !taken.isEmpty else { return }
            let byKey = Dictionary(taken.map { (ObjectIdentifier($0.1), ($0.1, $0.2)) }, uniquingKeysWith: { $1 })
            let joined = Incoming.coalesced(shadow.apply(taken.map { ($0.0, ObjectIdentifier($0.1)) }))
            deliver(joined.map { incoming, key in
                let (from, generation) = byKey[key]!
                return Item(message: incoming.message, from: from, generation: generation)
            })
        }
    }

    private static func describe(_ error: Error) -> String {
        let e = error as NSError
        if e.domain == NSURLErrorDomain {
            switch e.code {
            case NSURLErrorCannotConnectToHost, NSURLErrorNetworkConnectionLost: return "Can't reach the Mac"
            case NSURLErrorTimedOut: return "The Mac didn't answer"
            case NSURLErrorBadServerResponse: return "The Mac refused the connection"
            default: break
            }
        }
        if e.domain == NSPOSIXErrorDomain, e.code == 57 { return "Disconnected" }
        return e.localizedDescription
    }
}
