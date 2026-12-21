//! 3-layer PII & secret redactor (zero external regex dependencies, zero ReDoS risk).
//!
//! - Layer 1: Semantic password black-box (`is_password == Known(true)` -> `[REDACTED:PASSWORD]`).
//! - Layer 2: App deny-list helper (`redact_window_summary` -> `[REDACTED:SENSITIVE_APP]`).
//! - Layer 3: Bidi/zero-width spoofing strip, high-confidence secret pattern scrubber
//!   (`[REDACTED:SECRET]`), and Luhn-valid payment card scrubber (`[REDACTED:CARD]`).

use crate::evidence::Evidence;
use crate::protocol::{FlatNode, RawNode, WindowSummary};

pub const REDACTED_PASSWORD: &str = "[REDACTED:PASSWORD]";
pub const REDACTED_SENSITIVE_APP: &str = "[REDACTED:SENSITIVE_APP]";
pub const REDACTED_SECRET: &str = "[REDACTED:SECRET]";
pub const REDACTED_CARD: &str = "[REDACTED:CARD]";

/// Strip invisible bidi-override and zero-width spoofing characters.
pub fn strip_invisible_chars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(
            ch,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        ) {
            continue;
        }
        out.push(ch);
    }
    out
}

/// Standard Luhn check on decimal digit values (`0..=9`).
pub fn passes_luhn(digits: &[u8]) -> bool {
    if !(13..=19).contains(&digits.len()) {
        return false;
    }
    // Reject all-zero sequences.
    if digits.iter().all(|&d| d == 0) {
        return false;
    }
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        if d > 9 {
            return false;
        }
        let mut val = d as u32;
        if double {
            val *= 2;
            if val > 9 {
                val -= 9;
            }
        }
        sum += val;
        double = !double;
    }
    sum % 10 == 0
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_sk_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_jwt_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_bearer_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-')
}

fn match_secret_at(bytes: &[u8], i: usize) -> Option<(usize, &'static str)> {
    // 1. Bearer <token>=16+ chars (case-insensitive "bearer ")
    if i + 7 <= bytes.len()
        && bytes[i..i + 6].eq_ignore_ascii_case(b"bearer")
        && bytes[i + 6] == b' '
        && (i == 0 || !is_word_byte(bytes[i - 1]))
    {
        let mut j = i + 6;
        while j < bytes.len() && bytes[j] == b' ' {
            j += 1;
        }
        let tok_start = j;
        while j < bytes.len() && is_bearer_token_char(bytes[j]) {
            j += 1;
        }
        if j.saturating_sub(tok_start) >= 16 {
            return Some((j, "Bearer [REDACTED:SECRET]"));
        }
    }

    // 2. JWT: eyJ... . eyJ... . sig...
    if i + 3 < bytes.len() && &bytes[i..i + 3] == b"eyJ" && (i == 0 || !is_word_byte(bytes[i - 1]))
    {
        let mut j = i + 3;
        while j < bytes.len() && is_jwt_char(bytes[j]) {
            j += 1;
        }
        if j - (i + 3) >= 8
            && j + 4 < bytes.len()
            && bytes[j] == b'.'
            && &bytes[j + 1..j + 4] == b"eyJ"
        {
            let p2_start = j + 4;
            j = p2_start;
            while j < bytes.len() && is_jwt_char(bytes[j]) {
                j += 1;
            }
            if j - p2_start >= 8 && j + 1 < bytes.len() && bytes[j] == b'.' {
                let p3_start = j + 1;
                j = p3_start;
                while j < bytes.len() && is_jwt_char(bytes[j]) {
                    j += 1;
                }
                if j - p3_start >= 8 {
                    return Some((j, REDACTED_SECRET));
                }
            }
        }
    }

    // 3. sk-[A-Za-z0-9_-]{16,}
    if i + 3 <= bytes.len() && &bytes[i..i + 3] == b"sk-" && (i == 0 || !is_word_byte(bytes[i - 1]))
    {
        let mut j = i + 3;
        while j < bytes.len() && is_sk_char(bytes[j]) {
            j += 1;
        }
        if j - (i + 3) >= 16 {
            return Some((j, REDACTED_SECRET));
        }
    }

    // 4. github_pat_[A-Za-z0-9_]{20,}
    if i + 11 <= bytes.len()
        && &bytes[i..i + 11] == b"github_pat_"
        && (i == 0 || !is_word_byte(bytes[i - 1]))
    {
        let mut j = i + 11;
        while j < bytes.len() && is_word_byte(bytes[j]) {
            j += 1;
        }
        if j - (i + 11) >= 20 {
            return Some((j, REDACTED_SECRET));
        }
    }

    // 5. (ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}
    if i + 4 <= bytes.len()
        && matches!(
            &bytes[i..i + 4],
            b"ghp_" | b"gho_" | b"ghu_" | b"ghs_" | b"ghr_"
        )
        && (i == 0 || !is_word_byte(bytes[i - 1]))
    {
        let mut j = i + 4;
        while j < bytes.len() && bytes[j].is_ascii_alphanumeric() {
            j += 1;
        }
        if j - (i + 4) >= 20 {
            return Some((j, REDACTED_SECRET));
        }
    }

    // 6. AKIA[0-9A-Z]{16}
    if i + 20 <= bytes.len()
        && &bytes[i..i + 4] == b"AKIA"
        && (i == 0 || !is_word_byte(bytes[i - 1]))
    {
        let mut j = i + 4;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j].is_ascii_uppercase()) {
            j += 1;
        }
        if j - (i + 4) >= 16 && (j == bytes.len() || !is_word_byte(bytes[j])) {
            return Some((j, REDACTED_SECRET));
        }
    }

    None
}

fn match_inline_kv_at(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    const KEYS: &[&[u8]] = &[b"password=", b"passwd=", b"secret=", b"api_key=", b"token="];
    // Allow start of string or non-alnum boundary (including '_' for e.g. db_password=).
    if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
        return None;
    }
    for &kw in KEYS {
        if i + kw.len() <= bytes.len() && bytes[i..i + kw.len()].eq_ignore_ascii_case(kw) {
            let mut val_start = i + kw.len();
            let quote = if val_start < bytes.len()
                && (bytes[val_start] == b'"' || bytes[val_start] == b'\'')
            {
                let q = bytes[val_start];
                val_start += 1;
                Some(q)
            } else {
                None
            };
            let mut j = val_start;
            while j < bytes.len() {
                let b = bytes[j];
                if let Some(q) = quote {
                    if b == q {
                        break;
                    }
                    if b.is_ascii_whitespace() {
                        break;
                    }
                } else if b.is_ascii_whitespace()
                    || matches!(b, b'"' | b'\'' | b',' | b';' | b')' | b']' | b'}')
                {
                    break;
                }
                j += 1;
            }
            if j.saturating_sub(val_start) >= 6 {
                return Some((val_start, j));
            }
        }
    }
    None
}

fn scrub_luhn_cards(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() && (i == 0 || !is_word_byte(bytes[i - 1])) {
            let mut digits: Vec<u8> = Vec::with_capacity(20);
            let mut j = i;
            digits.push(b - b'0');
            j += 1;

            while j < bytes.len() && digits.len() <= 20 {
                let cur = bytes[j];
                if cur.is_ascii_digit() {
                    digits.push(cur - b'0');
                    j += 1;
                } else if (cur == b' ' || cur == b'-')
                    && j + 1 < bytes.len()
                    && bytes[j + 1].is_ascii_digit()
                {
                    j += 1;
                } else {
                    break;
                }
            }

            let right_ok = j == bytes.len() || !is_word_byte(bytes[j]);
            if right_ok && passes_luhn(&digits) {
                out.push_str(REDACTED_CARD);
                i = j;
                continue;
            }
        }

        // Advance one UTF-8 character safely.
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Strip invisible bidi/zero-width spoofing chars and scrub secrets + Luhn-valid cards.
pub fn scrub_secrets(input: &str) -> String {
    let cleaned = strip_invisible_chars(input);
    let bytes = cleaned.as_bytes();
    let mut stage1 = String::with_capacity(cleaned.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if let Some((end, replacement)) = match_secret_at(bytes, i) {
            stage1.push_str(replacement);
            i = end;
            continue;
        }
        if let Some((val_start, val_end)) = match_inline_kv_at(bytes, i) {
            stage1.push_str(&cleaned[i..val_start]);
            stage1.push_str(REDACTED_SECRET);
            i = val_end;
            continue;
        }
        let ch = cleaned[i..].chars().next().unwrap();
        stage1.push(ch);
        i += ch.len_utf8();
    }

    scrub_luhn_cards(&stage1)
}

/// Scrub an `Evidence<String>` in place if `Known`.
pub fn redact_evidence_string(ev: &mut Evidence<String>) {
    if let Evidence::Known(ref mut s) = ev {
        let scrubbed = scrub_secrets(s);
        *s = scrubbed;
    }
}

/// Synchronously redact a `WindowSummary` (`Layer 2` deny-list + `Layer 3` scrubber).
pub fn redact_window_summary(summary: &mut WindowSummary, privacy_blocked: bool) {
    if privacy_blocked {
        summary.title = REDACTED_SENSITIVE_APP.to_string();
    } else {
        summary.title = scrub_secrets(&summary.title);
    }
}

/// Recursively redact a `RawNode` tree (`Layer 1` password black-box + `Layer 3` scrubber)
/// BEFORE committing to `RefRegistry` or formatting compact/diff/query text.
pub fn redact_raw_node(node: &mut RawNode) {
    let is_pwd = node.is_password.as_known().copied().unwrap_or(false);
    if is_pwd {
        node.name = Evidence::Known(REDACTED_PASSWORD.to_string());
        node.value = Evidence::Known(REDACTED_PASSWORD.to_string());
    } else {
        redact_evidence_string(&mut node.name);
        redact_evidence_string(&mut node.value);
    }
    redact_evidence_string(&mut node.automation_id);

    for child in &mut node.children {
        redact_raw_node(child);
    }
}

/// Apply Layer 1 + Layer 3 redaction to a slice of `FlatNode`s in place.
pub fn redact_flat_nodes(nodes: &mut [FlatNode]) {
    for node in nodes {
        if node.is_password {
            node.name = Evidence::Known(REDACTED_PASSWORD.to_string());
            node.value = Evidence::Known(REDACTED_PASSWORD.to_string());
            node.fingerprint.name = Evidence::Known(REDACTED_PASSWORD.to_string());
        } else {
            redact_evidence_string(&mut node.name);
            redact_evidence_string(&mut node.value);
            redact_evidence_string(&mut node.fingerprint.name);
        }
        redact_evidence_string(&mut node.automation_id);
        redact_evidence_string(&mut node.fingerprint.automation_id);
    }
}
