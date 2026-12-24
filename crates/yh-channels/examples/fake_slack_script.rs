//! A fake Slack that plays a script to a bot and prints what the bot says, for real turns
//! without real Slack: `fake_slack_script <url file> <steps.json>`. Steps, in order:
//! `{"say": {"channel", "kind": "im"|"channel", "user", "text", "thread"?}}`, `{"sleep": s}`,
//! `{"reply": {"method": "conversations.join", "error": "…"}}` (the next such call fails; `body`: answers that),
//! `{"mark": "…"}` (a line in the log). A `text` with `<@BOT>` mentions the bot. Every
//! message, reaction and ephemeral it's sent is printed as `SLACK <method> <body>`.
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use yh_channels::fake::{FakeSlack, Reply};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (file, steps) = (args.get(1).expect("usage: fake_slack_script <url file> <steps.json>"), args.get(2).expect("steps.json"));
    let steps: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(steps).expect("read the steps")).expect("the steps are JSON");
    let slack = FakeSlack::start();
    std::fs::write(file, slack.api_url()).expect("write the URL file");
    while !slack.wait_open(1, Duration::from_secs(3600)) {}
    let mut shown = 0;
    let mut show = |slack: &FakeSlack| {
        let calls = slack.calls();
        for c in &calls[shown..] {
            if ["chat.postMessage", "chat.update", "reactions.add"].contains(&c.method.as_str()) {
                println!("SLACK {} {}", c.method, c.args);
            }
        }
        shown = calls.len();
    };
    for step in steps {
        if let Some(m) = step["mark"].as_str() {
            println!("== {m}");
        }
        if let Some(r) = step.get("reply") {
            let reply = if r["body"].is_object() { Reply::ok(r["body"].clone()) } else { Reply::error(r["error"].as_str().unwrap_or("method_not_supported")) };
            slack.reply_once(r["method"].as_str().unwrap_or_default(), reply);
        }
        if let Some(e) = step.get("say") {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let ts = format!("{}.{:06}", now.as_secs(), now.subsec_micros());
            let text = e["text"].as_str().unwrap_or_default();
            let mention = text.contains("<@BOT>");
            let mut event = serde_json::json!({"type": if mention { "app_mention" } else { "message" }, "channel": e["channel"], "channel_type": e["kind"].as_str().unwrap_or("channel"),
                "user": e["user"], "text": text.replace("<@BOT>", "<@UFAKEBOT>"), "ts": ts});
            if let Some(t) = e["thread"].as_str() {
                event["thread_ts"] = t.into();
            }
            println!("SAID {ts} {} {}: {text}", e["channel"], e["user"]);
            slack.send_event(event);
        }
        let until = std::time::Instant::now() + Duration::from_secs_f64(step["sleep"].as_f64().unwrap_or(0.0));
        while std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(200));
            show(&slack);
        }
        show(&slack);
    }
    println!("== done");
}
