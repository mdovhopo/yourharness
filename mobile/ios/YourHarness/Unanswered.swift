// The actions sent to a Mac and not answered yet. A connection that drops may take one with it,
// or only its answer: on the next one they're sent again with the same ID, and a Mac with
// `hello.features`' `resend` does each once and gives the first answer again.
import Foundation

struct Unanswered {
    /// Older ones aren't sent again: you've moved on, and may have done it another way since.
    static let resendWithin: TimeInterval = 600
    /// Stop is for the turn you saw: a minute later it may be another one.
    static let stopWithin: TimeInterval = 30

    private var sent: [(id: String, action: FromApp, at: Date)] = []

    var isEmpty: Bool { sent.isEmpty }

    mutating func add(_ action: FromApp, at: Date = .now) {
        guard let id = action.actionID else { return }
        sent.append((id, action, at))
    }

    /// Answered: the action it was.
    mutating func remove(_ id: String) -> FromApp? {
        guard let i = sent.firstIndex(where: { $0.id == id }) else { return nil }
        return sent.remove(at: i).action
    }

    /// On a new connection: what to send again, in the order it was sent, and what's too old for
    /// it, forgotten here. Input to a page is neither: the page has moved on.
    mutating func again(now: Date = .now) -> (send: [FromApp], late: [FromApp]) {
        var send: [FromApp] = [], late: [FromApp] = []
        sent = sent.filter { s in
            let age = now.timeIntervalSince(s.at)
            switch s.action {
            case .browserInput: return false
            case .stop where age > Self.stopWithin, .stopLoop where age > Self.stopWithin: return false
            case _ where age > Self.resendWithin: late.append(s.action); return false
            default: send.append(s.action); return true
            }
        }
        return (send, late)
    }
}
