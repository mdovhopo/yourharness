//! A fake Slack for perf runs with bots (`PERF_BOTS=1 scripts/perf-run.sh`): never real Slack.
//! `fake_slack <url file> [every ms] [owner]`: writes its Web API URL to the file, waits for a
//! bot's Socket Mode connection, then sends a message every `every` ms (1000): chatter in
//! `CPERF` from a few people (a channel the bot reads in full), and every 20th a DM from the
//! owner asking for a short answer, so the bot takes turns while the app is measured.
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use yh_channels::fake::FakeSlack;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let file = args.get(1).expect("usage: fake_slack <url file> [every ms] [owner]");
    let every: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1000);
    let owner = args.get(3).cloned().unwrap_or_else(|| "UPERFOWNER".into());
    let slack = FakeSlack::start();
    std::fs::write(file, slack.api_url()).expect("write the URL file");
    eprintln!("fake slack at {}", slack.api_url());
    while !slack.wait_open(1, Duration::from_secs(3600)) {}
    let dm = format!("D{}", owner.trim_start_matches('U'));
    let mut n: u64 = 0;
    loop {
        std::thread::sleep(Duration::from_millis(every));
        n += 1;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let ts = format!("{}.{:06}", now.as_secs(), now.subsec_micros());
        let event = if n % 20 == 0 {
            serde_json::json!({"type": "message", "channel": dm, "channel_type": "im", "user": owner, "text": format!("perf ping {n}: answer with one word"), "ts": ts})
        } else {
            let who = format!("UPERF{}", n % 7);
            serde_json::json!({"type": "message", "channel": "CPERF", "channel_type": "channel", "user": who, "text": format!("build {n} on main: {} tests passed, deploy queued", 900 + n % 100), "ts": ts})
        };
        slack.send_event(event);
    }
}
