// Feature `zstd`: the phone asks for what the Mac sends as one Zstandard stream (`codec=zstd` on the
// connection). It comes as binary frames, each the next piece of that stream, inflating to one or
// more messages with a newline after each. One decoder for the connection: it keeps what came
// before (up to 128 MB of window; the Mac uses 8), which is where repeats cost almost nothing.
// A Mac without the feature ignores the ask and sends text frames as before.

import Foundation

final class ZstdStream {
    private let dctx: OpaquePointer
    private var buffer = [UInt8](repeating: 0, count: 1 << 16)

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
