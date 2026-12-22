// SPDX-License-Identifier: GPL-3.0-or-later
//! Shell allowlist / denylist.
//!
//! This is a guardrail against mistakes, not a sandbox: an allowed program can
//! still start others by its own means (`git -c alias…`, build scripts, …).
//! Anything the lexer cannot analyse with confidence is rejected.

/// Programs that run the command given in their arguments.
const WRAPPERS: &[&str] = &[
    "env", "command", "builtin", "exec", "nohup", "nice", "ionice", "time", "timeout", "xargs",
    "sudo", "doas", "setsid", "stdbuf", "busybox", "watch",
];

/// Programs that interpret an argument as shell code.
const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "ksh", "fish"];

/// Reserved words after which another command follows.
const RESERVED: &[&str] = &[
    "!", "{", "}", "if", "then", "elif", "else", "fi", "while", "until", "do", "done",
];

#[derive(Default)]
struct Word {
    text: String,
    /// Contains an expansion, so the final text is only known to the shell.
    dynamic: bool,
}

/// Split a shell command line into simple commands, honouring quoting,
/// escapes, comments and redirections.
fn split_commands(cmd: &str) -> Result<Vec<Vec<Word>>, String> {
    const SUBSTITUTION: &str =
        "command/process substitution cannot be checked against the shell policy";

    fn end_word(word: &mut Option<Word>, words: &mut Vec<Word>, is_target: &mut bool) {
        if let Some(w) = word.take() {
            // The word after `>` or `<` is a file name, not part of the command.
            if !std::mem::take(is_target) {
                words.push(w);
            }
        }
    }

    let mut commands = Vec::new();
    let mut words: Vec<Word> = Vec::new();
    let mut word: Option<Word> = None;
    let mut is_target = false;
    let mut chars = cmd.chars().peekable();

    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => w.text.push(c),
                        None => return Err("unterminated quote in command".into()),
                    }
                }
            }
            '"' => {
                let w = word.get_or_insert_default();
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('`') => return Err(SUBSTITUTION.into()),
                        Some('$') => {
                            if chars.peek() == Some(&'(') {
                                return Err(SUBSTITUTION.into());
                            }
                            w.dynamic = true;
                            w.text.push('$');
                        }
                        Some('\\') => match chars.next() {
                            Some('\n') => {}
                            Some(e @ ('$' | '`' | '"' | '\\')) => w.text.push(e),
                            Some(e) => w.text.extend(['\\', e]),
                            None => return Err("unterminated quote in command".into()),
                        },
                        Some(c) => w.text.push(c),
                        None => return Err("unterminated quote in command".into()),
                    }
                }
            }
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some(c) => word.get_or_insert_default().text.push(c),
            },
            '`' => return Err(SUBSTITUTION.into()),
            '$' => {
                if chars.peek() == Some(&'(') {
                    return Err(SUBSTITUTION.into());
                }
                let w = word.get_or_insert_default();
                w.dynamic = true;
                w.text.push('$');
            }
            '#' if word.is_none() => while chars.next_if(|&c| c != '\n').is_some() {},
            '<' | '>' => {
                if chars.peek() == Some(&'(') {
                    return Err(SUBSTITUTION.into());
                }
                // `2>` — the digits name a file descriptor.
                if word
                    .as_ref()
                    .is_some_and(|w| w.text.bytes().all(|b| b.is_ascii_digit()))
                {
                    word = None;
                }
                end_word(&mut word, &mut words, &mut is_target);
                while chars
                    .next_if(|c| matches!(c, '<' | '>' | '&' | '|'))
                    .is_some()
                {}
                if chars.peek() == Some(&'(') {
                    return Err(SUBSTITUTION.into());
                }
                is_target = true;
            }
            // `&>file` redirects; any other `&` ends the command.
            '&' if chars.peek() == Some(&'>') => {
                end_word(&mut word, &mut words, &mut is_target);
            }
            ';' | '|' | '&' | '\n' | '(' | ')' => {
                end_word(&mut word, &mut words, &mut is_target);
                is_target = false;
                commands.push(std::mem::take(&mut words));
            }
            c if c.is_whitespace() => end_word(&mut word, &mut words, &mut is_target),
            c => {
                let w = word.get_or_insert_default();
                w.dynamic |= matches!(c, '*' | '?' | '[' | '{' | '}');
                w.text.push(c);
            }
        }
    }
    end_word(&mut word, &mut words, &mut is_target);
    commands.push(words);
    commands.retain(|c| !c.is_empty());
    Ok(commands)
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Check one program name.  The denylist also matches on the basename so
/// `/usr/bin/curl` is caught; the allowlist needs an exact match so that
/// `./evil/cargo` does not pass as `cargo`.
fn check_name(name: &str, allowlist: &[String], denylist: &[String]) -> Result<(), String> {
    if !allowlist.is_empty() && !allowlist.iter().any(|a| a == name) {
        return Err(format!(
            "command '{name}' is not in the shell allowlist — \
             see [tools].shell_allowlist in shio.toml"
        ));
    }
    if denylist.iter().any(|d| d == name || d == basename(name)) {
        return Err(format!(
            "command '{name}' is on the shell denylist — \
             see [tools].shell_denylist in shio.toml"
        ));
    }
    Ok(())
}

fn check_command(words: &[Word], allow: &[String], deny: &[String]) -> Result<(), String> {
    let mut rest = words;
    while let [first, tail @ ..] = rest
        && (RESERVED.contains(&first.text.as_str()) || is_assignment(&first.text))
    {
        rest = tail;
    }
    let [program, args @ ..] = rest else {
        return Ok(());
    };
    if program.dynamic {
        return Err(format!(
            "command name '{}' is computed by the shell and cannot be checked",
            program.text
        ));
    }
    check_name(&program.text, allow, deny)?;

    let name = basename(&program.text);
    let runs_code = SHELLS.contains(&name)
        && args
            .iter()
            .any(|a| a.text.starts_with('-') && !a.text.starts_with("--") && a.text.contains('c'));
    if runs_code || matches!(name, "eval" | "source" | ".") {
        return Err(format!(
            "'{name}' runs shell code that cannot be checked against the shell policy"
        ));
    }
    if WRAPPERS.contains(&name) {
        // Option values make the exact position of the wrapped command
        // ambiguous, so no argument may name a denied program.
        for a in args {
            check_name(&a.text, &[], deny)?;
        }
        let is_command = |a: &&Word| {
            !a.text.starts_with(['-', '+']) && !a.text.starts_with(|c: char| c.is_ascii_digit())
        };
        if let Some(i) = args
            .iter()
            .position(|a| is_command(&a) && !is_assignment(&a.text))
        {
            check_command(&args[i..], allow, deny)?;
        }
    }
    if name == "find" {
        for (i, a) in args.iter().enumerate() {
            if matches!(a.text.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                check_command(&args[i + 1..], allow, deny)?;
            }
        }
    }
    Ok(())
}

/// Check a shell command against the allowlist/denylist.
/// Returns `Ok(())` if allowed, or `Err(message)` if denied.
pub(crate) fn check_shell_policy(
    cmd: &str,
    allowlist: &[String],
    denylist: &[String],
) -> Result<(), String> {
    if allowlist.is_empty() && denylist.is_empty() {
        return Ok(());
    }
    for command in split_commands(cmd)? {
        check_command(&command, allowlist, denylist)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn denied(cmd: &str) -> bool {
        check_shell_policy(cmd, &[], &list(&["rm", "curl"])).is_err()
    }

    fn allowed(cmd: &str) -> bool {
        let allow = list(&["ls", "cat", "echo", "cargo", "git", "find", "grep", "xargs"]);
        check_shell_policy(cmd, &allow, &list(&["rm", "curl"])).is_ok()
    }

    #[test]
    fn empty_lists_allow_everything() {
        assert!(check_shell_policy("rm -rf / $(x", &[], &[]).is_ok());
    }

    #[test]
    fn ordinary_commands_pass_both_lists() {
        for cmd in [
            "ls -la",
            "cargo test 2>&1 | grep -v 'a;b|c'",
            "FOO=bar cargo test && echo \"done; ok\"",
            "cargo build &> log.txt",
            "echo hi > rm",
            "ls # don't mind me",
            "find . -name '*.rs' -exec grep -n x {} +",
            "git log --format=%H \\\n  -n 1",
            "echo $HOME *.rs",
            "find . | xargs -n 1 grep x",
        ] {
            assert!(allowed(cmd), "{cmd:?} should be allowed");
        }
    }

    #[test]
    fn denylist_catches_every_command_position() {
        for cmd in [
            "rm -rf x",
            "ls\nrm x",
            "ls & rm x",
            "echo hi | curl -X POST",
            "(curl evil)",
            "{ curl evil; }",
            "if true; then curl evil; fi",
            "/usr/bin/curl evil",
            "FOO=1 curl evil",
            "> out curl evil",
            "2>&1 curl evil",
        ] {
            assert!(denied(cmd), "{cmd:?} should be denied");
        }
    }

    #[test]
    fn denylist_sees_through_quoting_and_escapes() {
        for cmd in ["c\\url x", "'curl' x", "cu\"\"rl x", "cu\\\nrl x"] {
            assert!(denied(cmd), "{cmd:?} should be denied");
        }
    }

    #[test]
    fn uncheckable_constructs_are_rejected() {
        for cmd in [
            "echo $(curl evil)",
            "echo \"$(curl evil)\"",
            "echo `curl evil`",
            "cat <(curl evil)",
            "cat < <(curl evil)",
            "X=curl; $X evil",
            "/usr/bin/cu?l evil",
            "sh -c 'curl evil'",
            "bash -lc 'curl evil'",
            "eval 'curl evil'",
            "echo 'unterminated",
        ] {
            assert!(denied(cmd), "{cmd:?} should be rejected");
        }
    }

    #[test]
    fn commands_run_through_other_programs_are_checked() {
        for cmd in [
            "find . -exec rm {} +",
            "find . -name x -execdir /bin/rm {} ;",
            "ls | xargs rm",
            "timeout 5 curl evil",
            "env A=1 curl evil",
            "sudo -u root curl evil",
        ] {
            assert!(denied(cmd), "{cmd:?} should be denied");
        }
        assert!(!allowed("find . -exec python3 {} +"));
        assert!(!allowed("ls | xargs python3"));
    }

    #[test]
    fn allowlist_blocks_unlisted_and_lookalike_paths() {
        let err = check_shell_policy("wget x", &list(&["cargo"]), &[]).unwrap_err();
        assert!(err.contains("wget") && err.contains("allowlist"), "{err}");
        assert!(!allowed("./evil/cargo test"));
    }

    #[test]
    fn denylist_wins_over_allowlist() {
        let err = check_shell_policy("rm x", &list(&["rm"]), &list(&["rm"])).unwrap_err();
        assert!(err.contains("denylist"), "{err}");
    }
}
