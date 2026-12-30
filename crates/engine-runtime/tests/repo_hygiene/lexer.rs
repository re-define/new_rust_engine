//! Minimal Rust lexical scanner that strips comments and string/char literals while
//! preserving line numbers, plus helpers for extracting `env::var*` / `env!` / `#[allow]` /
//! `#[test]` / `#[ignore]` tokens without false positives from docs or codegen strings.

/// Replace Rust line/block comments and string/raw-string/char literals with ASCII spaces,
/// preserving `\n` so byte offsets map cleanly back to 1-based line numbers.
pub(super) fn strip_comments_and_strings(src: &str) -> String {
    let b = src.as_bytes();
    let n = b.len();
    let mut out = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        // Line comment
        if b[i] == b'/' && i + 1 < n && b[i + 1] == b'/' {
            while i < n && b[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
            continue;
        }
        // Nested block comment
        if b[i] == b'/' && i + 1 < n && b[i + 1] == b'*' {
            let mut depth = 1usize;
            out.extend_from_slice(b"  ");
            i += 2;
            while i < n && depth > 0 {
                if b[i] == b'/' && i + 1 < n && b[i + 1] == b'*' {
                    depth += 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                } else if b[i] == b'*' && i + 1 < n && b[i + 1] == b'/' {
                    depth -= 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                } else {
                    out.push(if b[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
            }
            continue;
        }
        // Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
        if let Some(end) = raw_string_end(b, i) {
            for &ch in &b[i..end] {
                out.push(if ch == b'\n' { b'\n' } else { b' ' });
            }
            i = end;
            continue;
        }
        // Normal or byte/c string literal
        if b[i] == b'"' {
            out.push(b' ');
            i += 1;
            while i < n {
                if b[i] == b'\\' && i + 1 < n {
                    out.push(b' ');
                    out.push(if b[i + 1] == b'\n' { b'\n' } else { b' ' });
                    i += 2;
                } else if b[i] == b'"' {
                    out.push(b' ');
                    i += 1;
                    break;
                } else {
                    out.push(if b[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
            }
            continue;
        }
        // Character literal (distinguished from lifetime `'a`)
        if b[i] == b'\''
            && let Some(end) = char_literal_end(b, i)
        {
            for &ch in &b[i..end] {
                out.push(if ch == b'\n' { b'\n' } else { b' ' });
            }
            i = end;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).expect("ASCII/UTF-8 preserved")
}

/// Replace only Rust comments with spaces, keeping string literals intact so env-var names
/// inside `env::var("NAME")` can be extracted directly.
pub(super) fn strip_comments_keep_strings(src: &str) -> String {
    let b = src.as_bytes();
    let n = b.len();
    let mut out = Vec::with_capacity(n);
    let mut i = 0;
    while i < n {
        if b[i] == b'/' && i + 1 < n && b[i + 1] == b'/' {
            while i < n && b[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
            continue;
        }
        if b[i] == b'/' && i + 1 < n && b[i + 1] == b'*' {
            let mut depth = 1usize;
            out.extend_from_slice(b"  ");
            i += 2;
            while i < n && depth > 0 {
                if b[i] == b'/' && i + 1 < n && b[i + 1] == b'*' {
                    depth += 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                } else if b[i] == b'*' && i + 1 < n && b[i + 1] == b'/' {
                    depth -= 1;
                    out.extend_from_slice(b"  ");
                    i += 2;
                } else {
                    out.push(if b[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
            }
            continue;
        }
        if let Some(end) = raw_string_end(b, i) {
            out.extend_from_slice(&b[i..end]);
            i = end;
            continue;
        }
        if b[i] == b'"' {
            out.push(b'"');
            i += 1;
            while i < n {
                if b[i] == b'\\' && i + 1 < n {
                    out.push(b[i]);
                    out.push(b[i + 1]);
                    i += 2;
                } else if b[i] == b'"' {
                    out.push(b'"');
                    i += 1;
                    break;
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).expect("UTF-8 preserved")
}

fn raw_string_end(b: &[u8], start: usize) -> Option<usize> {
    let n = b.len();
    let r_pos = match b[start] {
        b'r' => start,
        b'b' | b'c' if start + 1 < n && b[start + 1] == b'r' => start + 1,
        _ => return None,
    };
    if start > 0 && (b[start - 1].is_ascii_alphanumeric() || b[start - 1] == b'_') {
        return None;
    }
    let mut j = r_pos + 1;
    while j < n && b[j] == b'#' {
        j += 1;
    }
    if j >= n || b[j] != b'"' {
        return None;
    }
    let hashes = j - (r_pos + 1);
    j += 1;
    while j < n {
        if b[j] == b'"' {
            let mut k = 0;
            while k < hashes && j + 1 + k < n && b[j + 1 + k] == b'#' {
                k += 1;
            }
            if k == hashes {
                return Some(j + 1 + hashes);
            }
        }
        j += 1;
    }
    Some(n)
}

fn char_literal_end(b: &[u8], start: usize) -> Option<usize> {
    let n = b.len();
    if start + 2 >= n {
        return None;
    }
    if b[start + 1] == b'\\' {
        let mut j = start + 2;
        while j < n && j < start + 10 {
            if b[j] == b'\'' {
                return Some(j + 1);
            }
            if b[j] == b'\n' {
                return None;
            }
            j += 1;
        }
        None
    } else if b[start + 1] != b'\'' && b[start + 1] != b'\n' {
        // UTF-8 scalar char is 1..=4 bytes
        let rest = std::str::from_utf8(&b[start + 1..]).ok()?;
        let ch = rest.chars().next()?;
        let after = start + 1 + ch.len_utf8();
        (after < n && b[after] == b'\'').then_some(after + 1)
    } else {
        None
    }
}

pub(super) fn line_of(text: &str, byte_offset: usize) -> usize {
    text[..byte_offset].bytes().filter(|&b| b == b'\n').count() + 1
}

/// Extract the body of every `#[allow(...)]` or `#![allow(...)]` attribute from stripped code.
pub(super) fn allow_attributes(stripped: &str) -> Vec<(usize, String)> {
    let mut results = Vec::new();
    let b = stripped.as_bytes();
    let n = b.len();
    let mut i = 0;
    while i < n {
        if b[i] == b'#' {
            let mut j = i + 1;
            if j < n && b[j] == b'!' {
                j += 1;
            }
            while j < n && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < n && b[j] == b'[' {
                let start = j + 1;
                let mut depth = 1usize;
                let mut k = start;
                while k < n && depth > 0 {
                    match b[k] {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        _ => {}
                    }
                    k += 1;
                }
                if depth == 0 {
                    let inner: String = stripped[start..k - 1]
                        .chars()
                        .filter(|c| !c.is_whitespace())
                        .collect();
                    if let Some(rest) = inner
                        .strip_prefix("allow(")
                        .and_then(|s| s.strip_suffix(')'))
                    {
                        results.push((line_of(stripped, i), rest.to_owned()));
                    }
                    i = k;
                    continue;
                }
            }
        }
        i += 1;
    }
    results
}

/// Find every `env::var(`, `env::var_os(`, `env!(`, or `option_env!(` invocation in comment-stripped
/// code (ignoring occurrences inside string literals via `stripped` mask) and return
/// `(line, Some(literal_var_name))` or `(line, None)` for non-literal arguments.
pub(super) fn env_var_invocations(src: &str) -> Vec<(usize, Option<String>)> {
    let code = strip_comments_and_strings(src);
    let with_strings = strip_comments_keep_strings(src);
    let mut hits = Vec::new();
    let patterns = ["env::var(", "env::var_os(", "option_env!(", "env!("];
    let b = code.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let mut matched = None;
        for &pat in &patterns {
            if code[i..].starts_with(pat) {
                let boundary_ok = i == 0
                    || !(b[i - 1].is_ascii_alphanumeric()
                        || b[i - 1] == b'_'
                        || (pat == "env!(" && b[i - 1] == b':'));
                if boundary_ok {
                    matched = Some(pat);
                    break;
                }
            }
        }
        if let Some(pat) = matched {
            let line = line_of(&code, i);
            let arg_start = i + pat.len();
            let rest = with_strings[arg_start..].trim_start();
            let lit = if let Some(after_quote) = rest.strip_prefix('"') {
                after_quote
                    .find('"')
                    .map(|end| after_quote[..end].to_owned())
            } else {
                None
            };
            hits.push((line, lit));
            i = arg_start;
            continue;
        }
        i += 1;
    }
    hits
}
