//! Splitting a shell command line into simple commands, so command rules can be checked on each part.
//!
//! This is not a shell. It understands words, quotes, escapes, the separators `;` `&&` `||` `|` `&` and newlines,
//! redirects, leading `NAME=value` assignments and `cd`. Anything it can't see through (command substitution,
//! subshells, here-documents, control flow, programs that run other commands such as `sh -c`, `xargs` or `env`)
//! makes the line *opaque*: the policy then asks instead of allowing. Safety does not depend on this parser being
//! right; the sandbox does that. It only decides when it's reasonable not to ask.

use std::path::{Path, PathBuf};

/// A parsed command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandLine {
    pub commands: Vec<SimpleCommand>,
    /// Files written by output redirects (`> f`, `>> f`, `&> f`), relative to the starting directory unless
    /// absolute. `/dev/null` and friends are left out.
    pub writes: Vec<PathBuf>,
    /// Files read by input redirects (`< f`).
    pub reads: Vec<PathBuf>,
    /// Why the line can't be fully checked, if it can't.
    pub opaque: Option<String>,
}

/// One program with its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimpleCommand {
    /// Words after quote removal. A word with `$` expansions keeps its raw text (`$HOME`), so it never equals
    /// a literal rule argument.
    pub argv: Vec<String>,
    /// The directory it runs in relative to the start, after any `cd` earlier on the line; `None` if unknown.
    pub dir: Option<PathBuf>,
}

/// Programs that run other commands given as arguments, or change how they run.
const WRAPPERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "fish", "csh", "tcsh", "eval", "exec", "source", ".",
    "xargs", "env", "sudo", "doas", "su", "nohup", "timeout", "time", "nice", "ionice", "stdbuf",
    "command", "builtin", "watch", "parallel", "setsid", "chroot", "unbuffer", "script", "trap",
    "alias", "function",
];

/// Shell keywords: a line using them is a program, not a list of commands.
const KEYWORDS: &[&str] = &[
    "if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "select", "in", "{", "}", "[[", "]]", "coproc",
];

/// Assignments that change which program runs or what it loads.
fn dangerous_assignment(name: &str) -> bool {
    matches!(
        name,
        "PATH" | "BASH_ENV" | "ENV" | "IFS" | "PROMPT_COMMAND" | "SHELLOPTS"
    ) || name.starts_with("LD_")
        || name.starts_with("DYLD_")
        || name.starts_with("GIT_")
}

#[derive(Debug, Default)]
struct Word {
    text: String,
    /// Contains a `$` expansion.
    dynamic: bool,
    /// Contains an unquoted glob character.
    glob: bool,
    /// Has any quoted part (so `2` in `"2">f` is not a file descriptor).
    quoted: bool,
    /// Length of `text` when the first quoted or escaped part began.
    first_quote: Option<usize>,
}

impl Word {
    fn quote(&mut self) {
        self.quoted = true;
        self.first_quote.get_or_insert(self.text.len());
    }
}

/// The variable name if `w` is `NAME=value` with the `NAME=` part unquoted.
fn assignment(w: &Word) -> Option<&str> {
    let (name, _) = w.text.split_once('=')?;
    let unquoted = w.first_quote.is_none_or(|q| q > name.len());
    (unquoted && is_name(name)).then_some(name)
}

#[derive(Debug)]
enum Tok {
    Word(Word),
    /// `;` `&&` `||` `|` `|&` `&`, and newlines as `;`.
    Sep,
    /// A redirect operator: `<`, `>`, `>>`, `>|`, `<>`, `&>`, `&>>`, `<<`, `<<-`, `<<<`, `>&`, `<&`.
    Redirect(&'static str),
}

/// Parses `line`. `home` expands a leading `~` in `cd` targets and redirect paths.
pub fn parse_command_line(line: &str, home: Option<&Path>) -> CommandLine {
    let mut out = CommandLine::default();
    let toks = lex(line, &mut out.opaque);
    let mut dir = Some(PathBuf::new());
    let mut argv: Vec<Word> = Vec::new();
    let mut redirect: Option<&'static str> = None;

    let mut toks = toks.into_iter();
    loop {
        let tok = match (redirect.take(), toks.next()) {
            (Some(op), Some(Tok::Word(w))) => {
                redirect_target(op, &w, dir.as_deref(), home, &mut out);
                continue;
            }
            (Some(_), other) => {
                set(&mut out.opaque, "a redirect without a target");
                other
            }
            (None, other) => other,
        };
        match tok {
            Some(Tok::Word(w)) => {
                if argv.is_empty()
                    && let Some(name) = assignment(&w)
                {
                    if dangerous_assignment(name) {
                        set(&mut out.opaque, format!("it sets {name}"));
                    }
                    continue;
                }
                argv.push(w);
            }
            Some(Tok::Redirect(op)) => redirect = Some(op),
            Some(Tok::Sep) => finish(std::mem::take(&mut argv), &mut dir, home, &mut out),
            None => {
                finish(std::mem::take(&mut argv), &mut dir, home, &mut out);
                break;
            }
        }
    }
    out
}

fn finish(
    mut argv: Vec<Word>,
    dir: &mut Option<PathBuf>,
    home: Option<&Path>,
    out: &mut CommandLine,
) {
    if argv.first().is_some_and(|w| w.text == "!" && !w.quoted) {
        argv.remove(0);
    }
    let Some(first) = argv.first() else {
        return;
    };
    let program = first
        .text
        .rsplit('/')
        .next()
        .unwrap_or(&first.text)
        .to_owned();
    if first.dynamic || first.glob {
        set(&mut out.opaque, "the program name is computed");
    } else if !first.quoted && KEYWORDS.contains(&program.as_str()) {
        set(&mut out.opaque, format!("it uses shell syntax ({program})"));
    } else if WRAPPERS.contains(&program.as_str()) {
        set(&mut out.opaque, format!("{program} runs other commands"));
    } else if program == "find"
        && argv
            .iter()
            .any(|w| matches!(w.text.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir"))
    {
        set(&mut out.opaque, "find -exec runs other commands");
    } else if program == "git"
        && argv
            .iter()
            .skip(1)
            .any(|w| w.text == "-c" || w.text.starts_with("--config-env"))
    {
        set(&mut out.opaque, "git -c can run arbitrary commands");
    }
    let here = dir.clone();
    match program.as_str() {
        "cd" | "pushd" => {
            let target = argv.iter().skip(1).find(|w| !w.text.starts_with('-'));
            *dir = match target {
                None => home.map(Path::to_path_buf),
                Some(t) if t.dynamic || t.glob => None,
                // An absolute target is known even after an unknown one; a relative one needs a known base.
                Some(t) => dir
                    .as_ref()
                    .map(|d| d.join(expand(&t.text, home)))
                    .or_else(|| Some(expand(&t.text, home)).filter(|p| p.is_absolute())),
            };
        }
        "popd" => *dir = None,
        _ => {}
    }
    out.commands.push(SimpleCommand {
        argv: argv.into_iter().map(|w| w.text).collect(),
        dir: here,
    });
}

fn redirect_target(
    op: &'static str,
    w: &Word,
    dir: Option<&Path>,
    home: Option<&Path>,
    out: &mut CommandLine,
) {
    match op {
        "<<" | "<<-" => return set(&mut out.opaque, "it uses a here-document"),
        "<<<" => return,
        ">&" | "<&" if w.text == "-" || w.text.chars().all(|c| c.is_ascii_digit()) => return,
        _ => {}
    }
    if w.dynamic || w.glob {
        return set(&mut out.opaque, "a redirect goes to a computed path");
    }
    let path = expand(&w.text, home);
    if path.starts_with("/dev/")
        && matches!(
            w.text.as_str(),
            "/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/tty"
        )
    {
        return;
    }
    let path = match dir {
        Some(d) => d.join(path),
        None if path.is_absolute() => path,
        None => {
            return set(
                &mut out.opaque,
                "a redirect path depends on an unknown directory",
            );
        }
    };
    if op == "<" {
        out.reads.push(path);
    } else {
        out.writes.push(path);
    }
}

fn lex(line: &str, opaque: &mut Option<String>) -> Vec<Tok> {
    let chars: Vec<char> = line.chars().collect();
    let mut toks = Vec::new();
    let mut cur: Option<Word> = None;
    let mut i = 0;
    let flush = |cur: &mut Option<Word>, toks: &mut Vec<Tok>| {
        if let Some(w) = cur.take() {
            toks.push(Tok::Word(w));
        }
    };
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            ' ' | '\t' | '\r' => {
                flush(&mut cur, &mut toks);
                i += 1;
            }
            '\n' => {
                flush(&mut cur, &mut toks);
                toks.push(Tok::Sep);
                i += 1;
            }
            '#' if cur.is_none() => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '\\' => {
                match next {
                    Some('\n') => {}
                    Some(n) => {
                        let w = cur.get_or_insert_with(Word::default);
                        w.text.push(n);
                        w.quote();
                    }
                    None => {}
                }
                i += 2;
            }
            '\'' => {
                let w = cur.get_or_insert_with(Word::default);
                w.quote();
                let Some(end) = chars[i + 1..].iter().position(|&c| c == '\'') else {
                    set(opaque, "it has an unterminated quote");
                    break;
                };
                w.text.extend(&chars[i + 1..i + 1 + end]);
                i += end + 2;
            }
            '"' => {
                let w = cur.get_or_insert_with(Word::default);
                w.quote();
                i += 1;
                let mut closed = false;
                while i < chars.len() {
                    match chars[i] {
                        '"' => {
                            closed = true;
                            i += 1;
                            break;
                        }
                        '\\' if matches!(chars.get(i + 1), Some('$' | '`' | '"' | '\\' | '\n')) => {
                            if chars[i + 1] != '\n' {
                                w.text.push(chars[i + 1]);
                            }
                            i += 2;
                        }
                        '$' => {
                            dollar(&chars, i, w, opaque);
                            i += 1;
                        }
                        '`' => {
                            set(opaque, "it uses command substitution");
                            w.text.push('`');
                            i += 1;
                        }
                        ch => {
                            w.text.push(ch);
                            i += 1;
                        }
                    }
                }
                if !closed {
                    set(opaque, "it has an unterminated quote");
                }
            }
            '$' => {
                let w = cur.get_or_insert_with(Word::default);
                dollar(&chars, i, w, opaque);
                i += 1;
            }
            '`' => {
                set(opaque, "it uses command substitution");
                cur.get_or_insert_with(Word::default).text.push('`');
                i += 1;
            }
            '(' | ')' => {
                set(opaque, "it uses a subshell or process substitution");
                flush(&mut cur, &mut toks);
                i += 1;
            }
            ';' => {
                flush(&mut cur, &mut toks);
                if next == Some(';') {
                    set(opaque, "it uses shell syntax (;;)");
                }
                toks.push(Tok::Sep);
                i += 1;
            }
            '|' => {
                flush(&mut cur, &mut toks);
                toks.push(Tok::Sep);
                i += if matches!(next, Some('|' | '&')) {
                    2
                } else {
                    1
                };
            }
            '&' => {
                flush(&mut cur, &mut toks);
                match (next, chars.get(i + 2)) {
                    (Some('&'), _) => {
                        toks.push(Tok::Sep);
                        i += 2;
                    }
                    (Some('>'), Some('>')) => {
                        toks.push(Tok::Redirect("&>>"));
                        i += 3;
                    }
                    (Some('>'), _) => {
                        toks.push(Tok::Redirect("&>"));
                        i += 2;
                    }
                    _ => {
                        toks.push(Tok::Sep);
                        i += 1;
                    }
                }
            }
            '<' | '>' => {
                // A word of digits right before the operator is a file descriptor (`2>`), not an argument.
                if cur.as_ref().is_some_and(|w| {
                    !w.quoted && !w.text.is_empty() && w.text.chars().all(|c| c.is_ascii_digit())
                }) {
                    cur = None;
                }
                flush(&mut cur, &mut toks);
                let rest: String = chars[i..chars.len().min(i + 3)].iter().collect();
                let op = [
                    "<<<", "<<-", "&>>", ">>", ">|", ">&", "<&", "<<", "<>", "<", ">",
                ]
                .into_iter()
                .find(|op| rest.starts_with(op))
                .unwrap_or(">");
                toks.push(Tok::Redirect(op));
                i += op.len();
            }
            '*' | '?' | '[' => {
                let w = cur.get_or_insert_with(Word::default);
                w.glob = true;
                w.text.push(c);
                i += 1;
            }
            _ => {
                cur.get_or_insert_with(Word::default).text.push(c);
                i += 1;
            }
        }
    }
    flush(&mut cur, &mut toks);
    toks
}

/// `$` at `chars[i]`, unquoted or inside double quotes.
fn dollar(chars: &[char], i: usize, w: &mut Word, opaque: &mut Option<String>) {
    match chars.get(i + 1) {
        Some('(') => set(opaque, "it uses command substitution"),
        Some(c) if c.is_ascii_alphanumeric() || "_{@*#?$!-'\"".contains(*c) => w.dynamic = true,
        _ => {}
    }
    w.text.push('$');
}

fn set(opaque: &mut Option<String>, why: impl Into<String>) {
    if opaque.is_none() {
        *opaque = Some(why.into());
    }
}

fn is_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `~` and `~/x` to the home directory; other paths unchanged.
fn expand(path: &str, home: Option<&Path>) -> PathBuf {
    match (path, home) {
        ("~", Some(h)) => h.to_path_buf(),
        (p, Some(h)) if p.starts_with("~/") => h.join(&p[2..]),
        (p, _) => PathBuf::from(p),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argvs(line: &str) -> Vec<Vec<String>> {
        let parsed = parse_command_line(line, None);
        assert_eq!(parsed.opaque, None, "{line}");
        parsed.commands.into_iter().map(|c| c.argv).collect()
    }

    fn opaque(line: &str) -> String {
        parse_command_line(line, None)
            .opaque
            .unwrap_or_else(|| panic!("{line} should be opaque"))
    }

    #[test]
    fn splits_lists_and_pipelines() {
        assert_eq!(
            argvs("cargo test --quiet 2>&1 | tail -n 20 && git status; echo 'a b' \"c d\"\nls"),
            vec![
                vec!["cargo", "test", "--quiet"],
                vec!["tail", "-n", "20"],
                vec!["git", "status"],
                vec!["echo", "a b", "c d"],
                vec!["ls"],
            ]
        );
        assert_eq!(
            argvs("a || b & c |& d"),
            vec![vec!["a"], vec!["b"], vec!["c"], vec!["d"]]
        );
        assert_eq!(
            argvs("RUST_BACKTRACE=1 cargo test # comment"),
            vec![vec!["cargo", "test"]]
        );
        assert_eq!(argvs("echo a\\ b x\\;y"), vec![vec!["echo", "a b", "x;y"]]);
        assert_eq!(argvs("FLAGS=\"-a -b\" X='y' make"), vec![vec!["make"]]);
        assert_eq!(argvs("\"FOO=1\" make"), vec![vec!["FOO=1", "make"]]);
        assert_eq!(argvs("! grep -q x f"), vec![vec!["grep", "-q", "x", "f"]]);
    }

    #[test]
    fn expansions_keep_their_raw_text() {
        let p = parse_command_line("git $SUB --force \"$HOME/x\"", None);
        assert_eq!(p.opaque, None);
        assert_eq!(
            p.commands[0].argv,
            vec!["git", "$SUB", "--force", "$HOME/x"]
        );
        assert_eq!(
            argvs("echo '$(not run)' cost\\$5"),
            vec![vec!["echo", "$(not run)", "cost$5"]]
        );
    }

    #[test]
    fn redirects_are_files_not_arguments() {
        let p = parse_command_line(
            "cd sub && sort < in.txt > out.txt 2>/dev/null; echo x >> ~/log &> both",
            Some(Path::new("/home/u")),
        );
        assert_eq!(p.opaque, None);
        assert_eq!(p.commands[1].argv, vec!["sort"]);
        assert_eq!(p.commands[1].dir, Some(PathBuf::from("sub")));
        assert_eq!(p.reads, vec![PathBuf::from("sub/in.txt")]);
        assert_eq!(
            p.writes,
            vec![
                PathBuf::from("sub/out.txt"),
                PathBuf::from("/home/u/log"),
                PathBuf::from("sub/both")
            ]
        );
        assert_eq!(argvs("make 2>&1 >&2 1>&-"), vec![vec!["make"]]);
        assert_eq!(argvs("echo \"2\">f").len(), 1);
        assert_eq!(
            parse_command_line("echo \"2\">f", None).commands[0].argv,
            vec!["echo", "2"]
        );
    }

    #[test]
    fn what_it_cannot_see_through_is_opaque() {
        for line in [
            "echo $(rm -rf ~)",
            "echo `id`",
            "(cd x && make)",
            "diff <(ls a) <(ls b)",
            "cat > f <<'EOF'\nhi\nEOF",
            "bash -c 'git push'",
            "sh script.sh",
            "env FOO=1 make",
            "xargs rm < list",
            "sudo make install",
            "timeout 5 make",
            "find . -name x -exec rm {} ;",
            "git -c core.pager=evil log",
            "for f in *; do echo $f; done",
            "if true; then ls; fi",
            "PATH=. ls",
            "LD_PRELOAD=x.so ls",
            "GIT_SSH_COMMAND=evil git fetch",
            "$CMD arg",
            "./*.sh",
            "echo 'unterminated",
            "echo x > $OUT",
            "cd $DIR && echo x > f",
        ] {
            let why = opaque(line);
            assert!(!why.is_empty(), "{line}");
        }
    }

    #[test]
    fn cd_moves_later_commands() {
        let p = parse_command_line(
            "cd a/b && make && cd .. && ls && cd && pwd",
            Some(Path::new("/h")),
        );
        let dirs: Vec<_> = p.commands.iter().map(|c| c.dir.clone()).collect();
        assert_eq!(
            dirs,
            vec![
                Some(PathBuf::new()),
                Some(PathBuf::from("a/b")),
                Some(PathBuf::from("a/b")),
                Some(PathBuf::from("a/b/..")),
                Some(PathBuf::from("a/b/..")),
                Some(PathBuf::from("/h")),
            ]
        );
    }
}
