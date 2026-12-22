//! Pure-Rust cryptographic consent broker & bounded session allow-rule store (`v2.0`).
//!
//! Zero Win32/COM calls: `wp-cli` feeds 32 bytes from `BCryptGenRandom` so all single-use,
//! expiry, scope-binding, and session-rule invariants are deterministically unit-testable.

use crate::error::{ErrorCode, WpError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// Consent enforcement mode under `PolicyProfile::Standard`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentMode {
    /// Legacy v1.x deterministic scope string returned in `CONSENT_REQUIRED.details`
    /// (default for headless CI and automated harnesses).
    #[default]
    Deterministic,
    /// Native Win32 approval popup mints a random single-use nonce token that agents cannot forge.
    NativePopup,
}

impl ConsentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deterministic => "deterministic",
            Self::NativePopup => "native_popup",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "deterministic" | "legacy" => Some(Self::Deterministic),
            "native_popup" | "native" | "popup" => Some(Self::NativePopup),
            _ => None,
        }
    }
}

/// Optional user-granted session allow-rule (e.g., allow writes to one workbook or origin for 10 min).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAllowRule {
    pub rule_id: String,
    /// Normalized prefix matched strictly on segment boundary (must end with `:` or `=`).
    pub scope_prefix: String,
    pub expires_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_uses: Option<u32>,
    /// Always `false` for user-created session rules: Tier 2 destructive UI and `ch-sys` writes
    /// are never eligible for session allow-rules.
    pub allow_destructive: bool,
}

/// Single-use random approval token bound to one exact canonical scope + expiry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingConsentGrant {
    pub scope: String,
    pub nonce_sha256: String,
    pub expires_at_ms: u64,
    pub consumed: bool,
}

/// In-memory single-use nonce store + bounded non-destructive session allow-rule list.
#[derive(Debug)]
pub struct ConsentBroker {
    grants: HashMap<String, PendingConsentGrant>,
    rules: Vec<SessionAllowRule>,
    next_rule_seq: u64,
    max_grants: usize,
    max_rules: usize,
}

impl Default for ConsentBroker {
    fn default() -> Self {
        Self::new(128, 32)
    }
}

impl ConsentBroker {
    pub fn new(max_grants: usize, max_rules: usize) -> Self {
        Self {
            grants: HashMap::new(),
            rules: Vec::new(),
            next_rule_seq: 0,
            max_grants: max_grants.max(1),
            max_rules: max_rules.max(1),
        }
    }

    fn hex_lower(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            use std::fmt::Write;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(bytes);
        Self::hex_lower(&h.finalize())
    }

    fn constant_time_eq(a: &str, b: &str) -> bool {
        let ab = a.as_bytes();
        let bb = b.as_bytes();
        if ab.len() != bb.len() {
            return false;
        }
        let mut diff = 0u8;
        for (x, y) in ab.iter().zip(bb.iter()) {
            diff |= x ^ y;
        }
        diff == 0
    }

    /// Prune expired or consumed grants and expired session rules.
    pub fn prune(&mut self, now_ms: u64) {
        self.grants
            .retain(|_, g| !g.consumed && now_ms <= g.expires_at_ms);
        self.rules.retain(|r| {
            now_ms <= r.expires_at_ms && r.remaining_uses.map(|n| n > 0).unwrap_or(true)
        });
    }

    /// Derive a safe session allow-rule prefix for a canonical channel scope, or `None` if the
    /// operation is not eligible for "Approve Similar (10 min)" (Tier 2 UI destructive actions,
    /// `ch-sys` file/clipboard writes, or un-scoped targets).
    pub fn eligible_session_prefix(expected_scope: &str, is_destructive: bool) -> Option<String> {
        if is_destructive {
            return None;
        }
        if expected_scope.starts_with("channel:excel:write_cell:wb=")
            || expected_scope.starts_with("channel:excel:write_range:wb=")
        {
            let marker = ":wb=";
            let start = expected_scope.find(marker)? + marker.len();
            let rest = &expected_scope[start..];
            let hash_len = rest.find(':')?;
            if hash_len == 64 {
                return Some(expected_scope[..start + hash_len + 1].to_string());
            }
            return None;
        }
        if expected_scope.starts_with("channel:office:replace_text:doc=")
            || expected_scope.starts_with("channel:office:set_slide_text:doc=")
        {
            let marker = ":doc=";
            let start = expected_scope.find(marker)? + marker.len();
            let rest = &expected_scope[start..];
            let hash_len = rest.find(':')?;
            if hash_len == 64 {
                return Some(expected_scope[..start + hash_len + 1].to_string());
            }
            return None;
        }
        if expected_scope.starts_with("channel:cdp:click_selector:")
            || expected_scope.starts_with("channel:cdp:set_value_selector:")
            || expected_scope.starts_with("channel:browser_ext:click_selector:")
            || expected_scope.starts_with("channel:browser_ext:set_value_selector:")
        {
            let marker = ":origin=";
            let start = expected_scope.find(marker)? + marker.len();
            let rest = &expected_scope[start..];
            let hash_len = rest.find(':')?;
            if hash_len == 64 {
                return Some(expected_scope[..start + hash_len + 1].to_string());
            }
            return None;
        }
        None
    }

    /// Mint a single-use random approval nonce for one exact scope.
    /// Stores only `SHA-256(nonce)` internally and returns the plaintext hex nonce for immediate
    /// authorized execution (never logged or returned inside `CONSENT_REQUIRED.details`).
    pub fn mint_nonce_grant(
        &mut self,
        scope: &str,
        random_bytes_32: [u8; 32],
        now_ms: u64,
        ttl_ms: u64,
    ) -> String {
        self.prune(now_ms);
        if self.grants.len() >= self.max_grants {
            if let Some(oldest_key) = self
                .grants
                .iter()
                .min_by_key(|(_, g)| g.expires_at_ms)
                .map(|(k, _)| k.clone())
            {
                self.grants.remove(&oldest_key);
            }
        }
        let raw_nonce = format!("wpn_{}", Self::hex_lower(&random_bytes_32));
        let digest = Self::sha256_hex(raw_nonce.as_bytes());
        self.grants.insert(
            digest.clone(),
            PendingConsentGrant {
                scope: scope.to_string(),
                nonce_sha256: digest,
                expires_at_ms: now_ms.saturating_add(ttl_ms.max(1000)),
                consumed: false,
            },
        );
        raw_nonce
    }

    /// Validate and atomically consume a single-use nonce token against `expected_scope`.
    pub fn consume_valid_nonce(
        &mut self,
        raw_token: &str,
        expected_scope: &str,
        now_ms: u64,
    ) -> bool {
        let token = raw_token.trim();
        if !token.starts_with("wpn_") || token.len() < 16 {
            return false;
        }
        self.prune(now_ms);
        let digest = Self::sha256_hex(token.as_bytes());
        let Some(grant) = self.grants.get_mut(&digest) else {
            return false;
        };
        if grant.consumed
            || now_ms > grant.expires_at_ms
            || !Self::constant_time_eq(&grant.scope, expected_scope)
            || !Self::constant_time_eq(&grant.nonce_sha256, &digest)
        {
            return false;
        }
        grant.consumed = true;
        true
    }

    /// Register a non-destructive session allow-rule (must use a valid segment-bounded prefix).
    pub fn grant_session_rule(
        &mut self,
        scope_prefix: &str,
        now_ms: u64,
        ttl_ms: u64,
        max_uses: Option<u32>,
    ) -> Result<SessionAllowRule, WpError> {
        self.prune(now_ms);
        let prefix = scope_prefix.trim();
        if prefix.is_empty() || !prefix.ends_with(':') {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                "session allow-rule prefix must be non-empty and end at a ':' segment boundary",
            ));
        }
        if !prefix.starts_with("channel:excel:write_")
            && !prefix.starts_with("channel:office:replace_text:")
            && !prefix.starts_with("channel:office:set_slide_text:")
            && !prefix.starts_with("channel:cdp:")
            && !prefix.starts_with("channel:browser_ext:")
        {
            return Err(WpError::new(
                ErrorCode::PolicyDenied,
                "session allow-rules are prohibited for destructive UI and ch-sys write operations",
            ));
        }
        if self.rules.len() >= self.max_rules {
            self.rules.remove(0);
        }
        self.next_rule_seq = self.next_rule_seq.saturating_add(1);
        let rule = SessionAllowRule {
            rule_id: format!("rule_{}", self.next_rule_seq),
            scope_prefix: prefix.to_string(),
            expires_at_ms: now_ms.saturating_add(ttl_ms.max(1000)),
            remaining_uses: max_uses,
            allow_destructive: false,
        };
        self.rules.push(rule.clone());
        Ok(rule)
    }

    /// Return `true` and decrement `remaining_uses` if an active non-destructive rule covers `expected_scope`.
    pub fn matches_active_session_rule(
        &mut self,
        expected_scope: &str,
        is_destructive: bool,
        now_ms: u64,
    ) -> bool {
        self.prune(now_ms);
        if is_destructive {
            return false;
        }
        for rule in &mut self.rules {
            if is_destructive && !rule.allow_destructive {
                continue;
            }
            if expected_scope.starts_with(&rule.scope_prefix) {
                if let Some(ref mut left) = rule.remaining_uses {
                    if *left == 0 {
                        continue;
                    }
                    *left -= 1;
                }
                return true;
            }
        }
        false
    }

    pub fn active_rule_count(&mut self, now_ms: u64) -> usize {
        self.prune(now_ms);
        self.rules.len()
    }

    /// Non-mutating count of currently active session rules (for lock-free `status_snapshot`).
    pub fn active_rule_count_at(&self, now_ms: u64) -> usize {
        self.rules
            .iter()
            .filter(|r| {
                now_ms <= r.expires_at_ms && r.remaining_uses.map(|n| n > 0).unwrap_or(true)
            })
            .count()
    }

    pub fn revoke_all_rules(&mut self) {
        self.rules.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_grant_is_single_use_scope_bound_and_expiring() {
        let mut broker = ConsentBroker::new(4, 4);
        let scope_a = "channel:excel:write_cell:wb=1111:Sheet1:A1:hash";
        let scope_b = "channel:excel:write_cell:wb=2222:Sheet1:A1:hash";
        let nonce = broker.mint_nonce_grant(scope_a, [0xAB; 32], 1_000, 5_000);
        assert!(nonce.starts_with("wpn_"));
        // Deterministic scope string is never accepted as a nonce.
        assert!(!broker.consume_valid_nonce(scope_a, scope_a, 1_500));
        // Wrong scope fails without consuming valid grant.
        assert!(!broker.consume_valid_nonce(&nonce, scope_b, 1_500));
        // Exact scope succeeds once.
        assert!(broker.consume_valid_nonce(&nonce, scope_a, 2_000));
        // Replay is rejected.
        assert!(!broker.consume_valid_nonce(&nonce, scope_a, 2_001));

        // Expiry check.
        let nonce2 = broker.mint_nonce_grant(scope_a, [0xCD; 32], 10_000, 2_000);
        assert!(!broker.consume_valid_nonce(&nonce2, scope_a, 12_001));
    }

    #[test]
    fn session_rules_enforce_segment_boundary_and_block_destructive_ui() {
        let mut broker = ConsentBroker::new(4, 4);
        let hash = "a".repeat(64);
        let excel_scope = format!("channel:excel:write_cell:wb={hash}:Sheet1:C2:deadbeef");
        let other_wb = format!(
            "channel:excel:write_cell:wb={}:Sheet1:C2:deadbeef",
            "b".repeat(64)
        );
        let prefix = ConsentBroker::eligible_session_prefix(&excel_scope, false).unwrap();
        assert_eq!(prefix, format!("channel:excel:write_cell:wb={hash}:"));
        assert!(ConsentBroker::eligible_session_prefix(&excel_scope, true).is_none());
        assert!(ConsentBroker::eligible_session_prefix("snap_1:e1:click", true).is_none());
        assert!(
            ConsentBroker::eligible_session_prefix("channel:sys:write_file_text:foo", false)
                .is_none()
        );

        assert!(broker
            .grant_session_rule("channel:sys:write_file_text:", 0, 10_000, None)
            .is_err());
        assert!(broker
            .grant_session_rule("channel:excel:write_cell:wb=abc", 0, 10_000, None)
            .is_err());

        let rule = broker
            .grant_session_rule(&prefix, 1_000, 10_000, Some(2))
            .unwrap();
        assert!(!rule.allow_destructive);
        assert!(broker.matches_active_session_rule(&excel_scope, false, 1_500));
        assert!(!broker.matches_active_session_rule(&other_wb, false, 1_500));
        assert!(!broker.matches_active_session_rule(&excel_scope, true, 1_500));
        assert!(broker.matches_active_session_rule(&excel_scope, false, 1_600));
        // Exhausted after 2 uses.
        assert!(!broker.matches_active_session_rule(&excel_scope, false, 1_700));
        assert_eq!(broker.active_rule_count_at(1_700), 0);
        assert_eq!(broker.active_rule_count(1_700), 0);

        let _r2 = broker
            .grant_session_rule(&prefix, 2_000, 5_000, Some(1))
            .unwrap();
        assert_eq!(broker.active_rule_count_at(2_500), 1);
        assert_eq!(broker.active_rule_count_at(7_001), 0);
        assert!(broker.matches_active_session_rule(&excel_scope, false, 2_600));
        assert_eq!(broker.active_rule_count_at(2_601), 0);
        broker.revoke_all_rules();
        assert_eq!(broker.active_rule_count_at(2_601), 0);
    }
}
