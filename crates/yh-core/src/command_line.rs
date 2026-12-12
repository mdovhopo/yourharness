//! A shell command line split as the shell splits it, for reading what Claude's Bash calls ran
//! (`forge::Shell`): its words, quotes taken off, and the operators between its commands.
//! Not a shell: nothing is expanded. What would expand (`$X`, `$(…)`, `` `…` ``, a glob) makes
//! its word not `literal`, so whoever reads it can tell a word it knows from one it doesn't.
//! Heredoc bodies are skipped, redirections dropped with their targets, and a command
//! substitution is one opaque piece of its word, never commands of the line's own.

/// A word of the line, its quotes taken off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    /// What the command got, when `literal`; else the word with what would expand left raw.
    pub text: String,
    /// Nothing in it expands: `text` is what the command got.
    pub literal: bool,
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
    /// `;;`, `;&`, `;;&`: the end of a `case` item.
    CaseEnd,
    /// `(`, and `)`: a subshell (or, in a `case`, the end of a pattern).
    Open,
    Close,
}

/// The tokens of a command line.
pub fn tokens(text: &str) -> Vec<Token> {
    let mut lexer = Lexer { chars: text.chars().collect(), i: 0, heredocs: vec![] };
    lexer.lex(false)
}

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
    /// Heredocs whose bodies start after the next newline: (delimiter, strip tabs).
    heredocs: Vec<(String, bool)>,
}

impl Lexer {
    fn peek(&self, k: usize) -> Option<char> {
        self.chars.get(self.i + k).copied()
    }

    /// Tokens up to the end, or (`nested`, inside `$(…)`) up to its unmatched `)`, eaten.
    fn lex(&mut self, nested: bool) -> Vec<Token> {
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
                    if matches!(out.last(), Some(Token::Word(_) | Token::Close)) {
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
                    while let Some(c) = self.peek(0) {
                        self.i += 1;
                        if c == '\'' {
                            break;
                        }
                        w.text.push(c);
                    }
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
                    self.dollar(w);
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
                _ => {}
            }
            // Operators: each ends the word before it.
            match c {
                ';' => {
                    self.end_word(&mut out, &mut word, &mut next, &mut cases);
                    let (n, token) = match (self.peek(1), self.peek(2)) {
                        (Some(';'), Some('&')) => (3, Token::CaseEnd),
                        (Some(';'), _) | (Some('&'), _) => (2, Token::CaseEnd),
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
                    word = Some(Word { text: format!("{c}(…)"), literal: false });
                }
                '<' | '>' => {
                    // `2>&1`: the digits before were its file descriptor, not a word.
                    if word.as_ref().is_some_and(|w| w.literal && !w.text.is_empty() && w.text.chars().all(|c| c.is_ascii_digit())) {
                        word = None;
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
                    } else if self.peek(1) == Some('(') {
                        // `(( i++ ))`: arithmetic, one word.
                        self.i += 2;
                        let inner = self.balanced();
                        self.i += usize::from(self.peek(0) == Some(')'));
                        word = Some(Word { text: format!("(({inner}))"), literal: false });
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
                        self.heredocs.clear();
                        return out;
                    }
                    out.push(Token::Close);
                }
                c => {
                    word.get_or_insert_with(literal).text.push(c);
                    self.i += 1;
                }
            }
        }
        self.end_word(&mut out, &mut word, &mut next, &mut cases);
        out
    }

    /// The word read so far: a token, a redirection's target (gone), or a heredoc's delimiter.
    fn end_word(&mut self, out: &mut Vec<Token>, word: &mut Option<Word>, next: &mut Next, cases: &mut usize) {
        let Some(w) = word.take() else { return };
        match std::mem::replace(next, Next::Word) {
            Next::Word => {
                let starts = matches!(out.last(), None | Some(Token::Then | Token::Background | Token::And | Token::Or | Token::Pipe | Token::CaseEnd | Token::Open));
                if starts && w.literal {
                    match w.text.as_str() {
                        "case" => *cases += 1,
                        "esac" => *cases = cases.saturating_sub(1),
                        _ => {}
                    }
                }
                out.push(Token::Word(w));
            }
            Next::Target => {}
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
                    Some(e) if "$`\"\\".contains(e) => {
                        w.text.push(e);
                        self.i += 2;
                    }
                    _ => {
                        w.text.push('\\');
                        self.i += 1;
                    }
                },
                '$' => self.dollar(w),
                '`' => self.backticks(w),
                c => {
                    w.text.push(c);
                    self.i += 1;
                }
            }
        }
    }

    /// `$` and what it expands: `$(…)` (read as a line of its own, quotes, heredocs and all,
    /// then left out), `${…}`, `$NAME`, `$'…'` (quotes, not an expansion).
    fn dollar(&mut self, w: &mut Word) {
        match self.peek(1) {
            Some('(') => {
                self.i += 2;
                self.lex(true);
                w.literal = false;
                w.text.push_str("$(…)");
            }
            Some('{') => {
                self.i += 2;
                let mut inner = Word { text: String::new(), literal: false };
                let mut depth = 0;
                while let Some(c) = self.peek(0) {
                    match c {
                        '}' if depth == 0 => {
                            self.i += 1;
                            break;
                        }
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                    match c {
                        '\'' => {
                            self.i += 1;
                            while self.peek(0).is_some_and(|c| c != '\'') {
                                self.i += 1;
                            }
                            self.i += 1;
                        }
                        '"' => self.double_quoted(&mut inner),
                        '$' => self.dollar(&mut inner),
                        '`' => self.backticks(&mut inner),
                        '\\' => self.i += 2,
                        _ => self.i += 1,
                    }
                }
                w.literal = false;
                w.text.push_str("${…}");
            }
            Some('\'') => {
                self.i += 2;
                while let Some(c) = self.peek(0) {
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

    /// `` `…` ``: to the next backtick not escaped; left out.
    fn backticks(&mut self, w: &mut Word) {
        self.i += 1;
        while let Some(c) = self.peek(0) {
            self.i += if c == '\\' { 2 } else { 1 };
            if c == '`' {
                break;
            }
        }
        w.literal = false;
        w.text.push_str("`…`");
    }

    /// What's up to the `)` matching one just read (eaten), quotes kept as they were.
    fn balanced(&mut self) -> String {
        let mut text = String::new();
        let mut depth = 0;
        while let Some(c) = self.peek(0) {
            self.i += 1;
            match c {
                ')' if depth == 0 => return text,
                '(' => depth += 1,
                ')' => depth -= 1,
                '\\' => {
                    text.push(c);
                    if let Some(e) = self.peek(0) {
                        text.push(e);
                        self.i += 1;
                    }
                    continue;
                }
                '\'' | '"' => {
                    text.push(c);
                    while let Some(q) = self.peek(0) {
                        self.i += 1;
                        text.push(q);
                        if q == c {
                            break;
                        }
                    }
                    continue;
                }
                _ => {}
            }
            text.push(c);
        }
        text
    }
}

fn literal() -> Word {
    Word { text: String::new(), literal: true }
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
                Token::CaseEnd => ";;".into(),
                Token::Open => "(".into(),
                Token::Close => ")".into(),
            })
            .collect()
    }

    #[test]
    fn splits_as_the_shell_does() {
        assert_eq!(words(r#"gh pr comment -b "A & B; C" 105"#), ["gh", "pr", "comment", "-b", "A & B; C", "105"]);
        assert_eq!(words("a && b || c | d; e & f"), ["a", "&&", "b", "||", "c", "|", "d", ";", "e", "&", "f"]);
        assert_eq!(words("gh pr view 2>&1 > /tmp/x <in"), ["gh", "pr", "view"]);
        assert_eq!(words("gh pr view 12 &>log; x"), ["gh", "pr", "view", "12", ";", "x"]);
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
        assert_eq!(words("(( i++ )); z"), ["~(( i++ ))", ";", "z"]);
        assert_eq!(words("diff <(gh pr diff 1) b"), ["diff", "~<(…)", "b"]);
        assert_eq!(words("echo $'it\\'s'; z"), ["echo", "it's", ";", "z"]);
        assert_eq!(words("# gh pr merge 1\nz # c"), ["z"]);
        assert_eq!(words("cd ${HOME}/x *.rs"), ["cd", "~${…}/x", "~*.rs"]);
    }
}
