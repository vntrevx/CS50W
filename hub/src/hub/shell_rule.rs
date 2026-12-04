//! Shell rule 0 (DESIGN 9.2) and the one shell tokeniser, for every session's shell (the lead's,
//! each lane's and their subagents'). Rule 0 cannot be granted: no `omp usage reset` and no
//! `omp config set` of a reset setting, because those spend a saved usage reset and no session
//! spends on its own. A line that runs the session's own bridge tool by name (`cataly_lead`,
//! `cataly_lane`), which OMP offers only as a direct call, is refused with a pointer to that call.
//! The `cataly` CLI is not judged here: the control socket's roles refuse a session's owner verbs
//! (DESIGN 8). Rule 0 guards against mistakes, not against deliberate escape.

use std::collections::HashMap;

/// Commands that run another command named among their arguments: after one of them every later
/// word of the segment is judged as a possible command.
const RUNNERS: [&str; 18] = [
    "env", "sudo", "xargs", "eval", "ssh", "sh", "bash", "zsh", "dash", "ksh", "timeout", "nohup",
    "nice", "exec", "command", "time", "stdbuf", "setsid",
];
/// Runners that take a command line as one word (`sh -c '…'`, `eval '…'`, `ssh host '…'`): their
/// words with spaces are judged as command lines. Other commands' words with spaces are text.
const CODE: [&str; 7] = ["eval", "ssh", "sh", "bash", "zsh", "dash", "ksh"];
/// Shell keywords after which the next word stands in command position.
const KEYWORDS: [&str; 9] = [
    "if", "then", "else", "elif", "while", "until", "do", "!", "{",
];
/// Nesting depth for quoted commands and command substitutions.
const NESTING: usize = 4;

/// One shell line as simple-command segments of words, the way the shell splits it: `;`, `&`, `|`,
/// `(`, `)`, backquotes, `$(` and line breaks end a segment; quotes are removed and backslash
/// escapes applied; `${…}` stays in its word. A quoted word keeps its spaces.
fn segments(command: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    let end_word = |words: &mut Vec<String>, word: &mut String, started: &mut bool| {
        if *started {
            words.push(std::mem::take(word));
            *started = false;
        }
    };
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\')
                if chars
                    .peek()
                    .is_some_and(|n| matches!(n, '"' | '\\' | '$' | '`')) =>
            {
                word.extend(chars.next());
            }
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => (quote, started) = (Some(c), true),
            (None, '\\') => {
                if let Some(next) = chars.next().filter(|n| *n != '\n') {
                    word.push(next);
                    started = true;
                }
            }
            (None, '$') if chars.peek() == Some(&'{') => {
                word.push('$');
                for inner in chars.by_ref() {
                    word.push(inner);
                    if inner == '}' {
                        break;
                    }
                }
                started = true;
            }
            (None, c)
                if matches!(c, ';' | '&' | '|' | '(' | ')' | '`' | '\n')
                    || (c == '$' && chars.peek() == Some(&'(')) =>
            {
                end_word(&mut words, &mut word, &mut started);
                if !words.is_empty() {
                    out.push(std::mem::take(&mut words));
                }
            }
            (None, c) if c.is_whitespace() => end_word(&mut words, &mut word, &mut started),
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    end_word(&mut words, &mut word, &mut started);
    if !words.is_empty() {
        out.push(words);
    }
    out
}

/// `NAME=value` as (name, value), when `word` is an assignment.
fn assignment(word: &str) -> Option<(&str, &str)> {
    let (name, value) = word.split_once('=')?;
    let mut chars = name.chars();
    let first = chars.next()?;
    ((first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some((name, value))
}

/// `word` with `$NAME` and `${NAME}` replaced from the assignments seen so far; `None` when it still
/// expands something the hub cannot know (another variable, a substitution).
fn resolve(word: &str, vars: &HashMap<String, String>) -> Option<String> {
    let mut out = String::new();
    let mut rest = word;
    while let Some(at) = rest.find('$') {
        out.push_str(rest.get(..at)?);
        let after = rest.get(at + 1..)?;
        let (name, tail) = if let Some(braced) = after.strip_prefix('{') {
            let close = braced.find('}')?;
            (braced.get(..close)?, braced.get(close + 1..)?)
        } else {
            let len = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            (after.get(..len)?, after.get(len..)?)
        };
        out.push_str(vars.get(name)?);
        rest = tail;
    }
    out.push_str(rest);
    Some(out)
}

fn base(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Whether the words after `omp` ask it to spend a saved reset: `usage` and `reset` in any order, or
/// `config set` of a `*Resets*` setting.
fn omp_spends(args: &[String]) -> bool {
    let has = |w: &str| args.iter().any(|a| a == w);
    (has("usage") && has("reset"))
        || (has("config") && has("set") && args.iter().any(|a| a.to_lowercase().contains("resets")))
}

/// Rule 0 for one segment whose words are already resolved where they can be.
fn segment_blocked(raw: &[String], words: &[Option<String>], depth: usize) -> bool {
    // A substitution inside any word runs too.
    let nested = raw
        .iter()
        .any(|w| (w.contains("$(") || w.contains('`')) && blocked_at(w, depth + 1));
    let start = words
        .iter()
        .take_while(|w| w.as_deref().is_some_and(|w| KEYWORDS.contains(&w)))
        .count();
    let words = words.get(start..).unwrap_or_default();
    let Some(first) = words.first() else {
        return nested;
    };
    let rest = |from: usize| -> Vec<String> {
        words
            .iter()
            .skip(from)
            .map(|w| w.clone().unwrap_or_default())
            .collect()
    };
    // A command word the hub cannot resolve fails closed on a spend after it.
    let blocked_here = |i: usize, word: &Option<String>| match word {
        Some(w) => base(w) == "omp" && omp_spends(&rest(i + 1)),
        None => omp_spends(&rest(i + 1)),
    };
    let runner = first
        .as_deref()
        .is_some_and(|c| RUNNERS.contains(&base(c)) || c.starts_with(['<', '>']));
    let later = || words.iter().enumerate().skip(1);
    // A runner that takes a command line in one word, anywhere a runner puts it in command position.
    let code = |w: &Option<String>| w.as_deref().is_some_and(|w| CODE.contains(&base(w)));
    let runs_code = code(first) || (runner && later().any(|(_, w)| code(w)));
    nested
        || blocked_here(0, first)
        || (runner && later().any(|(i, w)| blocked_here(i, w)))
        || (runs_code
            && later().any(|(_, w)| {
                w.as_deref()
                    .is_some_and(|w| w.chars().any(char::is_whitespace) && blocked_at(w, depth + 1))
            }))
}

fn blocked_at(command: &str, depth: usize) -> bool {
    if depth > NESTING {
        return true;
    }
    let mut vars = HashMap::new();
    segments(command).iter().any(|words| {
        let mut at = 0;
        while let Some((name, value)) = words.get(at).and_then(|w| assignment(w)) {
            if let Some(v) = resolve(value, &vars) {
                vars.insert(name.to_string(), v);
            } else {
                vars.remove(name);
            }
            at += 1;
        }
        let resolved: Vec<Option<String>> =
            words.iter().skip(at).map(|w| resolve(w, &vars)).collect();
        segment_blocked(words, &resolved, depth)
    })
}

/// The built-in rule 0 (DESIGN 9.2): whether `command` would spend a saved reset.
pub(crate) fn rule_zero(command: &str) -> bool {
    blocked_at(command, 0)
}

/// Whether a segment of `command` runs the session's own bridge tool `tool` by name, past leading
/// assignments. OMP offers that tool only as a direct call (`loadMode: essential`, DESIGN 12.2 A13),
/// so in the shell the name is no command: the shell veto refuses such a line before OMP would ask
/// about it and tells the model to call the tool. A path or a runner in front reaches a program on
/// `PATH` and is judged as usual; the Cataly CLI never matches.
pub(crate) fn runs_tool(command: &str, tool: &str) -> bool {
    segments(command).iter().any(|words| {
        words
            .iter()
            .find(|w| assignment(w).is_none())
            .is_some_and(|w| w == tool)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_tokeniser_splits_like_the_shell() {
        assert_eq!(
            segments(r#"a 'b c' "d\"e" x\ y; f|g && $(h i) `j`"#),
            [
                vec!["a", "b c", "d\"e", "x y"],
                vec!["f"],
                vec!["g"],
                vec!["h", "i"],
                vec!["j"]
            ]
        );
        assert_eq!(segments("echo ${a}b $c"), [vec!["echo", "${a}b", "$c"]]);
    }

    #[test]
    fn rule_zero_ignores_order_and_follows_indirection() {
        for cmd in [
            "omp usage reset",
            "omp usage --json reset",
            "omp usage -p anthropic reset",
            "omp config set claudeResets.autoRedeem5h yes",
            "x; /usr/bin/omp usage reset",
            "o=omp; $o usage reset",
            "o=om; ${o}p usage reset",
            "$TOOL usage reset",
            "env FOO=1 omp usage reset",
            "sudo omp usage reset",
            "echo x | xargs omp usage reset",
            "sh -c 'omp usage reset'",
            "env bash -c 'omp usage reset'",
            "eval 'omp usage reset'",
            "ssh box 'omp usage reset'",
            "ssh box omp usage reset",
            "echo \"$(omp usage reset)\"",
            "if true; then omp usage reset; fi",
            "while ! omp usage reset; do :; done",
            "o\\mp usage reset",
            "x=1 /opt/bin/omp usage reset",
        ] {
            assert!(rule_zero(cmd), "{cmd}");
        }
        // The `cataly` CLI is the roles' business (DESIGN 8), and words that only name a command
        // are text: rule 0 refused all of these before 0.2.9.
        for cmd in [
            "cataly status",
            "cataly slot build -- cargo test",
            "cataly lane close x",
            "x; cataly lead stop",
            "c=cataly; $c lane close x",
            "$TOOL lane close x",
            "env FOO=1 cataly job disable a",
            "sh -c 'cataly voice restart'",
            "if true; then cataly telegram release r; fi",
            "grep -n 'omp usage reset' DESIGN.md",
            "git commit -m \"omp usage reset is refused\"",
            "find . -name 'omp*' -exec grep 'usage reset' {} +",
            "watch -n 5 'cataly status'",
            "if [ -f x ]; then cat x; fi",
            "omp usage --json",
            "omp config set theme dark",
            "ls $HOME && $PYTHON -m pip install x",
        ] {
            assert!(!rule_zero(cmd), "{cmd}");
        }
    }

    #[test]
    fn every_runner_in_front_of_a_spend_is_refused() {
        for prefix in [
            "env",
            "sudo",
            "xargs",
            "timeout 5",
            "nohup",
            "nice -n 5",
            "exec",
            "command",
            "time",
            "stdbuf -oL",
            "setsid",
            "ssh box",
        ] {
            let cmd = format!("{prefix} omp usage reset");
            assert!(rule_zero(&cmd), "{cmd}");
        }
        for cmd in ["find . -name x", "watch -n1 ls", "timeout 5 cargo test"] {
            assert!(!rule_zero(cmd), "{cmd}");
        }
    }

    #[test]
    fn a_line_that_runs_the_sessions_own_tool_by_name_is_found() {
        // The owner's lead's lines (DESIGN 12.2 A13), with redirections, pipes and chains.
        for cmd in [
            "cataly_lead onboarding.start 2>&1; echo ---; cataly_lead requests 2>&1",
            "cataly_lead question.ask --help 2>&1 | head -30",
            "cataly_lead --help 2>&1 | head -60",
            "cataly_lead request.close --id 1 --text \"a; b\" 2>&1; cataly_lead request.next --id 2",
            "ls && X=1 cataly_lead requests",
            "cataly_lead requests; cataly lead send hi",
        ] {
            assert!(runs_tool(cmd, "cataly_lead"), "{cmd}");
        }
        assert!(runs_tool(
            "cataly_lane report --kind progress",
            "cataly_lane"
        ));
        for cmd in [
            "cataly lead send hi",
            "cataly onboarding.start",
            "/usr/bin/cataly_lead requests",
            "env cataly_lead requests",
            "grep -rn cataly_lead src",
            "echo 'cataly_lead requests'",
            "cataly_lane report",
            "",
        ] {
            assert!(!runs_tool(cmd, "cataly_lead"), "{cmd}");
        }
    }
}
