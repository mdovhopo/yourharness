//! Rows cut for the transcript (protocol 16, `slim`): the phone draws a tool call as one line
//! (what it did, to what) and thinking as its first line, so that's all a slim row carries. A
//! tool call's input becomes the one field that says what it was about (the phone's own pick,
//! `ToolSummary.target` in mobile/ios/YourHarness/RowModel.swift) and its model; its result goes,
//! its length stays (so a finished call doesn't look running). `show_media` keeps its paths.
//! Opening a row asks for it whole (`tool_result`).

use yh_proto::Row;

/// The fields whose first non-empty value says what a tool call was about, in the phone's order.
pub const TARGET_KEYS: &[&str] = &["file_path", "notebook_path", "path", "command", "pattern", "url", "query", "description", "selector", "prompt"];
/// Claude's `show_media` (the app's `harness` server): its pictures are the paths in its input.
const MEDIA_TOOL: &str = "mcp__harness__show_media";
/// How much of thinking a slim row keeps: more than the first line the phone shows.
pub const THINKING_HEAD: usize = 200;
/// The most of a non-path field kept: what the phone shows of it.
const TARGET_LIMIT: usize = 120;

/// `row` cut for the transcript, as a slim client gets it.
pub fn slim(r: &mut Row) {
    match r.kind.as_str() {
        "tool" => {
            if let Some(result) = r.tool_result.take() {
                let n = result.chars().count() as i64;
                r.tool_result_length = Some(r.tool_result_length.unwrap_or(0).max(n));
            }
            if r.tool_name.as_deref() != Some(MEDIA_TOOL)
                && let Some(input) = &r.tool_input
            {
                r.tool_input = Some(minimal_input(input));
            }
            r.slim = true;
        }
        "thinking" => {
            let n = r.text.chars().count();
            if n > THINKING_HEAD {
                r.text = r.text.chars().take(THINKING_HEAD).collect();
                r.text_length = Some(n as i64);
                r.slim = true;
            }
        }
        _ => {}
    }
}

/// `row` without what the phone doesn't use (`lean_rows`): its `id` and `date` but a marker's
/// (`auto-…`, drawn as a line with its time), `turn_ended_at`, a `false` `tool_is_error`.
pub fn lean(r: &mut Row) {
    if !(r.kind == "user" && r.id.starts_with("auto-")) {
        r.id.clear();
        r.date = None;
    }
    r.turn_ended_at = None;
    if r.tool_is_error == Some(false) {
        r.tool_is_error = None;
    }
    // Thinking as the phone draws it: "Thinking · " and its first line, in two lines at most.
    if r.kind == "thinking" {
        let whole = r.text_length.unwrap_or(r.text.chars().count() as i64);
        let head: String = r.text.split('\n').next().unwrap_or("").chars().take(LEAN_THINKING).collect();
        if head.len() < r.text.len() {
            r.text = head;
            r.text_length = Some(whole);
            r.slim = true;
        }
    }
}

/// How much of thinking's first line a lean row keeps (`lean`): two lines of the phone's.
const LEAN_THINKING: usize = 120;

/// A tool call's input as the one field the phone shows of it (paths whole, for Open File), and
/// its model (a sub-agent's card says it).
pub fn minimal_input(input: &str) -> String {
    let mut o = serde_json::Map::new();
    for key in TARGET_KEYS {
        let Some(value) = field(key, input).filter(|v| !v.is_empty()) else { continue };
        let value = match *key {
            "file_path" | "notebook_path" | "path" => value,
            "command" | "prompt" | "description" => value.split('\n').next().unwrap_or("").chars().take(TARGET_LIMIT).collect(),
            _ => value.chars().take(TARGET_LIMIT).collect(),
        };
        o.insert(key.to_string(), value.into());
        break;
    }
    if let Some(model) = field("model", input) {
        o.insert("model".into(), model.into());
    }
    serde_json::Value::Object(o).to_string()
}

/// A string field of a JSON object's text, found by pattern as the phone finds it
/// (`ToolSummary.field`), since an input may be cut short on the wire and no longer parse.
pub fn field(key: &str, json: &str) -> Option<String> {
    let at = json.find(&format!("\"{key}\""))? + key.len() + 2;
    let mut chars = json[at..].chars().skip_while(|c| *c == ' ' || *c == ':');
    if chars.next()? != '"' {
        return None;
    }
    let (mut out, mut escaped) = (String::new(), false);
    for c in chars {
        if escaped {
            out.push(match c {
                'n' => '\n',
                't' => '\t',
                c => c,
            });
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            break;
        } else {
            out.push(c);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, input: &str, result: Option<&str>) -> Row {
        Row { seq: 1, rev: 1, kind: "tool".into(), tool_name: Some(name.into()), tool_input: Some(input.into()), tool_result: result.map(str::to_string), ..Default::default() }
    }

    /// The field the phone would pick from the whole input is the one kept, cut as it cuts it.
    #[test]
    fn the_input_keeps_what_the_phone_shows() {
        let cases = [
            (r#"{"file_path":"/Users/me/dev/app/src/main.rs","old_string":"a very long edit"}"#, r#"{"file_path":"/Users/me/dev/app/src/main.rs"}"#),
            (r#"{"command":"cargo test --release\nsecond line","description":"Run the tests","timeout":600000}"#, r#"{"command":"cargo test --release"}"#),
            // By the list's order, not the input's: `query` comes before `description`.
            (r#"{"description":"Look it up","query":"tokio select"}"#, r#"{"query":"tokio select"}"#),
            (r#"{"description":"Survey","prompt":"long","subagent_type":"Explore","model":"haiku"}"#, r#"{"description":"Survey","model":"haiku"}"#),
            // Cut short on the wire: still found.
            (r#"{"pattern":"fn main","path":"/src","glob":"*.rs","content":"xxxxxxxx"#, r#"{"path":"/src"}"#),
            (r#"{"todos":[{"content":"a"}]}"#, r#"{}"#),
        ];
        for (input, want) in cases {
            assert_eq!(minimal_input(input), want, "{input}");
        }
        let long = format!(r#"{{"url":"https://example.com/{}"}}"#, "x".repeat(300));
        assert_eq!(field("url", &minimal_input(&long)).unwrap().chars().count(), TARGET_LIMIT);
    }

    /// A finished call keeps its result's length (the phone tells running from finished by it);
    /// pictures keep their paths; thinking keeps its start and says how long it was.
    #[test]
    fn rows_are_cut_and_say_so() {
        let mut r = tool("Bash", r#"{"command":"ls"}"#, Some("a\nb"));
        slim(&mut r);
        assert_eq!((r.tool_result, r.tool_result_length, r.slim), (None, Some(3), true));
        let mut empty = tool("Bash", r#"{"command":"true"}"#, Some(""));
        slim(&mut empty);
        assert_eq!(empty.tool_result_length, Some(0), "an empty result is still a result");
        let mut running = tool("Bash", r#"{"command":"sleep 9"}"#, None);
        slim(&mut running);
        assert_eq!((running.tool_result, running.tool_result_length), (None, None));
        let media = r#"{"paths":["/tmp/a.png"],"caption":"x"}"#;
        let mut m = tool(MEDIA_TOOL, media, Some("shown"));
        slim(&mut m);
        assert_eq!(m.tool_input.as_deref(), Some(media));
        let mut t = Row { kind: "thinking".into(), text: "think ".repeat(100), ..Default::default() };
        slim(&mut t);
        assert_eq!((t.text.chars().count(), t.text_length, t.slim), (THINKING_HEAD, Some(600), true));
        let mut short = Row { kind: "thinking".into(), text: "brief".into(), ..Default::default() };
        slim(&mut short);
        assert!(!short.slim && short.text_length.is_none());
        let mut reply = Row { kind: "assistant".into(), text: "x".repeat(5000), ..Default::default() };
        slim(&mut reply);
        assert_eq!(reply.text.len(), 5000, "replies are drawn whole");
    }

    /// A lean row's thinking is its first line as the phone draws it, marked cut with its whole
    /// length (after slim's cut too); short thinking stays as it is.
    #[test]
    fn lean_thinking_is_its_first_line() {
        let mut t = Row { kind: "thinking".into(), text: format!("{}\nmore", "word ".repeat(40)), ..Default::default() };
        let whole = t.text.chars().count() as i64;
        slim(&mut t);
        lean(&mut t);
        assert_eq!((t.text.chars().count(), t.text_length, t.slim), (LEAN_THINKING, Some(whole), true));
        let mut two = Row { kind: "thinking".into(), text: "first\nsecond".into(), ..Default::default() };
        lean(&mut two);
        assert_eq!((two.text.as_str(), two.text_length, two.slim), ("first", Some(12), true));
        let mut short = Row { kind: "thinking".into(), text: "brief".into(), ..Default::default() };
        lean(&mut short);
        assert!(!short.slim && short.text_length.is_none() && short.text == "brief");
    }
}
