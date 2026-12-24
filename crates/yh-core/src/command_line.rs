//! A shell command line split as the shell splits it, for reading what Claude's Bash calls ran
//! (`forge::Shell`): its words, quotes taken off, and the operators between its commands.
//! Not a shell: nothing is expanded. What would expand (`$X`, `$(…)`, `` `…` ``, a glob) makes
//! its word not `literal`, so whoever reads it can tell a word it knows from one it doesn't.
//! Heredoc bodies are skipped, redirections dropped with their targets, and a command
//! substitution is one opaque piece of its word, never commands of the line's own. A line the
//! shell couldn't read (a quote or `$(` never closed, nesting past `MOST_NESTING`) has no tokens:
//! the shell runs none of it, and what can't be read is better left unread.

/// A word of the line, its quotes taken off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    /// What the command got, when `literal`; else the word with what would expand left raw.
    pub text: String,
    /// Nothing in it expands: `text` is what the command got.
    pub literal: bool,
    /// It starts with a `~` not quoted, which the shell takes for a home folder.
    pub tilde: bool,
    /// The command lines inside its `$(…)`s (not those nested in them), as written:
    /// `PR=$(gh pr view --json number -q .number)`, `"Merged: $(gh pr merge 12)"`.
    pub subs: Vec<String>,
}

impl Word {
    /// The command line inside, when the word is one `$(…)` (or `NAME=$(…)`) and nothing else:
    /// what it prints is what the word is.
    pub fn whole_sub(&self) -> Option<&str> {
        let value = match self.text.split_once('=') {
            Some((n, v)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => v,
            _ => self.text.as_str(),
        };
        (value == "$(…)" && self.subs.len() == 1).then(|| self.subs[0].as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Token {
    Word(Word),
    /// `;` or a newline: the next command runs whatever this one did.
    Then,
    /// `&` after a command: it runs aside (in a subshell), the next one right away.
    Background,
    /// `&&`, `||`.
    And,
    Or,
    /// `|`, `|&`.
    Pipe,
    /// `;;`, `;&`, `;;&` (zsh's `;|`): the end of a `case` item.
    CaseEnd(CaseNext),
    /// `(`, and `)`: a subshell (or, in a `case`, the end of a pattern).
    Open,
    Close,
    /// A redirection that keeps the command's errors out of what it printed: `2>/dev/null`,
    /// `&>log`, `>/dev/null 2>&1`, `2>&-`. Other redirections are dropped.
    HidesErrors,
}

/// What comes after a `case` item's body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseNext {
    /// `;;`: the `case` ends.
    End,
    /// `;&`: the next item's body runs too.
    Fall,
    /// `;;&`, `;|`: the next items' patterns are tried.
    Test,
}

/// The tokens of a command line.
pub fn tokens(text: &str) -> Vec<Token> {
    let mut lexer = Lexer { chars: text.chars().collect(), i: 0, heredocs: vec![], depth: 0, broken: false, test: false, starts: Starts::default(), redirect: None };
    let out = lexer.lex(false);
    if lexer.broken { vec![] } else { out }
}

/// How deep `$(…)`, `${…}`, `<(…)` and `"…"` inside them may nest: well past any real command,
/// well short of the stack's end (each level is a call).
pub const MOST_NESTING: usize = 64;

/// The simple commands of a line (each one's words), whatever runs them: for a quick look at
/// what a line runs, without following its `cd`s or `&&`s.
pub fn simple_commands(text: &str) -> Vec<Vec<Word>> {
    let mut out = vec![];
    let mut words = vec![];
    for t in tokens(text) {
        match t {
            Token::Word(w) => words.push(w),
            _ if !words.is_empty() => out.push(std::mem::take(&mut words)),
            _ => {}
        }
    }
    if !words.is_empty() {
        out.push(words);
    }
    out
}

/// What the word being read will be: an argument, a redirection's target (dropped), or a
/// heredoc's delimiter (`<<-` strips the body's leading tabs).
#[derive(Clone, Copy, PartialEq)]
enum Next {
    Word,
    Target,
    Heredoc { strip_tabs: bool },
}

struct Lexer {
    chars: Vec<char>,
    i: usize,
    /// Heredocs started on this level's line, whose bodies start after its next newline:
    /// (delimiter, strip tabs). Each `$(…)` has its own; what's left in one when it ends goes on
    /// waiting outside it.
    heredocs: Vec<(String, bool)>,
    /// How many `$(…)`, `${…}` and the like the reading is inside.
    depth: usize,
    /// The line can't be read: a quote or `$(` never closed, or nesting too deep.
    broken: bool,
    /// Inside `[[ … ]]` on this level: `(`, `)`, `<`, `>`, `|` and `&` are the test's own.
    test: bool,
    /// Whether a word read now starts a command on this level, kept up as its tokens come.
    starts: Starts,
    /// The redirection whose target is read next: its file descriptor (written before it, as
    /// `2>`) and operator.
    redirect: Option<(Option<u32>, &'static str)>,
}

impl Lexer {
    fn peek(&self, k: usize) -> Option<char> {
        self.chars.get(self.i + k).copied()
    }

    /// One level deeper, unless that's too deep: then the line is broken and read no further.
    fn enter(&mut self) -> bool {
        self.depth += 1;
        if self.depth > MOST_NESTING {
            self.broken = true;
            self.i = self.chars.len();
            return false;
        }
        true
    }

    /// Tokens up to the end, or (`nested`, inside `$(…)`) up to its unmatched `)`, eaten.
    fn lex(&mut self, nested: bool) -> Vec<Token> {
        if !nested {
            return self.lex_level(false);
        }
        if !self.enter() {
            self.depth -= 1;
            return vec![];
        }
        let outer = std::mem::take(&mut self.heredocs);
        let test = std::mem::replace(&mut self.test, false);
        let starts = std::mem::take(&mut self.starts);
        let out = self.lex_level(true);
        self.test = test;
        self.starts = starts;
        let left = std::mem::replace(&mut self.heredocs, outer);
        self.heredocs.extend(left);
        self.depth -= 1;
        out
    }

    fn lex_level(&mut self, nested: bool) -> Vec<Token> {
        let mut out: Vec<Token> = vec![];
        let mut word: Option<Word> = None;
        let mut next = Next::Word;
        // `(`s opened inside, and `case`s, whose patterns' `)` close nothing.
        let (mut depth, mut cases) = (0usize, 0usize);
        while let Some(c) = self.peek(0) {
            match c {
                '\n' => {
                    self.end_word(&mut out, &mut word, &mut next, &mut cases);
                    self.i += 1;
                    // After an operator (`&&` at a line's end) the command goes on.
                    if matches!(out.last(), Some(Token::Word(_) | Token::Close | Token::HidesErrors)) {
                        out.push(Token::Then);
                    }
                    self.heredoc_bodies();
                    continue;
                }
                c if c.is_whitespace() => {
                    self.end_word(&mut out, &mut word, &mut next, &mut cases);
                    self.i += 1;
                    continue;
                }
                '#' if word.is_none() => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.i += 1;
                    }
                    continue;
                }
                '\'' => {
                    let w = word.get_or_insert_with(literal);
                    self.i += 1;
                    self.single_quoted(Some(w));
                    continue;
                }
                '"' => {
                    let w = word.get_or_insert_with(literal);
                    self.double_quoted(w);
                    continue;
                }
                '\\' => {
                    match (self.peek(1), self.peek(2)) {
                        // A line going on.
                        (Some('\n'), _) => self.i += 2,
                        (Some('\r'), Some('\n')) => self.i += 3,
                        (Some(c), _) => {
                            word.get_or_insert_with(literal).text.push(c);
                            self.i += 2;
                        }
                        (None, _) => self.i += 1,
                    }
                    continue;
                }
                '$' => {
                    let w = word.get_or_insert_with(literal);
                    self.dollar(w, false);
                    continue;
                }
                '`' => {
                    let w = word.get_or_insert_with(literal);
                    self.backticks(w);
                    continue;
                }
                '*' | '?' | '[' => {
                    let w = word.get_or_insert_with(literal);
                    w.literal = false;
                    w.text.push(c);
                    self.i += 1;
                    continue;
                }
                // `[[ (a == b) && $x =~ (c|d) ]]`: the test's own operators, part of its words.
                c if self.test && "()<>|&".contains(c) => {
                    word.get_or_insert_with(literal).text.push(c);
                    self.i += 1;
                    continue;
                }
                _ => {}
            }
            // Operators: each ends the word before it.
            match c {
                ';' => {
                    self.end_word(&mut out, &mut word, &mut next, &mut cases);
                    let (n, token) = match (self.peek(1), self.peek(2)) {
                        (Some(';'), Some('&')) => (3, Token::CaseEnd(CaseNext::Test)),
                        (Some(';'), _) => (2, Token::CaseEnd(CaseNext::End)),
                        (Some('&'), _) => (2, Token::CaseEnd(CaseNext::Fall)),
                        (Some('|'), _) => (2, Token::CaseEnd(CaseNext::Test)),
                        _ => (1, Token::Then),
                    };
                    self.i += n;
                    out.push(token);
                }
                '&' => {
                    self.end_word(&mut out, &mut word, &mut next, &mut cases);
                    match self.peek(1) {
                        Some('&') => {
                            self.i += 2;
                            out.push(Token::And);
                        }
                        // `&>log`, `&>>log`: both outputs to a file.
                        Some('>') => {
                            self.i += if self.peek(2) == Some('>') { 3 } else { 2 };
                            next = Next::Target;
                            self.redirect = Some((None, "&>"));
                        }
                        _ => {
                            self.i += 1;
                            out.push(Token::Background);
                        }
                    }
                }
                '|' => {
                    self.end_word(&mut out, &mut word, &mut next, &mut cases);
                    match self.peek(1) {
                        Some('|') => {
                            self.i += 2;
                            out.push(Token::Or);
                        }
                        Some('&') => {
                            self.i += 2;
                            out.push(Token::Pipe);
                        }
                        _ => {
                            self.i += 1;
                            out.push(Token::Pipe);
                        }
                    }
                }
                '<' | '>' if self.peek(1) == Some('(') => {
                    // `<(cmd)`: a file name made of a command's output, opaque.
                    self.end_word(&mut out, &mut word, &mut next, &mut cases);
                    self.i += 2;
                    self.lex(true);
                    word = Some(Word { text: format!("{c}(…)"), literal: false, tilde: false, subs: vec![] });
                }
                '<' | '>' => {
                    // `2>&1`: the digits before were its file descriptor, not a word.
                    let mut fd = None;
                    if word.as_ref().is_some_and(|w| w.literal && !w.text.is_empty() && w.text.chars().all(|c| c.is_ascii_digit())) {
                        fd = word.take().and_then(|w| w.text.parse().ok());
                    }
                    self.end_word(&mut out, &mut word, &mut next, &mut cases);
                    let rest: String = self.chars[self.i..].iter().take(3).collect();
                    let (n, kind) = if rest.starts_with("<<<") {
                        (3, Next::Target)
                    } else if rest.starts_with("<<-") {
                        (3, Next::Heredoc { strip_tabs: true })
                    } else if rest.starts_with("<<") {
                        (2, Next::Heredoc { strip_tabs: false })
                    } else if [">>", ">&", ">|", "<&", "<>"].iter().any(|op| rest.starts_with(op)) {
                        (2, Next::Target)
                    } else {
                        (1, Next::Target)
                    };
                    self.redirect = match &rest[..rest.char_indices().nth(n).map_or(rest.len(), |(k, _)| k)] {
                        ">" | ">>" | ">|" => Some((fd, ">")),
                        ">&" => Some((fd, ">&")),
                        _ => None,
                    };
                    self.i += n;
                    next = kind;
                }
                '(' => {
                    if let Some(w) = word.as_mut() {
                        // `arr=(a b)`, `f()`, a glob's `*(…)`: part of the word.
                        w.literal = false;
                        self.i += 1;
                        let inner = self.balanced();
                        w.text.push('(');
                        w.text.push_str(&inner);
                        w.text.push(')');
                    } else if self.peek(1) == Some('(') && self.arithmetic() {
                        // `(( i++ ))`: arithmetic, one word.
                        word = Some(Word { text: "((…))".into(), literal: false, tilde: false, subs: vec![] });
                    } else {
                        self.i += 1;
                        depth += 1;
                        out.push(Token::Open);
                    }
                }
                ')' => {
                    self.end_word(&mut out, &mut word, &mut next, &mut cases);
                    self.i += 1;
                    if depth > 0 {
                        depth -= 1;
                    } else if nested && cases == 0 {
                        return out;
                    }
                    out.push(Token::Close);
                }
                c => {
                    let new = word.is_none();
                    let w = word.get_or_insert_with(literal);
                    w.tilde |= new && c == '~';
                    w.text.push(c);
                    self.i += 1;
                }
            }
        }
        // A `$(` never closed.
        self.broken |= nested;
        self.end_word(&mut out, &mut word, &mut next, &mut cases);
        out
    }

    /// At `((`: arithmetic up to its `))`, eaten, if that's what it is; else (`((cd a); b)`,
    /// two subshells) nothing is eaten.
    fn arithmetic(&mut self) -> bool {
        let start = self.i;
        self.i += 2;
        self.balanced();
        if self.broken || self.peek(0) == Some(')') {
            self.i = (self.i + 1).min(self.chars.len());
            return true;
        }
        self.i = start;
        false
    }

    /// `'…'`, past its opening quote: to the next `'`, nothing special inside.
    fn single_quoted(&mut self, mut w: Option<&mut Word>) {
        while let Some(c) = self.peek(0) {
            self.i += 1;
            if c == '\'' {
                return;
            }
            if let Some(w) = w.as_mut() {
                w.text.push(c);
            }
        }
        self.broken = true;
    }

    /// The word read so far: a token, a redirection's target (gone), or a heredoc's delimiter.
    fn end_word(&mut self, out: &mut Vec<Token>, word: &mut Option<Word>, next: &mut Next, cases: &mut usize) {
        let Some(mut w) = word.take() else { return };
        // `{12..14}`, `{a,b}`: brace expansion, more words than one.
        if w.literal && w.text.find('{').is_some_and(|open| w.text[open..].find('}').is_some_and(|close| {
            let inner = &w.text[open + 1..open + close];
            inner.contains(',') || inner.contains("..")
        })) {
            w.literal = false;
        }
        match std::mem::replace(next, Next::Word) {
            Next::Word => {
                if self.test {
                    self.test = !(w.literal && w.text == "]]");
                } else if self.starts.at(out) {
                    match w.text.as_str() {
                        "case" if w.literal => *cases += 1,
                        "esac" if w.literal => *cases = cases.saturating_sub(1),
                        "[[" => self.test = true,
                        _ => {}
                    }
                }
                out.push(Token::Word(w));
            }
            Next::Target => {
                if let Some((fd, op)) = self.redirect.take() {
                    self.starts.at(out);
                    let to = w.text.as_str();
                    let dup = w.literal && !to.is_empty() && to.chars().all(|c| c.is_ascii_digit());
                    let hides = match (op, fd) {
                        ("&>", _) => true,
                        // `2>&1`: errors where the output goes; `2>&-`: closed.
                        (">&", Some(2)) if dup => to != "1" || self.starts.stdout_away,
                        (">&", Some(2)) => true,
                        (">&", Some(1) | None) if dup => false,
                        // `>& log`: both to a file.
                        (">&", None) => true,
                        (">", Some(2)) => true,
                        _ => false,
                    };
                    if matches!((op, fd), (">", None | Some(1)) | (">&", Some(1))) && !(op == ">&" && dup) {
                        self.starts.stdout_away = true;
                    }
                    if hides {
                        out.push(Token::HidesErrors);
                    }
                }
            }
            Next::Heredoc { strip_tabs } => self.heredocs.push((w.text, strip_tabs)),
        }
    }

    /// The bodies of the heredocs started on the line that just ended: skipped, each up to the
    /// line that is its delimiter.
    fn heredoc_bodies(&mut self) {
        for (delimiter, strip_tabs) in std::mem::take(&mut self.heredocs) {
            while self.i < self.chars.len() {
                let end = self.chars[self.i..].iter().position(|c| *c == '\n').map_or(self.chars.len(), |n| self.i + n);
                let line: String = self.chars[self.i..end].iter().collect();
                self.i = (end + 1).min(self.chars.len());
                let line = line.strip_suffix('\r').unwrap_or(&line);
                let line = if strip_tabs { line.trim_start_matches('\t') } else { line };
                if line == delimiter {
                    break;
                }
            }
        }
    }

    /// `"…"`, from its opening quote: `\` escapes only `$`, `` ` ``, `"`, `\` and a newline;
    /// `$…` and `` `…` `` inside still expand.
    fn double_quoted(&mut self, w: &mut Word) {
        self.i += 1;
        while let Some(c) = self.peek(0) {
            match c {
                '"' => {
                    self.i += 1;
                    return;
                }
                '\\' => match self.peek(1) {
                    Some('\n') => self.i += 2,
                    Some('\r') if self.peek(2) == Some('\n') => self.i += 3,
                    Some(e) if "$`\"\\".contains(e) => {
                        w.text.push(e);
                        self.i += 2;
                    }
                    _ => {
                        w.text.push('\\');
                        self.i += 1;
                    }
                },
                '$' => self.dollar(w, true),
                '`' => self.backticks(w),
                c => {
                    w.text.push(c);
                    self.i += 1;
                }
            }
        }
        self.broken = true;
    }

    /// `$` and what it expands: `$(…)` (read as a line of its own, quotes, heredocs and all,
    /// then left out), `${…}`, `$NAME`, `$'…'` (quotes, not an expansion; inside `"…"` (`quoted`)
    /// a `$` and a `'` like any other).
    fn dollar(&mut self, w: &mut Word, quoted: bool) {
        match self.peek(1) {
            // `$(( 1 << 2 ))`: arithmetic, no commands (nor heredocs) in it. `$((cd a); b)` is
            // a command's output after all: the rest of it, to its `)`.
            Some('(') if self.peek(2) == Some('(') => {
                self.i += 3;
                self.balanced();
                if self.peek(0) == Some(')') {
                    self.i += 1;
                } else {
                    self.balanced();
                }
                w.literal = false;
                w.text.push_str("$((…))");
            }
            Some('(') => {
                self.i += 2;
                let start = self.i;
                self.lex(true);
                w.literal = false;
                w.text.push_str("$(…)");
                // What's inside, for what it runs and what it may print.
                w.subs.push(self.chars[start..self.i.saturating_sub(1).max(start)].iter().collect());
            }
            Some('{') => {
                // `${PR}`: as `$PR`.
                let name: String = self.chars[self.i + 2..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == '_').collect();
                if !name.is_empty() && !name.starts_with(|c: char| c.is_ascii_digit()) && self.peek(2 + name.chars().count()) == Some('}') {
                    self.i += 3 + name.chars().count();
                    w.literal = false;
                    w.text.push('$');
                    w.text.push_str(&name);
                    return;
                }
                self.i += 2;
                w.literal = false;
                w.text.push_str("${…}");
                if !self.enter() {
                    self.depth -= 1;
                    return;
                }
                self.braced(quoted);
                self.depth -= 1;
            }
            Some('\'') if !quoted => {
                self.i += 2;
                loop {
                    let Some(c) = self.peek(0) else {
                        self.broken = true;
                        break;
                    };
                    self.i += 1;
                    match c {
                        '\'' => break,
                        '\\' => {
                            if let Some(e) = self.peek(0) {
                                w.text.push(match e {
                                    'n' => '\n',
                                    't' => '\t',
                                    e => e,
                                });
                                self.i += 1;
                            }
                        }
                        c => w.text.push(c),
                    }
                }
            }
            Some(c) if c.is_ascii_alphanumeric() || c == '_' || "@*#?$!-".contains(c) => {
                w.literal = false;
                w.text.push('$');
                self.i += 1;
                if c.is_ascii_alphabetic() || c == '_' {
                    while self.peek(0).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                        w.text.push(self.chars[self.i]);
                        self.i += 1;
                    }
                } else {
                    w.text.push(c);
                    self.i += 1;
                }
            }
            _ => {
                w.text.push('$');
                self.i += 1;
            }
        }
    }

    /// What's in `${…}`, past its `{`, to its `}` (eaten): the first not quoted, escaped or in a
    /// `${…}` of its own (a bare `{` doesn't nest: `"${a:-{}"` is `{`). Inside `"…"` (`quoted`)
    /// a `'` is a character like any other: `"${MSG:-don't}"`.
    fn braced(&mut self, quoted: bool) {
        let mut inner = literal();
        while let Some(c) = self.peek(0) {
            if c == '}' {
                self.i += 1;
                return;
            }
            match c {
                '\'' if !quoted => {
                    self.i += 1;
                    self.single_quoted(None);
                }
                '"' => self.double_quoted(&mut inner),
                '$' => self.dollar(&mut inner, quoted),
                '`' => self.backticks(&mut inner),
                '\\' => self.i += 2,
                _ => self.i += 1,
            }
        }
        self.broken = true;
    }

    /// `` `…` ``: to the next backtick not escaped; left out.
    /// As POSIX has it, quotes inside don't hide a backtick: `` `echo '`'` `` ends at the second.
    fn backticks(&mut self, w: &mut Word) {
        self.i += 1;
        w.literal = false;
        w.text.push_str("`…`");
        while let Some(c) = self.peek(0) {
            self.i += if c == '\\' { 2 } else { 1 };
            if c == '`' {
                return;
            }
        }
        self.broken = true;
    }

    /// What's up to the `)` matching one just read (eaten), quotes kept as they were: `'…'`,
    /// `$'…'` with its `\'`, `"…"` with its `\"` and any `$(…)` inside it, and a comment hide a
    /// `)`. Parentheses nested past `MOST_NESTING` make the line unreadable.
    fn balanced(&mut self) -> String {
        let mut text = String::new();
        if !self.enter() {
            self.depth -= 1;
            return text;
        }
        let mut depth = 0;
        // `$` for `$'…'`.
        let mut quote: Option<char> = None;
        loop {
            let Some(c) = self.peek(0) else {
                self.broken = true;
                break;
            };
            self.i += 1;
            match (quote, c) {
                (Some('\'' | '$'), '\'') | (Some('"'), '"') => quote = None,
                (Some('\''), _) => {}
                (_, '\\') => {
                    text.push(c);
                    if let Some(e) = self.peek(0) {
                        text.push(e);
                        self.i += 1;
                    }
                    continue;
                }
                (Some('"'), '$') if self.peek(0) == Some('(') => {
                    self.i += 1;
                    text.push_str("$(");
                    text.push_str(&self.balanced());
                    text.push(')');
                    continue;
                }
                (Some(_), _) => {}
                (None, '$') if self.peek(0) == Some('\'') => {
                    self.i += 1;
                    text.push_str("$'");
                    quote = Some('$');
                    continue;
                }
                // A comment, where a word would start: to the line's end.
                (None, '#') if text.chars().last().is_none_or(|p| p.is_whitespace() || p == '(') => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.i += 1;
                    }
                    continue;
                }
                (None, '\'' | '"') => quote = Some(c),
                (None, ')') if depth == 0 => break,
                (None, '(') => {
                    depth += 1;
                    if depth > MOST_NESTING {
                        self.broken = true;
                        self.i = self.chars.len();
                        break;
                    }
                }
                (None, ')') => depth -= 1,
                (None, _) => {}
            }
            text.push(c);
        }
        self.depth -= 1;
        text
    }
}

/// Whether a word read now starts a command: after an operator, or after a reserved word that
/// itself starts one (`then case …`, `! case`), or after a function's `{` (`f() { case`,
/// `function f { case`) or a `for`'s `do` (`for x do case`). Kept up token by token, so each
/// word costs the same however long the line.
#[derive(Clone, Copy)]
struct Starts {
    /// Tokens of the level read so far.
    seen: usize,
    /// A word now would start a command.
    now: bool,
    /// The word before was a word (not a reserved one that keeps `now`): what it was.
    after_word: bool,
    last_ends_in_parens: bool,
    /// The word before the last was `function`.
    after_function: bool,
    last_is_function: bool,
    /// The words since the last operator began with `for` or `select`.
    run_is_for: bool,
    in_run: bool,
    /// The command's output goes to a file (`>/dev/null`): a `2>&1` after it hides its errors.
    stdout_away: bool,
}

impl Default for Starts {
    fn default() -> Starts {
        Starts { seen: 0, now: true, after_word: false, last_ends_in_parens: false, after_function: false, last_is_function: false, run_is_for: false, in_run: false, stdout_away: false }
    }
}

impl Starts {
    fn at(&mut self, out: &[Token]) -> bool {
        for t in &out[self.seen.min(out.len())..] {
            self.feed(t);
        }
        self.seen = out.len();
        self.now
    }

    fn feed(&mut self, t: &Token) {
        if matches!(t, Token::HidesErrors) {
            return;
        }
        let Token::Word(w) = t else {
            *self = Starts { seen: self.seen, ..Starts::default() };
            return;
        };
        if !self.in_run {
            self.in_run = true;
            self.run_is_for = w.literal && (w.text == "for" || w.text == "select");
        }
        let reserved = w.literal && ["then", "do", "else", "elif", "if", "while", "until", "!", "{", "time"].contains(&w.text.as_str());
        self.now = if !reserved {
            false
        } else if self.after_word {
            // Right after a plain word: only a function's `{` or a `for`'s `do` starts one.
            match w.text.as_str() {
                "{" => self.last_ends_in_parens || self.after_function,
                "do" => self.run_is_for,
                _ => false,
            }
        } else {
            self.now
        };
        self.after_function = self.last_is_function;
        self.last_is_function = w.literal && w.text == "function";
        self.last_ends_in_parens = w.text.ends_with("()");
        self.after_word = !reserved;
    }
}

fn literal() -> Word {
    Word { text: String::new(), literal: true, tilde: false, subs: vec![] }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        tokens(text)
            .into_iter()
            .map(|t| match t {
                Token::Word(w) if w.literal => w.text,
                Token::Word(w) => format!("~{}", w.text),
                Token::Then => ";".into(),
                Token::Background => "&".into(),
                Token::And => "&&".into(),
                Token::Or => "||".into(),
                Token::Pipe => "|".into(),
                Token::CaseEnd(CaseNext::End) => ";;".into(),
                Token::CaseEnd(CaseNext::Fall) => ";&".into(),
                Token::CaseEnd(CaseNext::Test) => ";;&".into(),
                Token::Open => "(".into(),
                Token::Close => ")".into(),
                Token::HidesErrors => "2>-".into(),
            })
            .collect()
    }

    #[test]
    fn splits_as_the_shell_does() {
        assert_eq!(words(r#"gh pr comment -b "A & B; C" 105"#), ["gh", "pr", "comment", "-b", "A & B; C", "105"]);
        assert_eq!(words("a && b || c | d; e & f"), ["a", "&&", "b", "||", "c", "|", "d", ";", "e", "&", "f"]);
        assert_eq!(words("gh pr view 2>&1 > /tmp/x <in"), ["gh", "pr", "view"]);
        assert_eq!(words("gh pr view 12 &>log; x"), ["gh", "pr", "view", "12", "2>-", ";", "x"]);
        assert_eq!(words("echo a\\\nb"), ["echo", "ab"]);
        assert_eq!(words("echo \"a\\\nb\""), ["echo", "ab"]);
        assert_eq!(words("echo a \\\r\nb"), ["echo", "a", "b"]);
        assert_eq!(words("x=$(echo ')'); gh"), ["~x=$(…)", ";", "gh"]);
        assert_eq!(words("x=$(echo '('); gh"), ["~x=$(…)", ";", "gh"]);
        assert_eq!(words(r#"echo "$(foo "a; b")"; gh"#), ["echo", "~$(…)", ";", "gh"]);
        assert_eq!(words("x=`echo a; b`; gh"), ["~x=`…`", ";", "gh"]);
        assert_eq!(words("arr=(a b) && gh"), ["~arr=(a b)", "&&", "gh"]);
        assert_eq!(words("(cd a) && b"), ["(", "cd", "a", ")", "&&", "b"]);
        assert_eq!(words("cat <<'EOF'\ndon't; gh pr view 12\nEOF\ngh x"), ["cat", ";", "gh", "x"]);
        assert_eq!(words("cat <<-EOF | x\n\tbody\n\tEOF\ny"), ["cat", "|", "x", ";", "y"]);
        assert_eq!(words("gh pr create --body \"$(cat <<'EOF'\nIt's (fixed)\ngh pr view 3\nEOF\n)\" && z"), ["gh", "pr", "create", "--body", "~$(…)", "&&", "z"]);
        assert_eq!(words("case $x in a) b;; (c) d;; esac"), ["case", "~$x", "in", "a", ")", "b", ";;", "(", "c", ")", "d", ";;", "esac"]);
        assert_eq!(words("y=$(case $x in a) echo;; esac); z"), ["~y=$(…)", ";", "z"]);
        assert_eq!(words("(( i++ )); z"), ["~((…))", ";", "z"]);
        assert_eq!(words("diff <(gh pr diff 1) b"), ["diff", "~<(…)", "b"]);
        assert_eq!(words("echo $'it\\'s'; z"), ["echo", "it's", ";", "z"]);
        assert_eq!(words("# gh pr merge 1\nz # c"), ["z"]);
        assert_eq!(words("cd ${HOME}/x ${HOME:-y} *.rs"), ["cd", "~$HOME/x", "~${…}", "~*.rs"]);
        assert_eq!(words("echo \"a\\\r\nb\""), ["echo", "ab"]);
    }

    /// A `$(…)` keeps its own heredocs: one on the line outside is still skipped after it.
    #[test]
    fn heredocs_belong_to_their_own_level() {
        assert_eq!(words("cat <<'EOF' > \"/tmp/$(date +%s).md\"\ngh pr merge 99\nEOF\nz"), ["cat", ";", "z"]);
        assert_eq!(words("x=\"$(cat <<'A'\ngh 1\nA\n)\" <<'B'\ngh 2\nB\nz"), ["~x=$(…)", ";", "z"]);
    }

    /// What the shell couldn't read (a quote or `$(` never closed, nesting past the limit) has
    /// no tokens.
    #[test]
    fn a_line_the_shell_couldnt_read_has_no_tokens() {
        for line in ["gh pr view 12 'a", "gh pr view 12 \"a", "gh pr view $(a", "gh pr view ${a", "gh `a", "arr=(a", "echo $'a"] {
            assert_eq!(tokens(line), vec![], "{line:?}");
        }
        let deep = format!("{}x{}", "$(".repeat(MOST_NESTING + 1), ")".repeat(MOST_NESTING + 1));
        assert_eq!(tokens(&deep), vec![]);
        let fine = format!("{}x{}; gh", "$(".repeat(MOST_NESTING - 1), ")".repeat(MOST_NESTING - 1));
        assert_eq!(words(&fine), ["~$(…)", ";", "gh"]);
    }

    /// Only a `~` the shell expands is marked: not a quoted one.
    #[test]
    fn knows_a_tilde_the_shell_expands() {
        let tilde = |line: &str| tokens(line).into_iter().filter_map(|t| if let Token::Word(w) = t { Some(w.tilde) } else { None }).collect::<Vec<_>>();
        assert_eq!(tilde("cd ~/x \"~/x\" '~' a~"), [false, true, false, false, false]);
    }

    /// Redirections that keep errors out of the output are tokens; the rest are dropped.
    #[test]
    fn knows_which_redirections_hide_errors() {
        let hides = |line: &str| tokens(line).iter().filter(|t| matches!(t, Token::HidesErrors)).count();
        for line in ["cd a 2>/dev/null", "cd a 2>>log", "cd a &>/dev/null", "cd a &>>log", "cd a >/dev/null 2>&1", "cd a >&/dev/null", "cd a 2>&-", "2>/dev/null cd a", "{ cd a; } 2>/dev/null"] {
            assert_eq!(hides(line), 1, "{line}");
        }
        for line in ["cd a 2>&1", "cd a 2>&1 >/dev/null", "cd a >/dev/null", "cd a >&2", "cd a 1>&2", "cd a <in", "cd a >/dev/null; b 2>&1", "cd a > x && b 2>&1"] {
            assert_eq!(hides(line), 0, "{line}");
        }
        assert_eq!(tokens("cd a 2>/dev/null\nb").iter().filter(|t| matches!(t, Token::Then)).count(), 1);
    }

    /// Whether a word starts a command is known as it's read, not by looking back over the
    /// line for each word: four times the words take about four times as long.
    #[test]
    fn long_lines_are_read_in_linear_time() {
        let lines: [fn(usize) -> String; 6] = [
            |n| "if ".repeat(n),
            |n| format!("{}{}", "a ".repeat(n), "do b ".repeat(n)),
            |n| "! ".repeat(n),
            |n| "for x in a b; do ".repeat(n),
            |n| "a >/dev/null 2>&1 b 2>&- ".repeat(n),
            |n| "x=$(gh pr view 1) ".repeat(n),
        ];
        for (k, line) in lines.iter().enumerate() {
            let took = |n: usize| {
                let text = line(n);
                (0..3)
                    .map(|_| {
                        let start = std::time::Instant::now();
                        std::hint::black_box(tokens(&text));
                        start.elapsed().as_secs_f64()
                    })
                    .fold(f64::MAX, f64::min)
            };
            // A few milliseconds each, which a busy machine (GitHub's) can double: measured again
            // when it's over. Looking back for each word would take sixteen times as long, always.
            let mut tries = (0..8).map(|_| (took(2_000), took(8_000)));
            let linear = |&(small, big): &(f64, f64)| big < small * 5.0 + 0.002;
            let first = tries.next().unwrap();
            assert!(linear(&first) || tries.any(|t| linear(&t)), "line {k}: 2,000 in {} s, 8,000 in {} s, and as slow 7 more times", first.0, first.1);
        }
    }
}
