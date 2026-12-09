//! `s/old/new/flags` typed in the composer, with the syntax of POSIX/GNU sed's `s` command.
//!
//! Supported, as in `sed` (without `-E`): any punctuation character as the delimiter, with `\`
//! before it for a literal one; a basic regular expression (`\( \) \{ \} \| \+ \?` are operators,
//! a bare `( ) { } | + ?` is literal, `*` first in the expression is literal, `^` and `$` anchor
//! only at the ends, `[...]` brackets with POSIX classes, and the GNU `\w \W \s \S \b \B \< \>`);
//! in the replacement `&` (or `\0`), `\1` to `\9`, `\n`, `\t`, `\&` and `\\`. The only flag is `g`,
//! and it is optional; so is the final delimiter: `s/a/b` means `s/a/b/`.
//! The dot matches a newline, as in POSIX. Back-references inside the pattern (`\(a\)\1`) are not
//! available: the regex engine is linear-time on purpose, so no message can stall the window.
use regex::{Regex, RegexBuilder};

/// One piece of the replacement text.
#[derive(Debug, PartialEq)]
enum Piece {
    Text(String),
    Group(usize),
}

/// A parsed `s` command.
#[derive(Debug)]
pub struct Sed {
    regex: Regex,
    replacement: Vec<Piece>,
    global: bool,
}

/// What composer text turned out to be.
#[derive(Debug)]
pub enum Parsed {
    /// Ordinary text (including a half-typed `s/a`): send it as a message.
    NotSed,
    /// Complete `s/…/…/…` that sed itself would refuse; the message says why.
    Invalid(String),
    Command(Sed),
}

/// Split `rest` at the first two unescaped `delimiter`s; the second may be missing. `\<delimiter>` becomes the delimiter
/// itself (kept escaped when it is a pattern metacharacter, so it still means itself); every
/// other backslash pair is kept for the later stages. The third part is whatever follows.
fn fields(rest: &[char], delimiter: char) -> Option<(String, String, String)> {
    let mut parts = [String::new(), String::new(), String::new()];
    let (mut part, mut i) = (0, 0);
    while i < rest.len() {
        let c = rest[i];
        if part < 2 && c == delimiter {
            part += 1;
        } else if c == '\\' && part < 2 {
            match rest.get(i + 1) {
                Some(&next) if next == delimiter => {
                    if part == 0 && ".*[]^$".contains(next) {
                        parts[part].push('\\');
                    }
                    parts[part].push(next);
                }
                Some(&next) => {
                    parts[part].push('\\');
                    parts[part].push(next);
                }
                None => return None,
            }
            i += 1;
        } else {
            parts[part].push(c);
        }
        i += 1;
    }
    let [pattern, replacement, flags] = parts;
    (part >= 1).then_some((pattern, replacement, flags))
}

/// A POSIX basic regular expression as the `regex` crate's syntax.
fn pattern(source: &str) -> Result<String, String> {
    let c: Vec<char> = source.chars().collect();
    let (mut out, mut i, mut start) = (String::new(), 0, true);
    while i < c.len() {
        let ch = c[i];
        i += 1;
        let mut keep_start = false;
        match ch {
            '\\' => {
                let Some(&next) = c.get(i) else { return Err("Trailing backslash".into()) };
                i += 1;
                match next {
                    '(' | '|' => {
                        out.push(next);
                        keep_start = true;
                    }
                    ')' | '{' | '}' | '+' | '?' => out.push(next),
                    '<' | '>' => out.push_str("\\b"),
                    '`' => out.push_str("\\A"),
                    '\'' => out.push_str("\\z"),
                    'n' => out.push_str("\\n"),
                    't' => out.push_str("\\t"),
                    'w' | 'W' | 's' | 'S' | 'b' | 'B' => {
                        out.push('\\');
                        out.push(next);
                    }
                    '1'..='9' => return Err("Back-references in the pattern are not supported".into()),
                    other if other.is_alphanumeric() => return Err(format!("Unknown escape \\{other}")),
                    other => out.push_str(&regex::escape(&other.to_string())),
                }
            }
            '[' => {
                let mut j = i;
                let mut set = String::from("[");
                if c.get(j) == Some(&'^') {
                    set.push('^');
                    j += 1;
                }
                let mut first = true;
                loop {
                    let Some(&item) = c.get(j) else { return Err("Unmatched [".into()) };
                    j += 1;
                    if item == ']' && !first {
                        break;
                    }
                    first = false;
                    if item == '[' && matches!(c.get(j), Some(':')) {
                        let tail: String = c[j + 1..].iter().collect();
                        let Some(end) = tail.find(":]") else { return Err("Unmatched [".into()) };
                        let class = &tail[..end];
                        if !["alnum", "alpha", "blank", "cntrl", "digit", "graph", "lower", "print", "punct", "space", "upper", "xdigit"]
                            .contains(&class)
                        {
                            return Err("Invalid character class name".into());
                        }
                        set.push_str(&format!("[:{class}:]"));
                        j += 1 + tail[..end].chars().count() + 2;
                    } else if item == '[' && matches!(c.get(j), Some('.' | '=')) {
                        return Err("Collating symbols and equivalence classes are not supported".into());
                    } else if matches!(item, '\\' | '[' | ']' | '&' | '~' | '^') {
                        set.push('\\');
                        set.push(item);
                    } else {
                        set.push(item);
                    }
                }
                set.push(']');
                out.push_str(&set);
                i = j;
            }
            '*' if start => out.push_str("\\*"),
            '*' | '.' => out.push(ch),
            '^' if start => {
                out.push('^');
                keep_start = true;
            }
            '$' if i == c.len() || (c[i] == '\\' && matches!(c.get(i + 1), Some(')' | '|'))) => out.push('$'),
            '^' | '$' | '(' | ')' | '{' | '}' | '|' | '+' | '?' => {
                out.push('\\');
                out.push(ch);
            }
            other => out.push_str(&regex::escape(&other.to_string())),
        }
        start = keep_start;
    }
    Ok(out)
}

fn replacement(source: &str, groups: usize) -> Result<Vec<Piece>, String> {
    let mut pieces: Vec<Piece> = Vec::new();
    let mut push = |piece: Piece| match (pieces.last_mut(), piece) {
        (Some(Piece::Text(text)), Piece::Text(more)) => text.push_str(&more),
        (_, piece) => pieces.push(piece),
    };
    let mut chars = source.chars();
    while let Some(c) = chars.next() {
        match c {
            '&' => push(Piece::Group(0)),
            '\\' => match chars.next() {
                Some(d @ '0'..='9') => {
                    let n = d as usize - '0' as usize;
                    if n > groups {
                        return Err(format!("Invalid reference \\{n} on `s' command's RHS"));
                    }
                    push(Piece::Group(n));
                }
                Some('n') | Some('\n') => push(Piece::Text("\n".into())),
                Some('t') => push(Piece::Text("\t".into())),
                Some(other) => push(Piece::Text(other.to_string())),
                None => return Err("Trailing backslash".into()),
            },
            other => push(Piece::Text(other.to_string())),
        }
    }
    Ok(pieces)
}

pub fn parse(text: &str) -> Parsed {
    let text = text.trim();
    let mut chars = text.chars();
    if chars.next() != Some('s') || text.contains('\n') {
        return Parsed::NotSed;
    }
    // Letters and digits as delimiters would turn "sorry, so sad" into a command.
    let Some(delimiter) = chars.next().filter(|d| !d.is_alphanumeric() && !d.is_whitespace() && *d != '\\') else {
        return Parsed::NotSed;
    };
    let rest: Vec<char> = chars.collect();
    let Some((source, with, flags)) = fields(&rest, delimiter) else {
        return Parsed::NotSed;
    };
    let global = match flags.as_str() {
        "" => false,
        "g" => true,
        _ => return Parsed::Invalid("Unknown option to `s'".into()),
    };
    if source.is_empty() {
        return Parsed::Invalid("No previous regular expression".into());
    }
    let built = pattern(&source).and_then(|p| {
        RegexBuilder::new(&p)
            .dot_matches_new_line(true)
            .size_limit(1 << 20)
            .build()
            .map_err(|_| "Invalid regular expression".to_string())
    });
    let regex = match built {
        Ok(regex) => regex,
        Err(message) => return Parsed::Invalid(message),
    };
    match replacement(&with, regex.captures_len() - 1) {
        Ok(replacement) => Parsed::Command(Sed { regex, replacement, global }),
        Err(message) => Parsed::Invalid(message),
    }
}

impl Sed {
    /// `input` with the substitution made, or None when nothing matched.
    pub fn apply(&self, input: &str) -> Option<String> {
        let (mut out, mut last, mut changed) = (String::new(), 0, false);
        for captures in self.regex.captures_iter(input) {
            let whole = captures.get(0)?;
            out.push_str(&input[last..whole.start()]);
            for piece in &self.replacement {
                match piece {
                    Piece::Text(text) => out.push_str(text),
                    Piece::Group(n) => out.push_str(captures.get(*n).map_or("", |g| g.as_str())),
                }
            }
            (last, changed) = (whole.end(), true);
            if !self.global {
                break;
            }
        }
        changed.then(|| {
            out.push_str(&input[last..]);
            out
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(command: &str, input: &str) -> Option<String> {
        match parse(command) {
            Parsed::Command(sed) => sed.apply(input),
            other => panic!("{command:?} should be a command, got {other:?}"),
        }
    }
    fn invalid(command: &str) -> String {
        match parse(command) {
            Parsed::Invalid(message) => message,
            other => panic!("{command:?} should be refused, got {other:?}"),
        }
    }

    #[test]
    fn substitutes_the_first_match_unless_told_otherwise() {
        assert_eq!(run("s/cat/dog/", "cat cat cat").unwrap(), "dog cat cat");
        assert_eq!(run("s/cat/dog/g", "cat cat cat").unwrap(), "dog dog dog");
        assert_eq!(run("s/cat/dog", "cat cat").unwrap(), "dog cat", "the closing delimiter is optional");
        assert_eq!(run("s/cat/dog/ ", "cat cat").unwrap(), "dog cat");
        assert_eq!(run("s/cat/", "a cat").unwrap(), "a ", "an empty replacement deletes");
        assert_eq!(run("s/cat//g", "cat cat").unwrap(), " ");
        assert_eq!(run("s/cat/dog/", "a bird"), None);
    }

    #[test]
    fn any_punctuation_delimiter_and_escaped_delimiters_work() {
        assert_eq!(run("s|a/b|c|", "x a/b y").unwrap(), "x c y");
        assert_eq!(run(r"s/a\/b/c/", "x a/b y").unwrap(), "x c y");
        assert_eq!(run(r"s/a/b\/c/", "a").unwrap(), "b/c");
        assert_eq!(run(r"s.a\.b.X.", "a.b axb").unwrap(), "X axb", "an escaped dot delimiter is a literal dot");
        assert_eq!(run("s,a,b,", "a").unwrap(), "b");
    }

    #[test]
    fn the_replacement_has_ampersand_groups_and_escapes() {
        assert_eq!(run("s/o/[&]/g", "foo").unwrap(), "f[o][o]");
        assert_eq!(run(r"s/o/\&/", "foo").unwrap(), "f&o");
        assert_eq!(run(r"s/\(a\)\(b\)/\2\1/", "xab").unwrap(), "xba");
        assert_eq!(run(r"s/b/\0\0/", "abc").unwrap(), "abbc");
        assert_eq!(run(r"s/ /\n/g", "a b").unwrap(), "a\nb");
        assert_eq!(run(r"s/a/\\/", "a").unwrap(), "\\");
        assert_eq!(run("s/a//", "banana").unwrap(), "bnana");
    }

    #[test]
    fn the_pattern_is_a_basic_regular_expression() {
        // ERE operators are literal in a BRE, and the backslashed forms are the operators.
        assert_eq!(run("s/a+/X/", "aa a+").unwrap(), "aa X");
        assert_eq!(run(r"s/a\+/X/", "aa a+").unwrap(), "X a+");
        assert_eq!(run("s/(a)/X/", "(a)").unwrap(), "X");
        assert_eq!(run(r"s/a\|b/X/g", "abc").unwrap(), "XXc");
        assert_eq!(run(r"s/a\{2\}/X/", "aaa").unwrap(), "Xa");
        assert_eq!(run("s/a{2}/X/", "aa a{2}").unwrap(), "aa X");
        assert_eq!(run("s/*/X/", "a*b").unwrap(), "aXb", "a leading star is literal");
        assert_eq!(run("s/a*/X/", "baaa").unwrap(), "Xbaaa");
        assert_eq!(run("s/^a/X/", "aa").unwrap(), "Xa");
        assert_eq!(run("s/a$/X/", "aa").unwrap(), "aX");
        assert_eq!(run("s/a^b/X/", "a^b").unwrap(), "X", "^ in the middle is literal");
        assert_eq!(run("s/a$b/X/", "a$b").unwrap(), "X", "$ in the middle is literal");
        assert_eq!(run("s/.*/X/", "a b").unwrap(), "X");
        assert_eq!(run(r"s/\<a/X/g", "a ba a").unwrap(), "X ba X");
        assert_eq!(run(r"s/\w\+/X/g", "ab cd").unwrap(), "X X");
        assert_eq!(run("s/[0-9][0-9]*/N/g", "a1 b22").unwrap(), "aN bN");
        assert_eq!(run("s/[[:upper:]]/_/g", "aBc").unwrap(), "a_c");
        assert_eq!(run("s/[]x]/_/g", "a]x").unwrap(), "a__");
        assert_eq!(run(r"s/[\.]/_/g", r"a\b.c").unwrap(), "a_b_c", "a backslash in brackets is literal");
        assert_eq!(run(r"s/\./!/", "a.b").unwrap(), "a!b");
    }

    #[test]
    fn empty_matches_follow_gnu_sed() {
        assert_eq!(run("s/x*/-/g", "abc").unwrap(), "-a-b-c-");
        assert_eq!(run("s/b*/-/g", "abc").unwrap(), "-a-c-");
    }

    #[test]
    fn text_that_is_not_a_complete_command_is_an_ordinary_message() {
        for text in ["hello", "sorry about that", "so, s o", "s/a", "s", "s/", "s a b ", "/s/a/b/", "s/a/b/\ns/c/d/"] {
            assert!(matches!(parse(text), Parsed::NotSed), "{text:?}");
        }
    }

    #[test]
    fn what_sed_would_refuse_is_refused() {
        assert!(invalid("s/a/b/x").contains("Unknown option"));
        for flags in ["gg", "i", "I", "m", "p", "2", "2g", "g2"] {
            assert!(invalid(&format!("s/a/b/{flags}")).contains("Unknown option"), "{flags}");
        }
        assert!(invalid("s//b/").contains("No previous"));
        assert!(invalid(r"s/a/\1/").contains("Invalid reference \\1"));
        assert!(invalid(r"s/\(a\)/\2/").contains("Invalid reference \\2"));
        assert!(invalid(r"s/\(a\)\1/b/").contains("Back-references"));
        assert!(invalid("s/[a/b/").contains("Unmatched ["));
        assert!(invalid(r"s/a\{2/b/").contains("Invalid regular expression"));
        assert!(invalid(r"s/\d/b/").contains("Unknown escape"));
    }

    #[test]
    fn flags_are_optional_and_only_g_exists() {
        assert_eq!(run("s/a/b", "aa").unwrap(), "ba");
        assert_eq!(run("s/a/b/", "aa").unwrap(), "ba");
        assert_eq!(run("s/a/b/g", "aa").unwrap(), "bb");
        assert_eq!(run("  s/a/b/g  ", "aa").unwrap(), "bb", "surrounding spaces are ignored");
        assert_eq!(run("s/a/", "aa").unwrap(), "a", "no replacement text deletes");
        assert_eq!(run("s/a//g", "aaa").unwrap(), "");
        assert_eq!(run("s/a/b/g", "A"), None, "matching is case-sensitive: there is no i flag");
        for flags in ["G", "gi", "ig", "g/", "g;", "gp", "w", "e", "x", "g g"] {
            assert!(invalid(&format!("s/a/b/{flags}")).contains("Unknown option"), "{flags:?}");
        }
    }

    #[test]
    fn an_unfinished_command_is_finished_for_you() {
        assert_eq!(run("s/hello/bye", "hello world").unwrap(), "bye world");
        assert_eq!(run("s|a/b|c", "a/b").unwrap(), "c", "with another delimiter");
        assert_eq!(run(r"s/a/b\/", "a").unwrap(), "b/", "a trailing escaped delimiter is text, not the end");
        assert!(matches!(parse("s/"), Parsed::NotSed));
        assert!(matches!(parse("s/abc"), Parsed::NotSed), "no replacement part yet");
        assert!(matches!(parse(r"s/abc\"), Parsed::NotSed), "a dangling backslash while typing");
    }

    #[test]
    fn spaces_and_unicode_are_ordinary_characters() {
        assert_eq!(run("s/ /_/g", "a b c").unwrap(), "a_b_c");
        assert_eq!(run("s/é/e/g", "été").unwrap(), "ete");
        assert_eq!(run("s/😀/🙂/", "hi 😀").unwrap(), "hi 🙂");
        assert_eq!(run("s/./X/g", "héé").unwrap(), "XXX", "a dot matches one character, not one byte");
        assert_eq!(run("s/.*/[&]/", "a\nb").unwrap(), "[a\nb]", "the dot matches a newline, as in POSIX");
        assert_eq!(run("s/ü$/u/", "grüü").unwrap(), "grüu");
    }

    #[test]
    fn empty_and_degenerate_input() {
        assert_eq!(run("s/^/> /", "quote").unwrap(), "> quote");
        assert_eq!(run("s/$/!/", "wow").unwrap(), "wow!");
        assert_eq!(run("s/^$/x/", "").unwrap(), "x", "an empty message matches ^$");
        assert_eq!(run("s/a/b/g", ""), None);
        assert_eq!(run("s/x*/-/", "abc").unwrap(), "-abc");
        assert_eq!(run("s/.*//", "gone").unwrap(), "", "the result may be empty (the composer refuses to send it)");
        assert_eq!(run("s/a/&&/g", "aa").unwrap(), "aaaa");
        assert_eq!(run(r"s/\(a\)\|b/[\1]/g", "ab").unwrap(), "[a][]", "an unmatched group is empty");
    }

    #[test]
    fn delimiters_that_are_pattern_characters_still_work_as_text() {
        assert_eq!(run(r"s*a\*b*X*", "a*b").unwrap(), "X");
        assert_eq!(run(r"s^a\^b^X^", "a^b").unwrap(), "X");
        assert_eq!(run(r"s$a\$b$X$", "a$b").unwrap(), "X");
        assert_eq!(run(r"s+a\+b+X+", "a+b aab").unwrap(), "X aab", "an escaped + delimiter is a literal plus");
        assert_eq!(run(r"s(a\(b(X(", "a(b").unwrap(), "X");
        assert_eq!(run(r"s?a\?b?X?", "a?b").unwrap(), "X");
        for delimiter in [':', '#', '@', '!', ',', ';', '%', '~', '-', '=', '_'] {
            let command = format!("s{delimiter}a{delimiter}b{delimiter}g");
            assert_eq!(run(&command, "aa").unwrap(), "bb", "{delimiter}");
        }
    }

    #[test]
    fn bracket_expression_edge_cases() {
        assert_eq!(run("s/[^a]/X/g", "abc").unwrap(), "aXX");
        assert_eq!(run("s/[^]a]/X/g", "a]b").unwrap(), "a]X", "] first in the set is literal");
        assert_eq!(run("s/[a-c]/X/g", "abcd").unwrap(), "XXXd");
        assert_eq!(run("s/[-a]/X/g", "-ab").unwrap(), "XXb", "a leading - is literal");
        assert_eq!(run("s/[a-]/X/g", "-ab").unwrap(), "XXb");
        assert_eq!(run(r"s/[[:digit:]]\+/N/g", "a12b3").unwrap(), "aNbN");
        assert_eq!(run("s/[[:space:][:punct:]]/_/g", "a, b").unwrap(), "a__b");
        assert_eq!(run("s/[$.*]/X/g", "$.*a").unwrap(), "XXXa", "metacharacters are literal inside brackets");
        assert_eq!(run("s/[(){}|+?]/X/g", "(){}|+?").unwrap(), "XXXXXXX");
        assert_eq!(run("s/[&~]/X/g", "&~").unwrap(), "XX", "regex-crate set operators are plain characters");
        assert!(invalid("s/[[:nope:]]/x/").contains("Invalid character class"));
        assert!(invalid("s/[[:ALPHA:]]/x/").contains("Invalid character class"), "class names are lowercase");
        assert!(invalid("s/[[.a.]]/x/").contains("not supported"));
        assert!(invalid("s/[abc/x/").contains("Unmatched ["));
        assert!(invalid("s/[[:alpha:/x/").contains("Unmatched ["));
    }

    #[test]
    fn group_and_anchor_edge_cases() {
        assert_eq!(run(r"s/\(.\)\(.\)/\2\1/g", "abcd").unwrap(), "badc");
        assert_eq!(run(r"s/\(\(a\)b\)/\1-\2/", "ab").unwrap(), "ab-a", "nested groups count by opening parenthesis");
        assert_eq!(run(r"s/\(^a\)/X/", "aa").unwrap(), "Xa", "^ after the opening parenthesis anchors");
        assert_eq!(run(r"s/\(a$\)/X/", "aa").unwrap(), "aX", "$ before the closing parenthesis anchors");
        assert_eq!(run(r"s/a\|^b/X/g", "bab").unwrap(), "XXb", "^ after an alternation anchors");
        assert_eq!(run(r"s/\(*a\)/X/", "*a").unwrap(), "X", "* right after the opening parenthesis is literal");
        assert_eq!(run(r"s/^*a/X/", "*a").unwrap(), "X", "* right after ^ is literal");
        assert_eq!(run(r"s/a\{1,2\}/X/", "aaa").unwrap(), "Xa");
        assert_eq!(run(r"s/a\{2,\}/X/", "aaaa").unwrap(), "X");
        assert_eq!(run(r"s/\bcat\b/dog/g", "cat concat cat").unwrap(), "dog concat dog");
        assert_eq!(run(r"s/\<c/X/g", "cat c").unwrap(), "Xat X");
        assert_eq!(run(r"s/t\>/X/g", "cat tt").unwrap(), "caX tX");
        assert_eq!(run(r"s/\s\+/ /g", "a \t  b").unwrap(), "a b");
        assert_eq!(run(r"s/\W/_/g", "a-b").unwrap(), "a_b");
        assert_eq!(run(r"s/a\nb/X/", "a\nb").unwrap(), "X", r"\n matches a newline");
        assert!(invalid(r"s/\(a/x/").contains("Invalid regular expression"));
        assert!(invalid(r"s/a\)/x/").contains("Invalid regular expression"));
    }

    #[test]
    fn replacement_edge_cases() {
        assert_eq!(run(r"s/a/\//", "a").unwrap(), "/", "escaped delimiter");
        assert_eq!(run(r"s/a/\n\t/", "a").unwrap(), "\n\t");
        assert_eq!(run(r"s/a/x\ny/", "a").unwrap(), "x\ny");
        assert_eq!(run(r"s/a/\q/", "a").unwrap(), "q", "an unknown escape is the character itself");
        assert_eq!(run(r"s/a/\\\\/", "a").unwrap(), r"\\", "two escaped backslashes");
        assert_eq!(run(r"s/\(a\)/\1\1\1/", "a").unwrap(), "aaa");
        assert_eq!(run(r"s/\(a\)/\10/", "a").unwrap(), "a0", "only one digit follows the backslash");
        assert_eq!(run("s/a/$1/", "a").unwrap(), "$1", "no dollar expansion");
        assert_eq!(run("s/a/${x}/", "a").unwrap(), "${x}");
        assert_eq!(run(r"s/a/[\&]/", "a").unwrap(), "[&]");
        assert!(invalid(r"s/a/\9/").contains("Invalid reference \\9"));
        let long = "x".repeat(10_000);
        assert_eq!(run(&format!("s/a/{long}/"), "a").unwrap().len(), 10_000);
    }

    #[test]
    fn plain_chat_that_looks_a_little_like_sed_is_left_alone() {
        for text in ["s", "sed", "sure", "s/", "s/a", "s/ ", "S/a/b/", " /s/a/b/", "see s/a/b/", "s a/b/", "😀 s/a/b/", "s/a/b/\nmore"] {
            assert!(!matches!(parse(text), Parsed::Command(_)), "{text:?} must not be a command");
        }
        // Letters, digits and spaces never delimit: "sorry" or "s1a1b1" is not a substitution.
        for text in ["s1a1b1", "sxaxbx", "sorry about that", "s a b"] {
            assert!(matches!(parse(text), Parsed::NotSed), "{text:?}");
        }
    }

    #[test]
    fn pathological_patterns_are_bounded() {
        // Nested repetition is exponential in a backtracking engine; this one is linear.
        let started = std::time::Instant::now();
        let input = "a".repeat(5_000) + "!";
        assert!(run(r"s/\(a*\)*b/X/", &input).is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        // A pattern too large to compile is refused, not allowed to eat memory.
        let huge = r"a\{1000\}".repeat(200);
        assert!(matches!(parse(&format!("s/{huge}/x/")), Parsed::Invalid(_)));
    }
}
