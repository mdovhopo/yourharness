//! permessage-deflate (RFC 7692) for phones that offer it: the phone's `URLSessionWebSocketTask`
//! offers it on every connect and speaks it on its own, so every installed phone gets it once the
//! Mac answers. One deflate stream each way per connection, the server's kept across messages (a
//! row streamed again costs only what's new in it). The local socket never uses it.
//! `YH_PHONES_DEFLATE=0`, or the setting `phonesDeflate` set to false, turns it off.

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

/// What's answered to an offer: the phone resets its own stream after each message (they're
/// small), the server keeps its own.
pub const ANSWER: &str = "permessage-deflate; client_no_context_takeover";

/// The end of a sync flush, which the RFC leaves off each message.
const TAIL: [u8; 4] = [0, 0, 0xff, 0xff];

/// Whether a `Sec-WebSocket-Extensions` header's values offer permessage-deflate.
pub fn offered<'a>(values: impl IntoIterator<Item = &'a str>) -> bool {
    values.into_iter().flat_map(|v| v.split(',')).any(|offer| offer.split(';').next().is_some_and(|name| name.trim().eq_ignore_ascii_case("permessage-deflate")))
}

/// Off for this run (`YH_PHONES_DEFLATE=0`).
pub fn switched_off() -> bool {
    std::env::var("YH_PHONES_DEFLATE").is_ok_and(|v| v == "0")
}

pub struct Deflate {
    out: Compress,
    inp: Decompress,
}

impl Default for Deflate {
    fn default() -> Self {
        Deflate { out: Compress::new(Compression::new(3), false), inp: Decompress::new(false) }
    }
}

impl Deflate {
    /// A message as it goes on the wire: deflated in the connection's stream, flushed, its tail
    /// left off.
    pub fn compress(&mut self, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() / 4 + 64);
        let start = self.out.total_in();
        loop {
            if out.capacity() - out.len() < 64 {
                out.reserve(out.capacity().max(1024));
            }
            let before = (self.out.total_in(), out.len());
            self.out.compress_vec(&data[(self.out.total_in() - start) as usize..], &mut out, FlushCompress::Sync).expect("deflate never fails on memory it was given");
            let all_in = (self.out.total_in() - start) as usize == data.len();
            // Done once everything went in and the flush didn't run out of room.
            if (all_in && out.len() < out.capacity()) || before == (self.out.total_in(), out.len()) {
                break;
            }
        }
        if out.ends_with(&TAIL) {
            out.truncate(out.len() - TAIL.len());
        }
        out
    }

    /// A compressed message from the client, inflated; at most `limit` bytes.
    pub fn decompress(&mut self, data: &[u8], limit: usize) -> Result<Vec<u8>, String> {
        let mut input = Vec::with_capacity(data.len() + TAIL.len());
        input.extend_from_slice(data);
        input.extend_from_slice(&TAIL);
        let mut out = Vec::with_capacity((data.len() * 4).clamp(64, limit.max(64)));
        let start = self.inp.total_in();
        loop {
            if out.len() == out.capacity() {
                if out.len() >= limit {
                    return Err("a message bigger than allowed".into());
                }
                out.reserve(out.len().max(4096));
            }
            let before = (self.inp.total_in(), out.len());
            let status = self.inp.decompress_vec(&input[(self.inp.total_in() - start) as usize..], &mut out, FlushDecompress::Sync).map_err(|e| format!("a compressed message that doesn't inflate: {e}"))?;
            if status == Status::StreamEnd {
                // The client ended its stream (a final block): the next message starts a new one.
                self.inp.reset(false);
                break;
            }
            let all_in = (self.inp.total_in() - start) as usize == input.len();
            if (all_in && out.len() < out.capacity()) || before == (self.inp.total_in(), out.len()) {
                break;
            }
        }
        if out.len() > limit {
            return Err("a message bigger than allowed".into());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_are_read_as_the_rfc_writes_them() {
        assert!(offered(["permessage-deflate"]));
        assert!(offered(["permessage-deflate; client_max_window_bits"]));
        assert!(offered(["x-webkit-deflate-frame, Permessage-Deflate ; server_no_context_takeover"]));
        assert!(!offered(["permessage-unknown"]));
        assert!(!offered([]));
    }

    /// Both ends' streams over several messages, as Python's zlib (the bench's phone) and
    /// URLSession see them: raw deflate, the tail added back before inflating.
    #[test]
    fn the_stream_carries_across_messages() {
        let (mut server, mut client) = (Deflate::default(), Deflate::default());
        let row = format!(r#"{{"type":"rows_changed","rows":[{{"text":"{}"}}]}}"#, "streamed words ".repeat(700));
        let first = server.compress(row.as_bytes());
        let longer = row.replace("words ", "words, more ");
        let second = server.compress(longer.as_bytes());
        assert!(first.len() < row.len() / 10, "{} of {}", first.len(), row.len());
        assert_eq!(client.decompress(&first, 1 << 20).unwrap(), row.as_bytes());
        assert_eq!(client.decompress(&second, 1 << 20).unwrap(), longer.as_bytes());
        // Something that doesn't compress, bigger than any first guess of room.
        let noise: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let packed = server.compress(&noise);
        assert_eq!(client.decompress(&packed, 1 << 20).unwrap(), noise);
        assert!(client.decompress(&server.compress(&noise), 1000).is_err(), "over the limit");
    }
}
