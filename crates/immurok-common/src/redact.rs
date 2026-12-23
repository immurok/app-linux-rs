//! Log redaction. Anything that may carry a secret is replaced with a fixed
//! `********` before it reaches an info-level log line. The mask has a fixed
//! width on purpose: logging the secret's length (as the old
//! `<N chars redacted>` did) still leaks information.
//!
//! The daemon log is readable by any user with an active session through
//! `SUBSCRIBE:LOG`, so these rules apply to every level that is on by
//! default or with `RUST_LOG=info`.

pub const MASK: &str = "********";

/// A daemon socket request line, safe to log.
///
/// - `KEY:<SUB>IMPORT:<payload>` (SSH key / OTP seed / API secret in hex)
///   → `KEY:<SUB>IMPORT:********`
/// - `AGENT_APPROVE:<command>` → the command through [`command`]
/// - everything else is logged as-is (no other request carries a secret).
pub fn request(line: &str) -> String {
    if let Some(rest) = line.strip_prefix("KEY:") {
        if let Some((sub, _payload)) = rest.split_once(':') {
            if sub.ends_with("IMPORT") {
                return format!("KEY:{sub}:{MASK}");
            }
        }
    }
    if line.starts_with("AGENT_APPROVE_V2:") {
        return format!("AGENT_APPROVE_V2:{MASK}");
    }
    if let Some(cmd) = line.strip_prefix("AGENT_APPROVE:") {
        return format!("AGENT_APPROVE:{}", command(cmd));
    }
    line.to_string()
}

/// An agent-wrapped command line, safe to log: leading `VAR=value`
/// assignments keep the variable name only, the program keeps its basename,
/// and all arguments collapse into one mask (tokens often sit in arguments).
///
/// `TOKEN=abc /usr/bin/curl -H "x: y" https://…` → `TOKEN=******** curl ********`
pub fn command(cmd: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut tokens = cmd.split_whitespace().peekable();
    while let Some(t) = tokens.peek() {
        match t.split_once('=') {
            Some((name, _)) if is_env_name(name) => {
                out.push(format!("{name}={MASK}"));
                tokens.next();
            }
            _ => break,
        }
    }
    if let Some(prog) = tokens.next() {
        let base = prog.rsplit('/').next().unwrap_or(prog);
        out.push(base.chars().take(64).collect());
        if tokens.next().is_some() {
            out.push(MASK.to_string());
        }
    }
    out.join(" ")
}

/// A protocol line we do not understand (e.g. a newer daemon talking to an
/// older session agent): keep the first `:`-separated field so the log says
/// what kind of message it was, mask the rest.
pub fn unknown_line(line: &str) -> String {
    match line.split_once(':') {
        Some((verb, rest)) if !rest.is_empty() => format!("{verb}:{MASK}"),
        _ => line.chars().take(64).collect(),
    }
}

fn is_env_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_masked_without_length() {
        let hex = "2d2d2d2d2d424547494e204f50454e5353482050524956415445204b4559";
        for sub in ["IMPORT", "OTP_IMPORT", "API_IMPORT"] {
            let logged = request(&format!("KEY:{sub}:{hex}"));
            assert_eq!(logged, format!("KEY:{sub}:********"));
            assert!(!logged.contains("2d2d"));
            assert!(!logged.chars().any(|c| c.is_ascii_digit()), "{logged}");
        }
    }

    #[test]
    fn other_requests_unchanged() {
        for l in ["STATUS", "FP:ENROLL:3", "GET:otp:github", "LIST:api", "KEY:OTP:2", "AUTH:katsu:sudo"] {
            assert_eq!(request(l), l);
        }
    }

    #[test]
    fn agent_command_keeps_program_masks_rest() {
        assert_eq!(
            request("AGENT_APPROVE:/usr/bin/curl -H Authorization:Bearer abc https://x"),
            "AGENT_APPROVE:curl ********"
        );
        assert_eq!(command("TOKEN=abc AWS_KEY=xyz python3 deploy.py"), "TOKEN=******** AWS_KEY=******** python3 ********");
        assert_eq!(command("ls"), "ls");
        assert_eq!(command(""), "");
        // `a=b` after the program is an argument, not an assignment.
        assert_eq!(command("env FOO=secret make"), "env ********");
        let c = command("git push https://user:ghp_SECRET@github.com/x");
        assert!(!c.contains("ghp_SECRET"), "{c}");
    }

    #[test]
    fn unknown_lines_keep_verb_only() {
        assert_eq!(unknown_line("UI:DIALOG:AGENT:30:curl -H token"), "UI:********");
        assert_eq!(unknown_line("PING"), "PING");
        assert_eq!(unknown_line("SECRET_THING:abc"), "SECRET_THING:********");
    }
}
