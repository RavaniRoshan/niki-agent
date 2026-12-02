//! A small lexer that colours fenced code by token class.
//!
//! It knows keywords, strings, comments and numbers for the languages a coding
//! session shows most, and nothing deeper: no grammar, no type resolution. A
//! fence with an unknown or missing language stays one plain run. The only
//! state carried between lines is an open block comment, which the caller
//! keeps per fence.

use super::markdown::{MarkdownTheme, Span, SpanStyle};

/// What a language's tokens look like.
#[derive(Debug)]
struct Language {
    keywords: &'static [&'static str],
    line_comment: &'static [&'static str],
    block_comment: Option<(&'static str, &'static str)>,
    quotes: &'static [char],
}

const RUST: Language = Language {
    keywords: &[
        "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum",
        "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move",
        "mut", "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait",
        "true", "type", "unsafe", "use", "where", "while", "Some", "None", "Ok", "Err",
    ],
    line_comment: &["//"],
    block_comment: Some(("/*", "*/")),
    quotes: &['"'],
};

const PYTHON: Language = Language {
    keywords: &[
        "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import",
        "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise", "return", "True",
        "try", "while", "with", "yield", "self",
    ],
    line_comment: &["#"],
    block_comment: None,
    quotes: &['"', '\''],
};

const SCRIPT: Language = Language {
    keywords: &[
        "async",
        "await",
        "break",
        "case",
        "catch",
        "class",
        "const",
        "continue",
        "default",
        "delete",
        "do",
        "else",
        "export",
        "extends",
        "false",
        "finally",
        "for",
        "from",
        "function",
        "if",
        "import",
        "in",
        "instanceof",
        "interface",
        "let",
        "new",
        "null",
        "of",
        "return",
        "static",
        "super",
        "switch",
        "this",
        "throw",
        "true",
        "try",
        "type",
        "typeof",
        "undefined",
        "var",
        "void",
        "while",
        "yield",
        "enum",
        "implements",
        "readonly",
    ],
    line_comment: &["//"],
    block_comment: Some(("/*", "*/")),
    quotes: &['"', '\'', '`'],
};

const GO: Language = Language {
    keywords: &[
        "break",
        "case",
        "chan",
        "const",
        "continue",
        "default",
        "defer",
        "else",
        "fallthrough",
        "false",
        "for",
        "func",
        "go",
        "goto",
        "if",
        "import",
        "interface",
        "map",
        "nil",
        "package",
        "range",
        "return",
        "select",
        "struct",
        "switch",
        "true",
        "type",
        "var",
    ],
    line_comment: &["//"],
    block_comment: Some(("/*", "*/")),
    quotes: &['"', '`', '\''],
};

const C_LIKE: Language = Language {
    keywords: &[
        "auto",
        "bool",
        "break",
        "case",
        "catch",
        "char",
        "class",
        "const",
        "continue",
        "default",
        "delete",
        "do",
        "double",
        "else",
        "enum",
        "extends",
        "extern",
        "false",
        "final",
        "float",
        "for",
        "if",
        "implements",
        "import",
        "int",
        "interface",
        "long",
        "namespace",
        "new",
        "null",
        "nullptr",
        "package",
        "private",
        "protected",
        "public",
        "return",
        "short",
        "signed",
        "sizeof",
        "static",
        "struct",
        "super",
        "switch",
        "template",
        "this",
        "throw",
        "true",
        "try",
        "typedef",
        "union",
        "unsigned",
        "using",
        "virtual",
        "void",
        "volatile",
        "while",
        "fun",
        "val",
        "var",
        "when",
        "object",
    ],
    line_comment: &["//"],
    block_comment: Some(("/*", "*/")),
    quotes: &['"', '\''],
};

const SHELL: Language = Language {
    keywords: &[
        "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function", "if",
        "in", "local", "return", "then", "until", "while", "set", "unset", "readonly",
    ],
    line_comment: &["#"],
    block_comment: None,
    quotes: &['"', '\''],
};

const DATA: Language = Language {
    keywords: &["true", "false", "null", "yes", "no", "on", "off"],
    line_comment: &["#"],
    block_comment: None,
    quotes: &['"', '\''],
};

const SQL: Language = Language {
    keywords: &[
        "select",
        "from",
        "where",
        "insert",
        "into",
        "values",
        "update",
        "set",
        "delete",
        "create",
        "table",
        "drop",
        "alter",
        "index",
        "join",
        "left",
        "right",
        "inner",
        "outer",
        "on",
        "and",
        "or",
        "not",
        "null",
        "is",
        "in",
        "as",
        "group",
        "by",
        "order",
        "limit",
        "having",
        "distinct",
        "primary",
        "key",
        "references",
        "default",
        "returning",
        "with",
    ],
    line_comment: &["--"],
    block_comment: Some(("/*", "*/")),
    quotes: &['\''],
};

const RUBY: Language = Language {
    keywords: &[
        "begin", "class", "def", "do", "else", "elsif", "end", "ensure", "false", "if", "in",
        "module", "nil", "not", "or", "and", "rescue", "return", "self", "then", "true", "unless",
        "until", "when", "while", "yield", "require",
    ],
    line_comment: &["#"],
    block_comment: None,
    quotes: &['"', '\''],
};

/// The language a fence's info string names, if this lexer knows it.
fn language(info: &str) -> Option<&'static Language> {
    let name = info
        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    Some(match name.as_str() {
        "rust" | "rs" => &RUST,
        "python" | "py" | "python3" => &PYTHON,
        "javascript" | "js" | "jsx" | "mjs" | "cjs" | "typescript" | "ts" | "tsx" => &SCRIPT,
        "go" | "golang" => &GO,
        "c" | "h" | "cpp" | "c++" | "cc" | "hpp" | "java" | "kotlin" | "kt" | "cs" | "csharp"
        | "swift" | "scala" | "dart" => &C_LIKE,
        "sh" | "bash" | "zsh" | "shell" | "console" | "fish" | "ps1" | "powershell" => &SHELL,
        "json" | "jsonc" | "toml" | "yaml" | "yml" | "ini" => &DATA,
        "sql" | "postgres" | "postgresql" | "sqlite" | "mysql" => &SQL,
        "ruby" | "rb" => &RUBY,
        _ => return None,
    })
}

/// A highlighter for one fence: its language and whether a block comment is
/// still open from an earlier line.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Highlighter {
    language: Option<&'static Language>,
    in_block_comment: bool,
}

impl Highlighter {
    /// A highlighter for a fence opened with `info` after the backticks.
    pub(crate) fn for_info(info: &str) -> Self {
        Self {
            language: language(info.trim()),
            in_block_comment: false,
        }
    }

    /// The styled runs for one line of code.
    pub(crate) fn line(&mut self, line: &str, theme: &MarkdownTheme) -> Vec<Span> {
        let Some(language) = self.language else {
            return vec![Span {
                text: line.to_owned(),
                style: theme.code,
            }];
        };
        let mut spans: Vec<Span> = Vec::new();
        let push = |spans: &mut Vec<Span>, text: &str, style: SpanStyle| {
            if text.is_empty() {
                return;
            }
            if let Some(last) = spans.last_mut() {
                if last.style == style {
                    last.text.push_str(text);
                    return;
                }
            }
            spans.push(Span {
                text: text.to_owned(),
                style,
            });
        };
        let mut rest = line;
        // Case matters for most languages; SQL keywords are written either way.
        let fold_case = std::ptr::eq(language, &SQL);
        while !rest.is_empty() {
            if self.in_block_comment {
                let close = language.block_comment.map_or("*/", |(_, close)| close);
                match rest.find(close) {
                    Some(at) => {
                        let end = at + close.len();
                        push(&mut spans, &rest[..end], theme.code_comment);
                        rest = &rest[end..];
                        self.in_block_comment = false;
                    }
                    None => {
                        push(&mut spans, rest, theme.code_comment);
                        rest = "";
                    }
                }
                continue;
            }
            if let Some(prefix) = language
                .line_comment
                .iter()
                .find(|prefix| rest.starts_with(**prefix))
            {
                let _ = prefix;
                push(&mut spans, rest, theme.code_comment);
                break;
            }
            if let Some((open, _)) = language.block_comment {
                if rest.starts_with(open) {
                    self.in_block_comment = true;
                    push(&mut spans, open, theme.code_comment);
                    rest = &rest[open.len()..];
                    continue;
                }
            }
            let first = rest.chars().next().unwrap_or(' ');
            if language.quotes.contains(&first) {
                let end = string_end(rest, first);
                push(&mut spans, &rest[..end], theme.code_string);
                rest = &rest[end..];
                continue;
            }
            if first.is_ascii_digit() {
                let end = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '_'))
                    .unwrap_or(rest.len());
                push(&mut spans, &rest[..end], theme.code_number);
                rest = &rest[end..];
                continue;
            }
            if first.is_alphabetic() || first == '_' {
                let end = rest
                    .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                let word = &rest[..end];
                let keyword = if fold_case {
                    language
                        .keywords
                        .iter()
                        .any(|keyword| keyword.eq_ignore_ascii_case(word))
                } else {
                    language.keywords.contains(&word)
                };
                push(
                    &mut spans,
                    word,
                    if keyword {
                        theme.code_keyword
                    } else {
                        theme.code
                    },
                );
                rest = &rest[end..];
                continue;
            }
            let end = first.len_utf8();
            push(&mut spans, &rest[..end], theme.code);
            rest = &rest[end..];
        }
        spans
    }
}

/// The byte just past a string opened by `quote` at the start of `text`, or
/// the end of the line when it does not close there.
fn string_end(text: &str, quote: char) -> usize {
    let mut escaped = false;
    for (index, character) in text.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if character == quote {
            return index + character.len_utf8();
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classes(info: &str, line: &str) -> Vec<(String, &'static str)> {
        let theme = MarkdownTheme::plain();
        let mut highlighter = Highlighter::for_info(info);
        highlighter
            .line(line, &theme)
            .into_iter()
            .map(|span| {
                let class = if span.style == theme.code_keyword {
                    "keyword"
                } else if span.style == theme.code_string {
                    "string"
                } else if span.style == theme.code_comment {
                    "comment"
                } else if span.style == theme.code_number {
                    "number"
                } else {
                    "code"
                };
                (span.text, class)
            })
            .collect()
    }

    #[test]
    fn rust_tokens_get_their_classes_and_the_text_is_unchanged() {
        let line = r#"let x = "a\"b" + 42; // why"#;
        let spans = classes("rust", line);
        let text: String = spans.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(text, line);
        assert!(spans.contains(&("let".to_owned(), "keyword")));
        assert!(spans.contains(&(r#""a\"b""#.to_owned(), "string")));
        assert!(spans.contains(&("42".to_owned(), "number")));
        assert!(spans.contains(&("// why".to_owned(), "comment")));
    }

    #[test]
    fn a_block_comment_carries_across_lines_of_one_fence() {
        let theme = MarkdownTheme::plain();
        let mut highlighter = Highlighter::for_info("ts");
        let first = highlighter.line("const a = 1; /* start", &theme);
        assert_eq!(
            first.last().map(|span| span.style),
            Some(theme.code_comment)
        );
        let second = highlighter.line("still comment */ return a", &theme);
        assert_eq!(second[0].text, "still comment */");
        assert_eq!(second[0].style, theme.code_comment);
        assert!(
            second
                .iter()
                .any(|span| span.text == "return" && span.style == theme.code_keyword)
        );
    }

    #[test]
    fn an_unknown_language_is_one_plain_run_and_sql_folds_case() {
        assert_eq!(
            classes("brainfuck", "+++ let"),
            [("+++ let".to_owned(), "code")]
        );
        assert!(classes("sql", "SELECT id FROM t").contains(&("SELECT".to_owned(), "keyword")));
        assert!(classes("python", "def f(): # note").contains(&("# note".to_owned(), "comment")));
        assert!(classes("bash", "echo 'hi' # x").contains(&("'hi'".to_owned(), "string")));
    }
}
