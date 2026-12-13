//! Feature `zstd`: what the Mac sends a phone that asks for it (`?codec=zstd` on its connection),
//! as one Zstandard stream for the whole connection, flushed at the end of each frame: binary
//! frames, each the next piece of the stream, inflating to one or more messages, a newline after
//! each (JSON never holds a raw one). Against permessage-deflate's 32 KB window this one remembers
//! 8 MB, so a row, a thread or a command seen earlier in the connection costs a few bytes when it
//! comes again, and several messages of a tick share one frame. What the phone sends stays as it
//! was (permessage-deflate, answered as before). `YH_PHONES_ZSTD=0` turns it off for a run.

use zstd::stream::raw::{CParameter, Encoder, InBuffer, Operation, OutBuffer};

/// What a phone puts in its connection's query to ask for it.
pub const QUERY: &str = "codec=zstd";

/// 8 MB: what both ends keep of what went before. The phone's decoder allows up to 2^27.
pub const WINDOW_LOG: u32 = 23;

/// Compression level and table sizes: a higher level finds longer matches; the tables are held
/// down so a connection's encoder stays ~11 MB with its window (a stock level 19 holds ~90 MB).
const LEVEL: i32 = 15;
const TABLE_LOG: u32 = 18;

/// Off for this run (`YH_PHONES_ZSTD=0`).
/// How long what waits for a zstd client is held so what follows shares its frame
/// (`YH_PHONES_LINGER_MS`, 0 for none).
pub fn linger() -> std::time::Duration {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    std::time::Duration::from_millis(*MS.get_or_init(|| std::env::var("YH_PHONES_LINGER_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(300)))
}

pub fn switched_off() -> bool {
    std::env::var("YH_PHONES_ZSTD").is_ok_and(|v| v == "0")
}

/// Whether a connection's query asks for it.
pub fn asked(query: &str) -> bool {
    query.split('&').any(|kv| kv == QUERY)
}

pub struct Zstd {
    enc: Encoder<'static>,
}

impl Zstd {
    pub fn new() -> Result<Self, String> {
        let mut enc = Encoder::new(LEVEL).map_err(|e| e.to_string())?;
        for p in [CParameter::WindowLog(WINDOW_LOG), CParameter::HashLog(TABLE_LOG), CParameter::ChainLog(TABLE_LOG), CParameter::ChecksumFlag(false), CParameter::ContentSizeFlag(false)] {
            enc.set_parameter(p).map_err(|e| e.to_string())?;
        }
        Ok(Zstd { enc })
    }

    /// Messages as the next piece of the stream, flushed: everything in them can be read from it
    /// and what came before.
    pub fn compress<'a>(&mut self, messages: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
        let mut out: Vec<u8> = Vec::with_capacity(1024);
        let put = |enc: &mut Encoder<'static>, data: &[u8], out: &mut Vec<u8>| {
            let mut input = InBuffer::around(data);
            while input.pos() < data.len() {
                let room = zstd::zstd_safe::CCtx::out_size().max(data.len() - input.pos());
                let start = out.len();
                out.resize(start + room, 0);
                let mut o = OutBuffer::around(&mut out[start..]);
                enc.run(&mut input, &mut o).expect("zstd never fails on memory it was given");
                let wrote = o.pos();
                out.truncate(start + wrote);
            }
        };
        for m in messages {
            put(&mut self.enc, m, &mut out);
            put(&mut self.enc, b"\n", &mut out);
        }
        loop {
            let start = out.len();
            out.resize(start + zstd::zstd_safe::CCtx::out_size(), 0);
            let mut o = OutBuffer::around(&mut out[start..]);
            let left = self.enc.flush(&mut o).expect("zstd never fails on memory it was given");
            let wrote = o.pos();
            out.truncate(start + wrote);
            if left == 0 {
                break;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The phone's side, as `Connection.swift` reads it: one decoder for the connection, each
    /// frame inflated to what it holds, split at newlines.
    fn inflate(d: &mut zstd::stream::raw::Decoder<'static>, frame: &[u8]) -> Vec<String> {
        let mut out = vec![0u8; 1 << 20];
        let mut input = InBuffer::around(frame);
        let mut got = vec![];
        loop {
            let mut o = OutBuffer::around(&mut out[..]);
            d.run(&mut input, &mut o).unwrap();
            let n = o.pos();
            got.extend_from_slice(&out[..n]);
            if input.pos() == frame.len() && n < out.len() {
                break;
            }
        }
        String::from_utf8(got).unwrap().split_terminator('\n').map(str::to_string).collect()
    }

    #[test]
    fn frames_inflate_to_their_messages_and_repeats_cost_little() {
        let mut z = Zstd::new().unwrap();
        let mut d = zstd::stream::raw::Decoder::new().unwrap();
        d.set_parameter(zstd::stream::raw::DParameter::WindowLogMax(27)).unwrap();
        let row = format!(r#"{{"type":"rows_changed","rows":[{{"text":"{}"}}]}}"#, (0..3000).map(|i| format!("w{} ", i * 7919 % 10007)).collect::<String>());
        let first = z.compress([row.as_bytes()]);
        assert_eq!(inflate(&mut d, &first), vec![row.clone()]);
        // 40 KB later, the same row again: deflate's window has lost it, this one hasn't.
        let filler: String = (0..40_000).map(|i| char::from(b'a' + ((i * 7 + i / 13) % 26) as u8)).collect();
        let f = z.compress([filler.as_bytes(), b"{\"type\":\"live\"}"]);
        assert_eq!(inflate(&mut d, &f), vec![filler, "{\"type\":\"live\"}".to_string()]);
        let again = z.compress([row.as_bytes()]);
        assert!(again.len() < 64, "{} bytes for a repeat", again.len());
        assert_eq!(inflate(&mut d, &again), vec![row]);
        // Big, incompressible.
        let noise: String = (0..300_000u32).map(|i| char::from(b'!' + ((i.wrapping_mul(2_654_435_761) >> 13) % 90) as u8)).collect();
        assert_eq!(inflate(&mut d, &z.compress([noise.as_bytes()])), vec![noise]);
    }

    #[test]
    fn the_query_asks_for_it() {
        assert!(asked("token=abc&codec=zstd"));
        assert!(asked("codec=zstd"));
        assert!(!asked("token=abc&codec=zstdx"));
        assert!(!asked(""));
    }
}
