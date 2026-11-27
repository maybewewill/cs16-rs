//! Quake / GoldSrc command-line and `config.cfg` tokenizer.
//!
//! Supports double-quoted arguments, `;` command separators outside quotes,
//! and `//` line comments.

/// Parse a script or single console input into a sequence of commands,
/// where each command is a non-empty list of tokens `[name, arg1, arg2, ...]`.
pub fn parse_commands(input: &str) -> Vec<Vec<String>> {
    parse_commands_raw(input)
        .into_iter()
        .map(|(tokens, _)| tokens)
        .collect()
}

/// The text after the command name exactly as typed (`Cmd_Args`): quotes and inner spacing are
/// kept, a trailing run of whitespace is dropped. `chars[start..end]` is the whole command.
fn raw_args(chars: &[char], start: usize, end: usize) -> String {
    let mut i = start;
    if chars.get(i) == Some(&'"') {
        i += 1;
        while i < end && chars[i] != '"' {
            i += 1;
        }
        i = (i + 1).min(end);
    } else {
        while i < end && !chars[i].is_whitespace() {
            i += 1;
        }
    }
    while i < end && chars[i].is_whitespace() {
        i += 1;
    }
    chars[i..end]
        .iter()
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// [`parse_commands`] that also returns, per command, its raw argument text (`Cmd_Args`).
pub fn parse_commands_raw(input: &str) -> Vec<(Vec<String>, String)> {
    let mut commands: Vec<(Vec<String>, String)> = Vec::new();
    let mut cmd_start: Option<usize> = None;
    let mut current: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut has_token = false;
    let mut in_quotes = false;

    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];

        if in_quotes {
            if ch == '"' {
                in_quotes = false;
                current.push(std::mem::take(&mut token));
                has_token = false;
            } else {
                token.push(ch);
            }
            i += 1;
            continue;
        }

        // Line comment `//` outside quotes
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            if has_token {
                current.push(std::mem::take(&mut token));
                has_token = false;
            }
            if !current.is_empty() {
                let raw = raw_args(&chars, cmd_start.unwrap_or(i), i);
                commands.push((std::mem::take(&mut current), raw));
            }
            cmd_start = None;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        match ch {
            '"' => {
                if has_token {
                    current.push(std::mem::take(&mut token));
                    has_token = false;
                }
                if current.is_empty() && cmd_start.is_none() {
                    cmd_start = Some(i);
                }
                in_quotes = true;
            }
            '\n' | '\r' | ';' => {
                if has_token {
                    current.push(std::mem::take(&mut token));
                    has_token = false;
                }
                if !current.is_empty() {
                    let raw = raw_args(&chars, cmd_start.unwrap_or(i), i);
                    commands.push((std::mem::take(&mut current), raw));
                }
                cmd_start = None;
            }
            c if c.is_whitespace() => {
                if has_token {
                    current.push(std::mem::take(&mut token));
                    has_token = false;
                }
            }
            other => {
                if !has_token && current.is_empty() && cmd_start.is_none() {
                    cmd_start = Some(i);
                }
                token.push(other);
                has_token = true;
            }
        }
        i += 1;
    }

    if has_token || in_quotes {
        current.push(token);
    }
    if !current.is_empty() {
        let raw = raw_args(&chars, cmd_start.unwrap_or(chars.len()), chars.len());
        commands.push((current, raw));
    }

    commands
}

/// Convert a key-down bind string (e.g. `"+forward; +speed"`) into its key-up counterpart
/// (`"-forward; -speed"`). Commands that do not begin with `+` are omitted on key-up,
/// matching GoldSrc's `Key_Event` behavior.
pub fn key_up_commands(bind_cmd: &str) -> Vec<Vec<String>> {
    parse_commands(bind_cmd)
        .into_iter()
        .filter_map(|mut tokens| {
            let first = tokens.first_mut()?;
            if let Some(rest) = first.strip_prefix('+') {
                *first = format!("-{rest}");
                Some(tokens)
            } else {
                None
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quotes_semicolons_and_comments() {
        let cfg = r#"
            // Sample CS 1.6 config
            bind "w" "+forward"
            bind "SPACE" "+jump; +duck" // crouch-jump
            sensitivity "2.5"
            cl_crosshair_color "50 250 50"
            echo hello world; fps_max 100
        "#;
        let cmds = parse_commands(cfg);
        assert_eq!(cmds.len(), 6);
        assert_eq!(cmds[0], vec!["bind", "w", "+forward"]);
        assert_eq!(cmds[1], vec!["bind", "SPACE", "+jump; +duck"]);
        assert_eq!(cmds[2], vec!["sensitivity", "2.5"]);
        assert_eq!(cmds[3], vec!["cl_crosshair_color", "50 250 50"]);
        assert_eq!(cmds[4], vec!["echo", "hello", "world"]);
        assert_eq!(cmds[5], vec!["fps_max", "100"]);
    }

    #[test]
    fn raw_args_keep_quotes_and_spacing_like_cmd_args() {
        let cmds = parse_commands_raw(r#"rcon hostname "My Server"; say  "hi"  there // c"#);
        assert_eq!(cmds[0].0, vec!["rcon", "hostname", "My Server"]);
        assert_eq!(cmds[0].1, r#"hostname "My Server""#);
        assert_eq!(cmds[1].0, vec!["say", "hi", "there"]);
        assert_eq!(cmds[1].1, r#""hi"  there"#);
        let one = parse_commands_raw("status");
        assert_eq!(one[0].1, "");
        let q = parse_commands_raw(r#""rcon" a b"#);
        assert_eq!(q[0].1, "a b");
    }

    #[test]
    fn generates_key_up_only_for_plus_actions() {
        let up = key_up_commands("+jump; echo hi; +duck");
        assert_eq!(up, vec![vec!["-jump"], vec!["-duck"]]);
    }
}
