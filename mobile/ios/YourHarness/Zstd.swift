// Feature `zstd`: the phone asks for what the Mac sends as one Zstandard stream (`codec=zstd` on the
// connection). It comes as binary frames, each the next piece of that stream, inflating to one or
// more messages with a newline after each. One decoder for the connection: it keeps what came
// before (up to 128 MB of window; the Mac uses 8), which is where repeats cost almost nothing.
// A Mac without the feature ignores the ask and sends text frames as before.

import Foundation

final class ZstdStream: @unchecked Sendable {
    private let dctx: OpaquePointer
    private var buffer = [UInt8](repeating: 0, count: 1 << 16)
    /// How much it inflated: sent back as `zat` to take the stream up again.
    private(set) var total = 0

    /// The query item that asks for it.
    static let query = URLQueryItem(name: "codec", value: "zstd")

    init?() {
        guard let d = ZSTD_createDCtx() else { return nil }
        ZSTD_DCtx_setParameter(d, ZSTD_d_windowLogMax, 27)
        dctx = d
    }

    deinit { ZSTD_freeDCtx(dctx) }

    /// A frame inflated; nil when it doesn't (the connection is given up on).
    func inflate(_ frame: Data) -> Data? {
        var out = Data()
        let dctx = dctx
        let ok = frame.withUnsafeBytes { (src: UnsafeRawBufferPointer) -> Bool in
            var input = ZSTD_inBuffer(src: src.baseAddress, size: src.count, pos: 0)
            while true {
                let (status, made, room) = buffer.withUnsafeMutableBytes { dst -> (Int, Int, Int) in
                    var output = ZSTD_outBuffer(dst: dst.baseAddress, size: dst.count, pos: 0)
                    let status = ZSTD_decompressStream(dctx, &output, &input)
                    return (status, output.pos, dst.count)
                }
                if ZSTD_isError(status) != 0 { return false }
                if made > 0 { buffer.withUnsafeBytes { out.append($0.bindMemory(to: UInt8.self).baseAddress!, count: made) } }
                total += made
                // Done once all of it went in and the decoder had room to spare.
                if input.pos == input.size && made < room { return true }
            }
        }
        return ok ? out : nil
    }

    /// A frame's messages: inflated, split at newlines.
    func messages(_ frame: Data) -> [Data]? {
        guard let all = inflate(frame) else { return nil }
        return all.split(separator: 0x0A, omittingEmptySubsequences: true).map { Data($0) }
    }
}

/// The stream of the connection that ended (`zstream` in the Mac's first frame), kept so the next
/// connection takes it up again (`?zstream=<id>&zat=<inflated>`): what was sent before, the list
/// and the open thread, then costs little. Handed over only once its connection's reading ended,
/// and only by the connection that won, so two never decode with one.
final class ZstdHeld: @unchecked Sendable {
    private let lock = NSLock()
    private var stream: ZstdStream?
    private var id: String?
    private var owner: ObjectIdentifier?

    /// The query items that ask for it back, when one is held.
    var query: [URLQueryItem] {
        lock.withLock {
            guard let stream, let id else { return [] }
            return [URLQueryItem(name: "zstream", value: id), URLQueryItem(name: "zat", value: String(stream.total))]
        }
    }

    /// The connection whose stream is kept when it ends.
    func own(_ task: AnyObject) {
        lock.withLock { owner = ObjectIdentifier(task) }
    }

    /// A connection's stream, as it ended: kept when it's the one that won.
    func keep(_ stream: ZstdStream?, id: String?, from task: AnyObject) {
        lock.withLock {
            guard owner == ObjectIdentifier(task) else { return }
            (self.stream, self.id, owner) = (id == nil ? nil : stream, id, nil)
        }
    }

    /// The stream `id`, taken for a connection the Mac took it up again on; nil when it isn't
    /// the one held.
    func take(_ id: String) -> ZstdStream? {
        lock.withLock {
            guard self.id == id, let stream else { return nil }
            (self.stream, self.id) = (nil, nil)
            return stream
        }
    }

    func forget() {
        lock.withLock { (stream, id) = (nil, nil) }
    }
}
