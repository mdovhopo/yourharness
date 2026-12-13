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

/// How long what waits for a zstd client is held so what follows shares its frame
/// (`YH_PHONES_LINGER_MS`, 0 for none).
pub fn linger() -> std::time::Duration {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    std::time::Duration::from_millis(*MS.get_or_init(|| std::env::var("YH_PHONES_LINGER_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(300)))
}

/// Off for this run (`YH_PHONES_ZSTD=0`).
pub fn switched_off() -> bool {
    std::env::var("YH_PHONES_ZSTD").is_ok_and(|v| v == "0")
}

/// Whether a connection's query asks for it.
pub fn asked(query: &str) -> bool {
    query.split('&').any(|kv| kv == QUERY)
}

/// A stream to take up again (`zstream=<id>&zat=<bytes>` in the query): the one the phone held
/// on its last connection, and how much of it the phone inflated.
pub fn resume(query: &str) -> Option<(u64, u64)> {
    let param = |name: &str| query.split('&').find_map(|kv| kv.strip_prefix(name).and_then(|v| v.strip_prefix('=')));
    Some((u64::from_str_radix(param("zstream")?, 16).ok()?, param("zat")?.parse().ok()?))
}

pub struct Zstd {
    enc: Encoder<'static>,
    /// Which stream this is, for taking it up again on the phone's next connection.
    pub id: u64,
    /// How much went in: what the phone has inflated once it read every frame.
    pub total: u64,
}

impl Zstd {
    pub fn new() -> Result<Self, String> {
        let mut enc = Encoder::new(LEVEL).map_err(|e| e.to_string())?;
        for p in [CParameter::WindowLog(WINDOW_LOG), CParameter::HashLog(TABLE_LOG), CParameter::ChainLog(TABLE_LOG), CParameter::ChecksumFlag(false), CParameter::ContentSizeFlag(false)] {
            enc.set_parameter(p).map_err(|e| e.to_string())?;
        }
        let mut id = [0u8; 8];
        getrandom::getrandom(&mut id).map_err(|e| e.to_string())?;
        Ok(Zstd { enc, id: u64::from_le_bytes(id).max(1), total: 0 })
    }

    /// What goes first on a connection, as a text frame outside the stream: which stream follows
    /// and whether it's the one the phone holds (`resumed`) or a new one.
    pub fn announce(&self, resumed: bool) -> String {
        serde_json::to_string(&yh_proto::ToApp::Zstream { id: format!("{:016x}", self.id), resumed }).expect("messages serialize")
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
            self.total += m.len() as u64 + 1;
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

/// Streams of connections that ended, kept a while so a phone coming back takes its own up
/// again: what it held then costs little now (the list, the thread it had open). Only when the
/// phone read all of it (`zat` is what went in) and it's the same phone.
#[derive(Default)]
pub struct Parking(std::sync::Mutex<Vec<(Zstd, Option<String>, std::time::Instant)>>);

/// How many are kept (each holds its 8 MB window), and for how long.
const PARKED: usize = 4;
const PARKED_FOR: std::time::Duration = std::time::Duration::from_secs(600);

impl Parking {
    pub fn park(&self, z: Zstd, device: Option<String>) {
        let mut p = self.0.lock().unwrap();
        p.retain(|(_, _, at)| at.elapsed() < PARKED_FOR);
        p.push((z, device, std::time::Instant::now()));
        while p.len() > PARKED {
            p.remove(0);
        }
    }

    /// The stream `id` of `device`, if it's here and the phone read all of it.
    pub fn take(&self, id: u64, at: u64, device: Option<&str>) -> Option<Zstd> {
        let mut p = self.0.lock().unwrap();
        p.retain(|(_, _, at)| at.elapsed() < PARKED_FOR);
        let i = p.iter().position(|(z, d, _)| z.id == id && d.as_deref() == device)?;
        let (z, _, _) = p.remove(i);
        (z.total == at).then_some(z)
    }
}

/// A connection's stream, parked when the connection ends (`Parking`).
pub struct Held<'a> {
    pub zs: Option<Zstd>,
    parking: &'a Parking,
    device: Option<String>,
}

impl<'a> Held<'a> {
    pub fn new(zs: Option<Zstd>, parking: &'a Parking, device: Option<String>) -> Self {
        Held { zs, parking, device }
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        if let Some(z) = self.zs.take() {
            self.parking.park(z, self.device.take());
        }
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

    /// A stream is taken up again only by the phone that had it, when it read all of it; once.
    #[test]
    fn a_parked_stream_goes_on_for_its_phone_only() {
        assert_eq!(resume("codec=zstd&zstream=00ff&zat=12"), Some((255, 12)));
        assert_eq!(resume("codec=zstd&zstream=zz&zat=12"), None);
        assert_eq!(resume("codec=zstd"), None);
        let parking = Parking::default();
        let mut z = Zstd::new().unwrap();
        z.compress([&b"{\"type\":\"hello\"}"[..]]);
        let (id, total) = (z.id, z.total);
        assert_eq!(total, 17);
        drop(Held::new(Some(z), &parking, Some("phone".into())));
        assert!(parking.take(id, total, Some("another")).is_none(), "another phone's");
        assert!(parking.take(id, total, Some("phone")).is_some(), "its own, read whole");
        assert!(parking.take(id, total, Some("phone")).is_none(), "taken once");
        let mut z = Zstd::new().unwrap();
        z.compress([&b"x"[..]]);
        let id = z.id;
        parking.park(z, None);
        assert!(parking.take(id, 1, None).is_none(), "a frame not read: a new stream");
        // Taken up, the stream goes on where the phone's decoder is.
        let mut z = Zstd::new().unwrap();
        let mut d = zstd::stream::raw::Decoder::new().unwrap();
        let a = z.compress([&b"same words, same words"[..]]);
        assert_eq!(inflate(&mut d, &a), ["same words, same words"]);
        let (id, at) = (z.id, z.total);
        parking.park(z, None);
        let mut z = parking.take(id, at, None).unwrap();
        let b = z.compress([&b"same words, same words"[..]]);
        assert!(b.len() < a.len(), "{} < {}", b.len(), a.len());
        assert_eq!(inflate(&mut d, &b), ["same words, same words"]);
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
