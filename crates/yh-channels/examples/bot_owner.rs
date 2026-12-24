//! A fake Slack with an owner who follows a script (`scripts/bot-permissions/run.sh`): never real
//! Slack. `bot_owner <url file> <script.json> <autonomy file>` plays a list of steps, each any of:
//! `name`, what it checks; `autonomy`, a level written to the autonomy file (`YH_BOT_AUTONOMY`
//! reads it); `answer`, `allow` or `deny`, pressed on every question from then on (`none`: left waiting); `dm`, sent by
//! the owner; `until`, a shell command that must succeed within `within` seconds (120); `quiet`,
//! seconds watched after that (without `until`, after the questions it must bring); `check`, a shell command that must succeed then; `asks`, how many
//! questions the step may bring, `[least, most]`. Prints it all, `PASS`/`FAIL` a step, and exits 1
//! when one failed.
use serde_json::{json, Value};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use yh_channels::fake::{FakeSlack, Reply};

const OWNER: &str = "UPERFOWNER";
const DM: &str = "DPERFOWNER";

struct Play {
    slack: FakeSlack,
    seen: usize,
    asks: u64,
    count: usize,
    answer: String,
    /// The timestamps posted messages get, in order, so a press names the message it's on.
    posts: std::collections::VecDeque<String>,
}

impl Play {
    fn ts(&mut self) -> String {
        self.count += 1;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        format!("{}.{:06}", now.as_secs(), self.count)
    }

    /// Known from the start: two messages may go out between looks.
    fn script_posts(&mut self) {
        for _ in 0..300 {
            let ts = self.ts();
            self.slack.reply_once("chat.postMessage", Reply::ok(json!({ "ok": true, "channel": DM, "ts": ts })));
            self.posts.push_back(ts);
        }
    }

    /// Prints what the bot did since the last look, and answers its questions.
    fn follow(&mut self) {
        let calls = self.slack.calls();
        let new = calls[self.seen..].to_vec();
        self.seen = calls.len();
        for c in new {
            let text = ["text", "markdown_text", "blocks"].iter().find_map(|k| c.args[*k].as_str().map(str::to_string).filter(|t| !t.is_empty()).or_else(|| c.args[*k].is_array().then(|| c.args[*k].to_string())));
            let text = text.unwrap_or_default().replace('\n', "\n      ");
            match c.method.as_str() {
                "chat.postMessage" => {
                    let blocks = &c.args["blocks"];
                    let blocks = blocks.as_str().map(str::to_string).unwrap_or_else(|| blocks.to_string());
                    let asks = blocks.contains("action_id");
                    println!("  {} {text}", if asks { "ASKS" } else { "SAYS" });
                    let ts = self.posts.pop_front().expect("fewer than 300 messages");
                    self.asks += asks as u64;
                    if asks && self.answer != "none" {
                        println!("  OWNER presses {}", self.answer);
                        let payload = json!({ "type": "block_actions", "user": { "id": OWNER }, "team": { "id": "TFAKE" }, "channel": { "id": DM },
                            "container": { "channel_id": DM, "message_ts": ts }, "actions": [{ "action_id": self.answer, "value": "", "type": "button" }] });
                        std::thread::sleep(Duration::from_millis(500));
                        self.slack.send_envelope(None, &self.slack.envelope("interactive", payload));
                    }
                }
                "chat.update" => println!("  EDITS {text}"),
                _ => {}
            }
        }
    }

    fn watch(&mut self, secs: f64, done: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        loop {
            self.follow();
            if done() {
                return true;
            }
            if Instant::now() > end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

fn sh(command: &str) -> bool {
    Command::new("/bin/sh").args(["-c", command]).status().is_ok_and(|s| s.success())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let steps: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(&args[2]).expect("the script")).expect("a list of steps");
    let mut p = Play { slack: FakeSlack::start(), seen: 0, asks: 0, count: 0, answer: "allow".into(), posts: Default::default() };
    p.script_posts();
    std::fs::write(&args[1], p.slack.api_url()).expect("write the URL file");
    assert!(p.slack.wait_open(1, Duration::from_secs(60)), "the bot never connected");
    p.watch(2.0, || false);
    let mut failed = 0;
    for step in &steps {
        let text = |k: &str| step[k].as_str();
        println!("== {}", text("name").unwrap_or("step"));
        p.asks = 0;
        if let Some(level) = text("autonomy") {
            std::fs::write(&args[3], level).expect("write the autonomy file");
            p.watch(3.0, || false);
        }
        if let Some(a) = text("answer") {
            p.answer = a.into();
        }
        if let Some(dm) = text("dm") {
            println!("  OWNER: {dm}");
            let ts = p.ts();
            p.slack.send_event(json!({ "type": "message", "channel": DM, "channel_type": "im", "user": OWNER, "text": dm, "ts": ts }));
        }
        let mut wrong = vec![];
        if let Some(until) = text("until") {
            if !p.watch(step["within"].as_f64().unwrap_or(120.0), || sh(until)) {
                wrong.push(format!("never came true: {until}"));
            }
        }
        // Without `until`, the questions it must bring are what's waited for.
        let least = step["asks"][0].as_u64().unwrap_or(0);
        if step["until"].is_null() && least > 0 {
            let end = Instant::now() + Duration::from_secs_f64(step["within"].as_f64().unwrap_or(120.0));
            while p.asks < least && Instant::now() < end {
                p.watch(0.5, || false);
            }
        }
        p.watch(step["quiet"].as_f64().unwrap_or(5.0), || false);
        if let Some(check) = text("check").filter(|c| !sh(c)) {
            wrong.push(format!("not so: {check}"));
        }
        if let (Some(least), Some(most)) = (step["asks"][0].as_u64(), step["asks"][1].as_u64()) {
            if !(least..=most).contains(&p.asks) {
                wrong.push(format!("{} questions, not {least} to {most}", p.asks));
            }
        }
        failed += !wrong.is_empty() as i32;
        println!("{}", if wrong.is_empty() { "PASS".into() } else { format!("FAIL {}", wrong.join("; ")) });
    }
    println!("{failed} of {} steps failed", steps.len());
    std::process::exit((failed > 0) as i32);
}
