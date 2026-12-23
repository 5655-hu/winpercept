//! 4-tier deterministic risk policy (`Read`, `MutateSafe`, `DestructiveExternal`, `BlockedAuthSecurity`).

use crate::config::{
    default_denied_path_patterns, ChannelPolicyConfig, RiskBlockedConfig, RuntimeConfig,
    SafetyConfig,
};
use crate::error::{ErrorCode, WpError};
use crate::evidence::Evidence;
use crate::hotkey::parse_hotkey;
use crate::identity::{is_destructive_with_keywords, BoundRef};
use crate::protocol::{
    ActionKind, BrowserExtOp, CdpOp, ChannelRequest, ExcelOp, OfficeOp, SysOp, WindowActionKind,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};

/// 4-tier operational risk classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskTier {
    /// Tier 0: read-only observation/query/status.
    Read,
    /// Tier 1: non-destructive UI state mutation.
    MutateSafe,
    /// Tier 2: destructive or externally irreversible UI action.
    DestructiveExternal,
    /// Tier 3: UAC / security / registry / credential UI.
    BlockedAuthSecurity,
}

/// Active policy enforcement profile loaded from `config/policy.standard.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyProfile {
    Readonly,
    #[default]
    Standard,
    VmSandbox,
}

impl PolicyProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Readonly => "readonly",
            Self::Standard => "standard",
            Self::VmSandbox => "vm_sandbox",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "readonly" | "read_only" => Some(Self::Readonly),
            "standard" => Some(Self::Standard),
            "vm_sandbox" | "vmsandbox" | "sandbox" => Some(Self::VmSandbox),
            _ => None,
        }
    }
}

/// Outcome of evaluating an operation against `PolicyEngine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    RequireConsent {
        reason: String,
        expected_scope: String,
    },
    Deny(WpError),
}

impl PolicyDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow)
    }

    pub fn into_result(self) -> Result<(), WpError> {
        match self {
            Self::Allow => Ok(()),
            Self::RequireConsent {
                reason,
                expected_scope,
            } => Err(WpError::new(ErrorCode::ConsentRequired, reason)
                .with_details(format!("expected_consent_token={expected_scope}"))),
            Self::Deny(err) => Err(err),
        }
    }
}

fn exe_basename(process_name: &str) -> &str {
    let trimmed = process_name.trim();
    trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed)
}

/// Deterministic 4-tier policy evaluator.
#[derive(Debug, Clone)]
pub struct PolicyEngine {
    profile: PolicyProfile,
    safety: SafetyConfig,
    channels: ChannelPolicyConfig,
    destructive_keywords: Vec<String>,
    pii_deny_apps: Vec<String>,
    risk_blocked: RiskBlockedConfig,
}

impl PolicyEngine {
    pub fn from_config(cfg: &RuntimeConfig) -> Self {
        Self {
            profile: cfg.profile,
            safety: cfg.safety.clone(),
            channels: cfg.channels.clone(),
            destructive_keywords: cfg.destructive_keywords.clone(),
            pii_deny_apps: cfg.pii_deny_apps.clone(),
            risk_blocked: cfg.risk_blocked.clone(),
        }
    }

    pub fn profile(&self) -> PolicyProfile {
        self.profile
    }

    pub fn safety(&self) -> &SafetyConfig {
        &self.safety
    }

    pub fn channels(&self) -> &ChannelPolicyConfig {
        &self.channels
    }

    /// Returns true if the target process matches `[pii_deny_apps]` (blocked across ALL profiles).
    pub fn is_privacy_blocked(&self, process_name: &str, title: &str) -> bool {
        let base = exe_basename(process_name);
        if !base.is_empty()
            && self
                .pii_deny_apps
                .iter()
                .any(|deny| deny.eq_ignore_ascii_case(base))
        {
            return true;
        }
        // Defense-in-depth if process_name lookup returned empty: match exact app stem prefix/word.
        if base.is_empty() && !title.trim().is_empty() {
            let lower_title = title.to_lowercase();
            return self.pii_deny_apps.iter().any(|deny| {
                let stem = deny
                    .strip_suffix(".exe")
                    .or_else(|| deny.strip_suffix(".EXE"))
                    .unwrap_or(deny)
                    .to_lowercase();
                !stem.is_empty()
                    && (lower_title == stem
                        || lower_title.starts_with(&format!("{stem} "))
                        || lower_title.starts_with(&format!("{stem} -"))
                        || lower_title.ends_with(&format!("- {stem}")))
            });
        }
        false
    }

    /// Returns true if target process or window title matches Tier 3 `[risk_blocked]`.
    pub fn is_risk_blocked(&self, process_name: &str, title: &str) -> bool {
        let base = exe_basename(process_name);
        if !base.is_empty()
            && self
                .risk_blocked
                .process_names
                .iter()
                .any(|blk| blk.eq_ignore_ascii_case(base))
        {
            return true;
        }
        let lower_title = title.to_lowercase();
        self.risk_blocked.title_keywords.iter().any(|kw| {
            let k = kw.trim().to_lowercase();
            !k.is_empty() && lower_title.contains(&k)
        })
    }

    pub fn is_destructive(
        &self,
        name: &Evidence<String>,
        automation_id: &Evidence<String>,
    ) -> bool {
        is_destructive_with_keywords(name, automation_id, &self.destructive_keywords)
    }

    pub fn classify_action(
        &self,
        process_name: &str,
        title: &str,
        is_destructive: bool,
    ) -> RiskTier {
        if self.is_risk_blocked(process_name, title) {
            RiskTier::BlockedAuthSecurity
        } else if is_destructive {
            RiskTier::DestructiveExternal
        } else {
            RiskTier::MutateSafe
        }
    }

    pub fn action_tag(action: &ActionKind) -> &'static str {
        match action {
            ActionKind::Click => "click",
            ActionKind::DoubleClick => "double_click",
            ActionKind::RightClick => "right_click",
            ActionKind::MiddleClick => "middle_click",
            ActionKind::Focus => "focus",
            ActionKind::Toggle => "toggle",
            ActionKind::Scroll { .. } => "scroll",
            ActionKind::SetValue { .. } => "set_value",
            ActionKind::TypeText { .. } => "type_text",
            ActionKind::Hotkey { .. } => "hotkey",
            ActionKind::Drag { .. } => "drag",
        }
    }

    pub fn expected_consent_scope(snapshot_id: &str, ref_id: &str, action: &ActionKind) -> String {
        if let ActionKind::Hotkey { hotkey } = action {
            let norm = parse_hotkey(hotkey)
                .map(|p| p.canonical)
                .unwrap_or_else(|_| hotkey.trim().to_ascii_lowercase());
            return format!("{snapshot_id}:{ref_id}:hotkey:{norm}");
        }
        format!("{snapshot_id}:{ref_id}:{}", Self::action_tag(action))
    }

    pub fn expected_window_action_consent_scope(hwnd: u64, action: WindowActionKind) -> String {
        format!("window:0x{hwnd:x}:{}", action.as_str())
    }

    /// Evaluate chord-level safety rules for `ActionKind::Hotkey` across UIA and visual targets.
    pub fn evaluate_hotkey_guard(&self, hotkey: &str) -> Result<bool, WpError> {
        let parsed = parse_hotkey(hotkey)?;
        if parsed.is_kill_switch() {
            return Err(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "hotkey '{}' is reserved as the WinPercept kill-switch",
                    parsed.canonical
                ),
            ));
        }
        if parsed.is_hard_blocked() && self.profile != PolicyProfile::VmSandbox {
            return Err(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "hotkey '{}' is blocked under '{}' policy profile",
                    parsed.canonical,
                    self.profile.as_str()
                ),
            ));
        }
        Ok(parsed.is_destructive())
    }

    /// Evaluate Tier 0 read operations (`observe`, `query`, `wait_for`).
    pub fn evaluate_read(&self, process_name: &str, title: &str) -> PolicyDecision {
        if self.is_privacy_blocked(process_name, title) {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::PrivacyAppBlocked,
                format!(
                    "access to privacy-protected application '{}' is blocked by [pii_deny_apps]",
                    if process_name.is_empty() {
                        title
                    } else {
                        process_name
                    }
                ),
            ));
        }

        if self.is_risk_blocked(process_name, title) && self.profile != PolicyProfile::VmSandbox {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "Tier 3 security/admin window '{}' is blocked under '{}' profile",
                    if process_name.is_empty() {
                        title
                    } else {
                        process_name
                    },
                    self.profile.as_str()
                ),
            ));
        }

        PolicyDecision::Allow
    }

    /// Evaluate visual capture (`inspect_visual`): enforces `[pii_deny_apps]` and Tier 3 blocks.
    pub fn evaluate_visual(&self, process_name: &str, title: &str) -> PolicyDecision {
        self.evaluate_read(process_name, title)
    }

    /// Evaluate mutating `act` / `batch` step against 4-tier policy and consent scope.
    pub fn evaluate_act(
        &self,
        process_name: &str,
        title: &str,
        snapshot_id: &str,
        bound: &BoundRef,
        action: &ActionKind,
        consent_token: Option<&str>,
    ) -> PolicyDecision {
        if self.is_privacy_blocked(process_name, title) {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::PrivacyAppBlocked,
                format!(
                    "access to privacy-protected application '{}' is blocked by [pii_deny_apps]",
                    if process_name.is_empty() {
                        title
                    } else {
                        process_name
                    }
                ),
            ));
        }

        let hotkey_destructive = match action {
            ActionKind::Hotkey { hotkey } => match self.evaluate_hotkey_guard(hotkey) {
                Ok(d) => d,
                Err(e) => return PolicyDecision::Deny(e),
            },
            ActionKind::Drag { points, .. } => {
                if points.len() < 2 || points.len() > 256 {
                    return PolicyDecision::Deny(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("drag requires 2..=256 points (got {})", points.len()),
                    ));
                }
                false
            }
            ActionKind::Scroll { dx, dy } => {
                if *dx == 0 && *dy == 0 {
                    return PolicyDecision::Deny(WpError::new(
                        ErrorCode::InvalidRequest,
                        "scroll requires non-zero dx or dy (120 units = 1 wheel notch)",
                    ));
                }
                if dx.abs() > 2400 || dy.abs() > 2400 {
                    return PolicyDecision::Deny(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("scroll delta out of bounds (-2400..=2400): dx={dx}, dy={dy}"),
                    ));
                }
                false
            }
            _ => false,
        };

        // Pure selection/display items (e.g. Explorer file listitem "delete-me") should not
        // require destructive consent merely to select or focus. Double-click (open/execute),
        // toggle, set_value, type_text, hotkey, drag, and all command/button/menu/custom/unknown roles remain gated.
        let selection_only_item = matches!(
            bound.fingerprint.role.as_str(),
            "listitem" | "treeitem" | "dataitem" | "tabitem" | "text"
        ) && matches!(action, ActionKind::Click | ActionKind::Focus);
        let target_destructive = hotkey_destructive
            || (!selection_only_item
                && (bound.is_destructive
                    || self.is_destructive(
                        &bound.fingerprint.name,
                        &bound.fingerprint.automation_id,
                    )));
        let tier = self.classify_action(process_name, title, target_destructive);

        if tier == RiskTier::BlockedAuthSecurity && self.profile != PolicyProfile::VmSandbox {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "Tier 3 security/registry/auth target '{}' is denied under '{}' profile",
                    if process_name.is_empty() {
                        title
                    } else {
                        process_name
                    },
                    self.profile.as_str()
                ),
            ));
        }

        match self.profile {
            PolicyProfile::Readonly => PolicyDecision::Deny(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "action '{}' on '{}' is denied under 'readonly' policy profile",
                    Self::action_tag(action),
                    bound.ref_id
                ),
            )),
            PolicyProfile::VmSandbox => PolicyDecision::Allow,
            PolicyProfile::Standard => {
                if tier == RiskTier::DestructiveExternal
                    && self.safety.require_consent_on_destructive
                {
                    let expected_scope =
                        Self::expected_consent_scope(snapshot_id, &bound.ref_id, action);
                    if consent_token == Some(expected_scope.as_str()) {
                        PolicyDecision::Allow
                    } else {
                        PolicyDecision::RequireConsent {
                            reason: format!(
                                "destructive action '{}' on ref '{}' ('{}') requires explicit consent token",
                                Self::action_tag(action),
                                bound.ref_id,
                                bound.fingerprint.name.as_str()
                            ),
                            expected_scope,
                        }
                    }
                } else {
                    PolicyDecision::Allow
                }
            }
        }
    }

    /// Evaluate explicit window-level actions (`window_close`, `close_tab`).
    pub fn evaluate_window_action(
        &self,
        process_name: &str,
        title: &str,
        hwnd: u64,
        action: WindowActionKind,
        consent_token: Option<&str>,
    ) -> PolicyDecision {
        if self.is_privacy_blocked(process_name, title) {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::PrivacyAppBlocked,
                format!(
                    "access to privacy-protected application '{}' is blocked by [pii_deny_apps]",
                    if process_name.is_empty() {
                        title
                    } else {
                        process_name
                    }
                ),
            ));
        }

        if self.is_risk_blocked(process_name, title) && self.profile != PolicyProfile::VmSandbox {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "Tier 3 security/registry/auth target '{}' is denied under '{}' profile",
                    if process_name.is_empty() {
                        title
                    } else {
                        process_name
                    },
                    self.profile.as_str()
                ),
            ));
        }

        match self.profile {
            PolicyProfile::Readonly => PolicyDecision::Deny(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "window action '{}' on 0x{hwnd:x} is denied under 'readonly' policy profile",
                    action.as_str()
                ),
            )),
            PolicyProfile::VmSandbox => PolicyDecision::Allow,
            PolicyProfile::Standard => {
                if self.safety.require_consent_on_destructive {
                    let expected_scope = Self::expected_window_action_consent_scope(hwnd, action);
                    if consent_token == Some(expected_scope.as_str()) {
                        PolicyDecision::Allow
                    } else {
                        PolicyDecision::RequireConsent {
                            reason: format!(
                                "window action '{}' on 0x{hwnd:x} requires explicit consent token",
                                action.as_str()
                            ),
                            expected_scope,
                        }
                    }
                } else {
                    PolicyDecision::Allow
                }
            }
        }
    }

    /// Deterministic per-operation consent scope token for mutating channel ops (`None` for read-only ops).
    ///
    /// Binds full canonical `SHA-256` payload hashes on value-carrying operations so the
    /// approved token matches the exact bytes/values to be written.
    pub fn expected_channel_consent_scope(req: &ChannelRequest) -> Option<String> {
        match req {
            ChannelRequest::Sys(SysOp::SetClipboardText { text }) => Some(format!(
                "channel:sys:set_clipboard_text:{}",
                sha256_hex(text.as_bytes())
            )),
            ChannelRequest::Excel(ExcelOp::WriteCell {
                workbook,
                sheet,
                cell,
                value,
            }) => Some(format!(
                "channel:excel:write_cell{}:{}:{cell}:{}",
                excel_workbook_scope_segment(workbook.as_deref()),
                sheet_or_active(sheet.as_deref()),
                sha256_hex(value.as_bytes())
            )),
            ChannelRequest::Excel(ExcelOp::WriteRange {
                workbook,
                sheet,
                range,
                values,
            }) => {
                let payload = serde_json::to_vec(values).unwrap_or_default();
                Some(format!(
                    "channel:excel:write_range{}:{}:{range}:{}",
                    excel_workbook_scope_segment(workbook.as_deref()),
                    sheet_or_active(sheet.as_deref()),
                    sha256_hex(&payload)
                ))
            }
            ChannelRequest::Office(OfficeOp::ReplaceText {
                document,
                find,
                replace,
                match_case,
                ..
            }) => {
                let payload = format!("{find}\0{replace}\0{match_case}");
                Some(format!(
                    "channel:office:replace_text{}:{}",
                    office_document_scope_segment(document.as_deref()),
                    sha256_hex(payload.as_bytes())
                ))
            }
            ChannelRequest::Office(OfficeOp::SetSlideText {
                document,
                slide_index,
                shape_index,
                text,
                ..
            }) => Some(format!(
                "channel:office:set_slide_text{}:{slide_index}:{shape_index}:{}",
                office_document_scope_segment(document.as_deref()),
                sha256_hex(text.as_bytes())
            )),
            ChannelRequest::Sys(SysOp::WriteFileText {
                path,
                content,
                create_if_missing,
            }) => Some(format!(
                "channel:sys:write_file_text:{}:{}:{}",
                sha256_hex(Self::canonicalize_excel_workbook_path(path).as_bytes()),
                if *create_if_missing { "c1" } else { "c0" },
                sha256_hex(content.as_bytes())
            )),
            ChannelRequest::Sys(SysOp::CopyFile {
                src,
                dst,
                overwrite,
            }) => Some(format!(
                "channel:sys:copy_file:{}:{}:{}",
                sha256_hex(Self::canonicalize_excel_workbook_path(src).as_bytes()),
                sha256_hex(Self::canonicalize_excel_workbook_path(dst).as_bytes()),
                if *overwrite { "o1" } else { "o0" }
            )),
            ChannelRequest::Sys(SysOp::MoveFile {
                src,
                dst,
                overwrite,
            }) => Some(format!(
                "channel:sys:move_file:{}:{}:{}",
                sha256_hex(Self::canonicalize_excel_workbook_path(src).as_bytes()),
                sha256_hex(Self::canonicalize_excel_workbook_path(dst).as_bytes()),
                if *overwrite { "o1" } else { "o0" }
            )),
            ChannelRequest::Cdp(CdpOp::ClickSelector {
                port,
                target_id,
                frame_id,
                selector,
                ..
            }) => Some(format!(
                "channel:cdp:click_selector:{}:{target_id}:frame={}:{selector}",
                port.unwrap_or(9222),
                Self::normalize_cdp_frame_id(frame_id.as_deref())
            )),
            ChannelRequest::Cdp(CdpOp::SetValueSelector {
                port,
                target_id,
                frame_id,
                selector,
                value,
                ..
            }) => Some(format!(
                "channel:cdp:set_value_selector:{}:{target_id}:frame={}:{selector}:{}",
                port.unwrap_or(9222),
                Self::normalize_cdp_frame_id(frame_id.as_deref()),
                sha256_hex(value.as_bytes())
            )),
            ChannelRequest::BrowserExt(BrowserExtOp::ClickSelector {
                tab_id,
                frame_id,
                selector,
            }) => Some(format!(
                "channel:browser_ext:click_selector:{tab_id}:frame={}:{selector}",
                frame_id.unwrap_or(0)
            )),
            ChannelRequest::BrowserExt(BrowserExtOp::SetValueSelector {
                tab_id,
                frame_id,
                selector,
                value,
            }) => Some(format!(
                "channel:browser_ext:set_value_selector:{tab_id}:frame={}:{selector}:{}",
                frame_id.unwrap_or(0),
                sha256_hex(value.as_bytes())
            )),
            ChannelRequest::Sys(
                SysOp::ListProcesses
                | SysOp::FileStat { .. }
                | SysOp::ReadFileTail { .. }
                | SysOp::ListDir { .. }
                | SysOp::GetClipboardText,
            )
            | ChannelRequest::Excel(ExcelOp::GetWorkbookStatus | ExcelOp::ReadRange { .. })
            | ChannelRequest::Office(
                OfficeOp::GetDocumentStatus { .. } | OfficeOp::ReadDocumentText { .. },
            )
            | ChannelRequest::Cdp(
                CdpOp::ListTargets { .. } | CdpOp::ListFrames { .. } | CdpOp::ObserveDom { .. },
            )
            | ChannelRequest::BrowserExt(
                BrowserExtOp::ListApprovedTabs | BrowserExtOp::ObserveDom { .. },
            ) => None,
        }
    }

    /// Compute the canonical origin (`scheme://host[:port]`, lowercased) for CDP consent binding (`WP-047`).
    pub fn normalize_cdp_origin(url: &str) -> String {
        let raw = url.trim();
        let lower = raw.to_ascii_lowercase();
        if let Some((scheme, rest)) = lower.split_once("://") {
            if scheme == "file" {
                return "file://".to_string();
            }
            let authority_end = rest
                .find(|c| matches!(c, '/' | '?' | '#'))
                .unwrap_or(rest.len());
            let authority = rest[..authority_end].trim();
            if authority.is_empty() {
                return format!("{scheme}://");
            }
            return format!("{scheme}://{authority}");
        }
        lower
    }

    /// Normalize a full CDP document URL (scheme+authority lowercased; path, query, and `#hash`
    /// preserved verbatim; empty path normalized to `/`) so same-document `pushState` and hash
    /// route transitions invalidate prior consent tokens.
    pub fn normalize_cdp_url(url: &str) -> String {
        let raw = url.trim();
        if let Some((scheme_raw, rest)) = raw.split_once("://") {
            let scheme = scheme_raw.to_ascii_lowercase();
            if scheme == "file" {
                return format!("file://{rest}");
            }
            let authority_end = rest
                .find(|c| matches!(c, '/' | '?' | '#'))
                .unwrap_or(rest.len());
            let authority = rest[..authority_end].trim().to_ascii_lowercase();
            let tail = &rest[authority_end..];
            let norm_tail = if tail.is_empty() || tail.starts_with('?') || tail.starts_with('#') {
                format!("/{tail}")
            } else {
                tail.to_string()
            };
            return format!("{scheme}://{authority}{norm_tail}");
        }
        raw.to_string()
    }

    /// Return true iff `loader_id` is present and not the legacy sentinel `"none"`.
    pub fn is_valid_cdp_loader_id(loader_id: &str) -> bool {
        let t = loader_id.trim();
        !t.is_empty() && !t.eq_ignore_ascii_case("none")
    }

    /// Normalize an optional CDP frame ID (`"top"` when omitted or blank).
    pub fn normalize_cdp_frame_id(frame_id: Option<&str>) -> String {
        frame_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("top")
            .to_string()
    }

    /// Return true iff `raw` is an explicit absolute Windows drive (`X:\...`) or UNC
    /// (`\\server\share\...`) workbook path (rejecting bare basenames, relative paths,
    /// drive-relative paths, device prefixes, and NTFS alternate data streams).
    pub fn is_explicit_full_workbook_path(raw: &str) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let norm = trimmed.replace('/', "\\");
        if norm.starts_with(r"\\.\") {
            return false;
        }
        let stripped = if let Some(rest) = norm.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else if let Some(rest) = norm.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            norm
        };
        let bytes = stripped.as_bytes();
        if bytes.len() >= 4
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\'
        {
            let rest = &stripped[3..];
            return !rest.trim_matches('\\').is_empty() && !rest.contains(':');
        }
        if let Some(unc_rest) = stripped.strip_prefix(r"\\") {
            if unc_rest.contains(':') {
                return false;
            }
            let segs: Vec<&str> = unc_rest.split('\\').filter(|s| !s.is_empty()).collect();
            return segs.len() >= 3;
        }
        false
    }

    /// Canonicalize an Excel workbook path for deterministic consent-scope hashing and
    /// TOCTOU comparison across `policy.rs` and `excel.rs` (resolving symlinks/junctions,
    /// `..`, 8.3 short names, `\\?\` prefixes, slash style, and casing).
    pub fn canonicalize_excel_workbook_path(raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        #[cfg(windows)]
        {
            crate::journal::canonicalize_path_for_compare(Path::new(trimmed))
                .to_string_lossy()
                .replace('/', "\\")
                .to_lowercase()
        }
        #[cfg(not(windows))]
        {
            let norm = trimmed.replace('/', "\\");
            let mut stripped = if let Some(rest) = norm.strip_prefix(r"\\?\UNC\") {
                format!(r"\\{rest}")
            } else if let Some(rest) = norm.strip_prefix(r"\\?\") {
                rest.to_string()
            } else {
                norm
            };
            let (prefix, rest) = if stripped.len() >= 3
                && stripped.as_bytes()[0].is_ascii_alphabetic()
                && stripped.as_bytes()[1] == b':'
                && stripped.as_bytes()[2] == b'\\'
            {
                let p = stripped[..3].to_string();
                (p, stripped.split_off(3))
            } else if let Some(r) = stripped.strip_prefix(r"\\") {
                (r"\\".to_string(), r.to_string())
            } else {
                (String::new(), stripped)
            };
            let mut parts: Vec<&str> = Vec::new();
            for seg in rest.split('\\') {
                if seg.is_empty() || seg == "." {
                    continue;
                }
                if seg == ".." {
                    parts.pop();
                    continue;
                }
                parts.push(seg);
            }
            format!("{prefix}{}", parts.join("\\")).to_lowercase()
        }
    }

    /// Return true if `target_id` is a mutable dynamic alias (`first` / `active`).
    pub fn is_cdp_target_alias(target_id: &str) -> bool {
        let t = target_id.trim();
        t.eq_ignore_ascii_case("first") || t.eq_ignore_ascii_case("active")
    }

    /// Compute the exact origin-, navigation-, URL-, and DOM-fingerprint-bound consent scope
    /// for mutating CDP ops (`WP-047`). Returns `None` if `loader_id`, `origin`, `url`, or
    /// `dom_fingerprint` is missing or invalid (fail-closed).
    pub fn expected_cdp_bound_consent_scope(
        req: &ChannelRequest,
        origin: &str,
        loader_id: &str,
        url: &str,
        dom_fingerprint: &str,
    ) -> Option<String> {
        if !Self::is_valid_cdp_loader_id(loader_id) {
            return None;
        }
        let norm_origin = Self::normalize_cdp_origin(origin);
        let norm_url = Self::normalize_cdp_url(url);
        let fp_trimmed = dom_fingerprint.trim();
        if norm_origin.is_empty() || norm_url.is_empty() || fp_trimmed.is_empty() {
            return None;
        }
        let origin_hash = sha256_hex(norm_origin.as_bytes());
        let nav = loader_id.trim();
        let url_hash = sha256_hex(norm_url.as_bytes());
        let dom_hash = sha256_hex(fp_trimmed.as_bytes());
        match req {
            ChannelRequest::Cdp(CdpOp::ClickSelector {
                port,
                target_id,
                frame_id,
                selector,
                ..
            }) => Some(format!(
                "channel:cdp:click_selector:{}:{target_id}:origin={origin_hash}:nav={nav}:url={url_hash}:dom={dom_hash}:frame={}:{selector}",
                port.unwrap_or(9222),
                Self::normalize_cdp_frame_id(frame_id.as_deref())
            )),
            ChannelRequest::Cdp(CdpOp::SetValueSelector {
                port,
                target_id,
                frame_id,
                selector,
                value,
                ..
            }) => Some(format!(
                "channel:cdp:set_value_selector:{}:{target_id}:origin={origin_hash}:nav={nav}:url={url_hash}:dom={dom_hash}:frame={}:{selector}:{}",
                port.unwrap_or(9222),
                Self::normalize_cdp_frame_id(frame_id.as_deref()),
                sha256_hex(value.as_bytes())
            )),
            _ => None,
        }
    }

    /// Compute the exact origin-, URL-, frame-, and DOM-fingerprint-bound consent scope
    /// for mutating MV3 WebExtension ops (`v2.0`).
    pub fn expected_browser_ext_bound_consent_scope(
        req: &ChannelRequest,
        origin: &str,
        url: &str,
        dom_fingerprint: &str,
    ) -> Option<String> {
        let norm_origin = Self::normalize_cdp_origin(origin);
        let norm_url = Self::normalize_cdp_url(url);
        let fp_trimmed = dom_fingerprint.trim();
        if norm_origin.is_empty() || norm_url.is_empty() || fp_trimmed.is_empty() {
            return None;
        }
        let origin_hash = sha256_hex(norm_origin.as_bytes());
        let url_hash = sha256_hex(norm_url.as_bytes());
        let dom_hash = sha256_hex(fp_trimmed.as_bytes());
        match req {
            ChannelRequest::BrowserExt(BrowserExtOp::ClickSelector {
                tab_id,
                frame_id,
                selector,
            }) => Some(format!(
                "channel:browser_ext:click_selector:{tab_id}:frame={}:origin={origin_hash}:url={url_hash}:dom={dom_hash}:{selector}",
                frame_id.unwrap_or(0)
            )),
            ChannelRequest::BrowserExt(BrowserExtOp::SetValueSelector {
                tab_id,
                frame_id,
                selector,
                value,
            }) => Some(format!(
                "channel:browser_ext:set_value_selector:{tab_id}:frame={}:origin={origin_hash}:url={url_hash}:dom={dom_hash}:{selector}:{}",
                frame_id.unwrap_or(0),
                sha256_hex(value.as_bytes())
            )),
            _ => None,
        }
    }

    /// Evaluate a mutating MV3 WebExtension operation against live page context (`v2.0`).
    pub fn evaluate_browser_ext_mutation_with_context(
        &self,
        req: &ChannelRequest,
        consent_token: Option<&str>,
        origin: &str,
        url: &str,
        dom_fingerprint: &str,
    ) -> PolicyDecision {
        if !self.channels.browser_ext.enabled {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::PolicyDenied,
                "browser_ext channel is disabled by default; enable [channels.browser_ext].enabled = true",
            ));
        }
        match self.profile {
            PolicyProfile::Readonly => {
                return PolicyDecision::Deny(WpError::new(
                    ErrorCode::PolicyDenied,
                    format!(
                        "mutating channel op '{}' is denied under 'readonly' policy profile",
                        channel_op_label(req)
                    ),
                ));
            }
            PolicyProfile::VmSandbox => return PolicyDecision::Allow,
            PolicyProfile::Standard => {}
        }
        let Some(expected_scope) =
            Self::expected_browser_ext_bound_consent_scope(req, origin, url, dom_fingerprint)
        else {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::ConsentRequired,
                "browser_ext mutating op requires valid origin, URL, and DOM fingerprint",
            ));
        };
        if !self.channels.require_consent_on_mutating {
            return PolicyDecision::Allow;
        }
        if consent_token == Some(expected_scope.as_str()) {
            PolicyDecision::Allow
        } else {
            let norm_origin = Self::normalize_cdp_origin(origin);
            let url_short = &sha256_hex(Self::normalize_cdp_url(url).as_bytes())[..12];
            let dom_short = &sha256_hex(dom_fingerprint.trim().as_bytes())[..12];
            PolicyDecision::RequireConsent {
                reason: format!(
                    "{} (origin='{norm_origin}', url_sha='{url_short}', dom_sha='{dom_short}')",
                    channel_consent_reason(req)
                ),
                expected_scope,
            }
        }
    }

    /// Evaluate a mutating CDP operation against live `(origin, loader_id, url, dom_fingerprint)`
    /// page context (`WP-047`). Fails closed when `loader_id`, `origin`, `url`, or
    /// `dom_fingerprint` is missing or `"none"`.
    pub fn evaluate_cdp_mutation_with_context(
        &self,
        req: &ChannelRequest,
        consent_token: Option<&str>,
        origin: &str,
        loader_id: &str,
        url: &str,
        dom_fingerprint: &str,
    ) -> PolicyDecision {
        match self.profile {
            PolicyProfile::Readonly => {
                return PolicyDecision::Deny(WpError::new(
                    ErrorCode::PolicyDenied,
                    format!(
                        "mutating channel op '{}' is denied under 'readonly' policy profile",
                        channel_op_label(req)
                    ),
                ));
            }
            PolicyProfile::VmSandbox => return PolicyDecision::Allow,
            PolicyProfile::Standard => {}
        }

        if let ChannelRequest::Cdp(
            CdpOp::ClickSelector { target_id, .. } | CdpOp::SetValueSelector { target_id, .. },
        ) = req
        {
            if Self::is_cdp_target_alias(target_id) {
                return PolicyDecision::Deny(WpError::new(
                    ErrorCode::InvalidRequest,
                    "CDP mutating op requires an explicit target_id (aliases 'first'/'active' are not allowed under 'standard' profile); run cdp targets first",
                ));
            }
        }

        if !Self::is_valid_cdp_loader_id(loader_id) {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::ConsentRequired,
                "CDP mutating op requires a valid non-empty frame loaderId from Page.getFrameTree; refusing unverified mutation",
            ));
        }

        let norm_origin = Self::normalize_cdp_origin(origin);
        let norm_url = Self::normalize_cdp_url(url);
        let fp_trimmed = dom_fingerprint.trim();
        if norm_origin.is_empty() || norm_url.is_empty() || fp_trimmed.is_empty() {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::ConsentRequired,
                "CDP mutating op requires valid origin, full URL, and target DOM fingerprint; refusing unverified mutation",
            ));
        }

        if !self.channels.require_consent_on_mutating {
            return PolicyDecision::Allow;
        }
        let Some(expected_scope) =
            Self::expected_cdp_bound_consent_scope(req, origin, loader_id, url, dom_fingerprint)
        else {
            return PolicyDecision::Deny(WpError::new(
                ErrorCode::ConsentRequired,
                "CDP mutating op page context could not be bound to consent scope; refusing unverified mutation",
            ));
        };
        if consent_token == Some(expected_scope.as_str()) {
            PolicyDecision::Allow
        } else {
            let nav = loader_id.trim();
            let url_short = &sha256_hex(norm_url.as_bytes())[..12];
            let dom_short = &sha256_hex(fp_trimmed.as_bytes())[..12];
            let base_reason = channel_consent_reason(req);
            PolicyDecision::RequireConsent {
                reason: format!(
                    "{base_reason} (origin='{norm_origin}', nav='{nav}', url_sha='{url_short}', dom_sha='{dom_short}')"
                ),
                expected_scope,
            }
        }
    }

    /// Evaluate multi-channel (`ch-sys`, `ch-com`, `ch-cdp`) read boundaries and mutating consent.
    pub fn evaluate_channel_op(
        &self,
        req: &ChannelRequest,
        consent_token: Option<&str>,
    ) -> PolicyDecision {
        match req {
            ChannelRequest::Sys(SysOp::ListProcesses)
            | ChannelRequest::Excel(ExcelOp::GetWorkbookStatus | ExcelOp::ReadRange { .. })
            | ChannelRequest::Cdp(
                CdpOp::ListTargets { .. } | CdpOp::ListFrames { .. } | CdpOp::ObserveDom { .. },
            ) => PolicyDecision::Allow,
            ChannelRequest::Office(
                OfficeOp::GetDocumentStatus { .. } | OfficeOp::ReadDocumentText { .. },
            ) => {
                if self.channels.office.enabled {
                    PolicyDecision::Allow
                } else {
                    PolicyDecision::Deny(WpError::new(
                        ErrorCode::PolicyDenied,
                        "office_com channel is disabled in policy configuration",
                    ))
                }
            }
            ChannelRequest::BrowserExt(
                BrowserExtOp::ListApprovedTabs | BrowserExtOp::ObserveDom { .. },
            ) => {
                if self.channels.browser_ext.enabled {
                    PolicyDecision::Allow
                } else {
                    PolicyDecision::Deny(WpError::new(
                        ErrorCode::PolicyDenied,
                        "browser_ext channel is disabled by default; enable [channels.browser_ext].enabled = true",
                    ))
                }
            }
            ChannelRequest::Sys(SysOp::GetClipboardText) => match self.profile {
                PolicyProfile::VmSandbox => PolicyDecision::Allow,
                PolicyProfile::Standard | PolicyProfile::Readonly => {
                    if self.channels.sys.allow_clipboard_read {
                        PolicyDecision::Allow
                    } else {
                        PolicyDecision::Deny(WpError::new(
                            ErrorCode::PolicyDenied,
                            format!(
                                "ch-sys clipboard read denied by default under '{}' profile; enable [channels.sys].allow_clipboard_read or pass --allow-clipboard-read",
                                self.profile.as_str()
                            ),
                        ))
                    }
                }
            },
            ChannelRequest::Sys(
                SysOp::FileStat { path }
                | SysOp::ReadFileTail { path, .. }
                | SysOp::ListDir { path, .. },
            ) => match self.profile {
                PolicyProfile::VmSandbox => PolicyDecision::Allow,
                PolicyProfile::Standard | PolicyProfile::Readonly => {
                    match self.evaluate_sys_read_path(path) {
                        Ok(()) => PolicyDecision::Allow,
                        Err(err) => PolicyDecision::Deny(err),
                    }
                }
            },
            ChannelRequest::Sys(
                SysOp::SetClipboardText { .. }
                | SysOp::WriteFileText { .. }
                | SysOp::CopyFile { .. }
                | SysOp::MoveFile { .. },
            )
            | ChannelRequest::Excel(ExcelOp::WriteCell { .. } | ExcelOp::WriteRange { .. })
            | ChannelRequest::Office(
                OfficeOp::ReplaceText { .. } | OfficeOp::SetSlideText { .. },
            )
            | ChannelRequest::Cdp(CdpOp::ClickSelector { .. } | CdpOp::SetValueSelector { .. })
            | ChannelRequest::BrowserExt(
                BrowserExtOp::ClickSelector { .. } | BrowserExtOp::SetValueSelector { .. },
            ) => match self.profile {
                PolicyProfile::Readonly => PolicyDecision::Deny(WpError::new(
                    ErrorCode::PolicyDenied,
                    format!(
                        "mutating channel op '{}' is denied under 'readonly' policy profile",
                        channel_op_label(req)
                    ),
                )),
                PolicyProfile::VmSandbox => PolicyDecision::Allow,
                PolicyProfile::Standard => {
                    match req {
                        ChannelRequest::Sys(SysOp::WriteFileText { path, .. }) => {
                            if let Err(err) = self.evaluate_sys_write_path(path) {
                                return PolicyDecision::Deny(err);
                            }
                        }
                        ChannelRequest::Sys(
                            SysOp::CopyFile { src, dst, .. } | SysOp::MoveFile { src, dst, .. },
                        ) => {
                            if matches!(req, ChannelRequest::Sys(SysOp::MoveFile { .. })) {
                                if let Err(err) = self.evaluate_sys_write_path(src) {
                                    return PolicyDecision::Deny(err);
                                }
                            } else if let Err(err) = self.evaluate_sys_read_path(src) {
                                return PolicyDecision::Deny(err);
                            }
                            if let Err(err) = self.evaluate_sys_write_path(dst) {
                                return PolicyDecision::Deny(err);
                            }
                        }
                        ChannelRequest::Excel(
                            ExcelOp::WriteCell { workbook, .. }
                            | ExcelOp::WriteRange { workbook, .. },
                        ) => {
                            let valid = workbook
                                .as_deref()
                                .map(PolicyEngine::is_explicit_full_workbook_path)
                                .unwrap_or(false);
                            if !valid {
                                return PolicyDecision::Deny(WpError::new(
                                        ErrorCode::InvalidRequest,
                                        "excel write requires an explicit absolute 'workbook' path (drive or UNC path, not a basename or relative path) under 'standard' profile; call excel status first",
                                    ));
                            }
                        }
                        ChannelRequest::Office(
                            OfficeOp::ReplaceText { document, .. }
                            | OfficeOp::SetSlideText { document, .. },
                        ) => {
                            if !self.channels.office.enabled {
                                return PolicyDecision::Deny(WpError::new(
                                    ErrorCode::PolicyDenied,
                                    "office_com channel is disabled in policy configuration",
                                ));
                            }
                            let valid = document
                                .as_deref()
                                .map(PolicyEngine::is_explicit_full_workbook_path)
                                .unwrap_or(false);
                            if !valid {
                                return PolicyDecision::Deny(WpError::new(
                                        ErrorCode::InvalidRequest,
                                        "office write requires an explicit absolute 'document' path (drive or UNC path, not a basename or relative path) under 'standard' profile; call office status first",
                                    ));
                            }
                        }
                        ChannelRequest::BrowserExt(_) => {
                            if !self.channels.browser_ext.enabled {
                                return PolicyDecision::Deny(WpError::new(
                                        ErrorCode::PolicyDenied,
                                        "browser_ext channel is disabled by default; enable [channels.browser_ext].enabled = true",
                                    ));
                            }
                        }
                        ChannelRequest::Cdp(
                            CdpOp::ClickSelector { target_id, .. }
                            | CdpOp::SetValueSelector { target_id, .. },
                        ) => {
                            if Self::is_cdp_target_alias(target_id) {
                                return PolicyDecision::Deny(WpError::new(
                                        ErrorCode::InvalidRequest,
                                        "CDP mutating op requires an explicit target_id (aliases 'first'/'active' are not allowed under 'standard' profile); run cdp targets first",
                                    ));
                            }
                        }
                        _ => {}
                    }
                    if !self.channels.require_consent_on_mutating {
                        return PolicyDecision::Allow;
                    }
                    let expected_scope = Self::expected_channel_consent_scope(req)
                        .expect("mutating channel op must define consent scope");
                    if consent_token == Some(expected_scope.as_str()) {
                        PolicyDecision::Allow
                    } else {
                        PolicyDecision::RequireConsent {
                            reason: channel_consent_reason(req),
                            expected_scope,
                        }
                    }
                }
            },
        }
    }

    /// Export the active `ch-sys` read boundary for handle-level re-verification in workers.
    /// Returns `None` under `PolicyProfile::VmSandbox`.
    pub fn sys_read_guard(&self) -> Option<crate::protocol::SysReadGuard> {
        if self.profile == PolicyProfile::VmSandbox {
            None
        } else {
            Some(crate::protocol::SysReadGuard {
                allowed_read_roots: self.channels.sys.allowed_read_roots.clone(),
                denied_path_patterns: self.channels.sys.denied_path_patterns.clone(),
            })
        }
    }

    /// Export the active `ch-sys` write boundary for handle-level re-verification in workers (`v2.0`).
    /// Returns `None` under `PolicyProfile::VmSandbox`.
    pub fn sys_write_guard(&self) -> Option<crate::protocol::SysWriteGuard> {
        if self.profile == PolicyProfile::VmSandbox {
            None
        } else {
            Some(crate::protocol::SysWriteGuard {
                allowed_write_roots: self.channels.sys.allowed_write_roots.clone(),
                denied_path_patterns: self.channels.sys.denied_path_patterns.clone(),
            })
        }
    }

    fn evaluate_sys_read_path(&self, raw: &str) -> Result<(), WpError> {
        validate_raw_sys_path(raw)?;
        let resolved_norm = resolve_and_normalize_target(raw)?;
        check_resolved_sys_path(
            &resolved_norm,
            &self.channels.sys.allowed_read_roots,
            &self.channels.sys.denied_path_patterns,
            raw.trim(),
        )
    }

    fn evaluate_sys_write_path(&self, raw: &str) -> Result<(), WpError> {
        validate_raw_sys_path(raw)?;
        let resolved_norm = resolve_and_normalize_target(raw)?;
        check_resolved_sys_write_path(
            &resolved_norm,
            &self.channels.sys.allowed_write_roots,
            &self.channels.sys.denied_path_patterns,
            raw.trim(),
        )
    }
}

/// Shared canonical write containment & sensitive-path denylist validator (`v2.0`).
pub fn check_resolved_sys_write_path(
    resolved_path: &Path,
    allowed_write_roots: &[String],
    denied_path_patterns: &[String],
    display_path: &str,
) -> Result<(), WpError> {
    if allowed_write_roots.is_empty() {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            "ch-sys file write denied: no allowed_write_roots configured (pass --allow-write-root <DIR>)",
        ));
    }
    check_resolved_sys_path_with_label(
        resolved_path,
        allowed_write_roots,
        denied_path_patterns,
        display_path,
        "write",
        "allowed_write_roots",
    )
}

/// Shared canonical containment & sensitive-path denylist validator used both by
/// daemon pre-checks and worker handle-level (`GetFinalPathNameByHandleW`) TOCTOU checks.
pub fn check_resolved_sys_path(
    resolved_path: &Path,
    allowed_read_roots: &[String],
    denied_path_patterns: &[String],
    display_path: &str,
) -> Result<(), WpError> {
    check_resolved_sys_path_with_label(
        resolved_path,
        allowed_read_roots,
        denied_path_patterns,
        display_path,
        "read",
        "allowed_read_roots",
    )
}

fn check_resolved_sys_path_with_label(
    resolved_path: &Path,
    allowed_roots: &[String],
    denied_path_patterns: &[String],
    display_path: &str,
    verb: &str,
    roots_name: &str,
) -> Result<(), WpError> {
    if allowed_roots.is_empty() {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            format!("ch-sys file {verb} denied: no {roots_name} configured"),
        ));
    }

    let canonical_roots: Vec<PathBuf> = allowed_roots
        .iter()
        .filter(|r| !r.trim().is_empty())
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .map(|p| normalize_windows_path(&p))
        .collect();

    if canonical_roots.is_empty() {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            format!("ch-sys file {verb} denied: no configured {roots_name} resolved to an existing directory"),
        ));
    }

    let resolved_norm = normalize_windows_path(resolved_path);
    if !canonical_roots
        .iter()
        .any(|root| resolved_norm.starts_with(root))
    {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            format!(
                "ch-sys file {verb} denied: path '{}' is outside configured {roots_name}",
                display_path
            ),
        ));
    }

    let norm_slash = resolved_norm.to_string_lossy().replace('\\', "/");
    let built_in = default_denied_path_patterns();
    for pat in built_in.iter().chain(denied_path_patterns.iter()) {
        if matches_denied_pattern(&norm_slash, pat) {
            return Err(WpError::new(
                ErrorCode::PolicyDenied,
                format!(
                    "ch-sys file {verb} denied: path matches sensitive-path denylist pattern '{pat}'"
                ),
            ));
        }
    }

    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn sheet_or_active(sheet: Option<&str>) -> &str {
    sheet
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("active")
}

fn channel_op_label(req: &ChannelRequest) -> &'static str {
    match req {
        ChannelRequest::Sys(SysOp::ListProcesses) => "sys.list_processes",
        ChannelRequest::Sys(SysOp::FileStat { .. }) => "sys.file_stat",
        ChannelRequest::Sys(SysOp::ReadFileTail { .. }) => "sys.read_file_tail",
        ChannelRequest::Sys(SysOp::ListDir { .. }) => "sys.list_dir",
        ChannelRequest::Sys(SysOp::WriteFileText { .. }) => "sys.write_file_text",
        ChannelRequest::Sys(SysOp::CopyFile { .. }) => "sys.copy_file",
        ChannelRequest::Sys(SysOp::MoveFile { .. }) => "sys.move_file",
        ChannelRequest::Sys(SysOp::GetClipboardText) => "sys.get_clipboard_text",
        ChannelRequest::Sys(SysOp::SetClipboardText { .. }) => "sys.set_clipboard_text",
        ChannelRequest::Excel(ExcelOp::GetWorkbookStatus) => "excel.get_workbook_status",
        ChannelRequest::Excel(ExcelOp::ReadRange { .. }) => "excel.read_range",
        ChannelRequest::Excel(ExcelOp::WriteCell { .. }) => "excel.write_cell",
        ChannelRequest::Excel(ExcelOp::WriteRange { .. }) => "excel.write_range",
        ChannelRequest::Office(OfficeOp::GetDocumentStatus { .. }) => "office.get_document_status",
        ChannelRequest::Office(OfficeOp::ReadDocumentText { .. }) => "office.read_document_text",
        ChannelRequest::Office(OfficeOp::ReplaceText { .. }) => "office.replace_text",
        ChannelRequest::Office(OfficeOp::SetSlideText { .. }) => "office.set_slide_text",
        ChannelRequest::Cdp(CdpOp::ListTargets { .. }) => "cdp.list_targets",
        ChannelRequest::Cdp(CdpOp::ListFrames { .. }) => "cdp.list_frames",
        ChannelRequest::Cdp(CdpOp::ObserveDom { .. }) => "cdp.observe_dom",
        ChannelRequest::Cdp(CdpOp::ClickSelector { .. }) => "cdp.click_selector",
        ChannelRequest::Cdp(CdpOp::SetValueSelector { .. }) => "cdp.set_value_selector",
        ChannelRequest::BrowserExt(BrowserExtOp::ListApprovedTabs) => {
            "browser_ext.list_approved_tabs"
        }
        ChannelRequest::BrowserExt(BrowserExtOp::ObserveDom { .. }) => "browser_ext.observe_dom",
        ChannelRequest::BrowserExt(BrowserExtOp::ClickSelector { .. }) => {
            "browser_ext.click_selector"
        }
        ChannelRequest::BrowserExt(BrowserExtOp::SetValueSelector { .. }) => {
            "browser_ext.set_value_selector"
        }
    }
}

fn office_document_scope_segment(document: Option<&str>) -> String {
    let Some(raw) = document.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let norm = PolicyEngine::canonicalize_excel_workbook_path(raw);
    format!(":doc={}", sha256_hex(norm.as_bytes()))
}

fn excel_workbook_scope_segment(workbook: Option<&str>) -> String {
    let Some(raw) = workbook.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    let norm = PolicyEngine::canonicalize_excel_workbook_path(raw);
    format!(":wb={}", sha256_hex(norm.as_bytes()))
}

fn channel_consent_reason(req: &ChannelRequest) -> String {
    match req {
        ChannelRequest::Sys(SysOp::SetClipboardText { .. }) => {
            "channel op 'sys.set_clipboard_text' requires explicit consent token".into()
        }
        ChannelRequest::Excel(ExcelOp::WriteCell {
            workbook,
            sheet,
            cell,
            ..
        }) => format!(
            "channel op 'excel.write_cell' on '{}{}:{cell}' requires explicit consent token",
            workbook
                .as_deref()
                .map(|w| format!("[{w}] "))
                .unwrap_or_default(),
            sheet_or_active(sheet.as_deref())
        ),
        ChannelRequest::Excel(ExcelOp::WriteRange {
            workbook,
            sheet,
            range,
            ..
        }) => format!(
            "channel op 'excel.write_range' on '{}{}:{range}' requires explicit consent token",
            workbook
                .as_deref()
                .map(|w| format!("[{w}] "))
                .unwrap_or_default(),
            sheet_or_active(sheet.as_deref())
        ),
        ChannelRequest::Cdp(CdpOp::ClickSelector {
            target_id,
            selector,
            ..
        }) => format!(
            "channel op 'cdp.click_selector' on '{target_id}:{selector}' requires explicit consent token"
        ),
        ChannelRequest::Cdp(CdpOp::SetValueSelector {
            target_id,
            selector,
            ..
        }) => format!(
            "channel op 'cdp.set_value_selector' on '{target_id}:{selector}' requires explicit consent token"
        ),
        _ => format!(
            "channel op '{}' requires explicit consent token",
            channel_op_label(req)
        ),
    }
}

fn validate_raw_sys_path(raw: &str) -> Result<(), WpError> {
    if raw.trim().is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "ch-sys file path must not be empty",
        ));
    }

    let slash_norm = raw.replace('\\', "/");
    if slash_norm.starts_with("//?/") || slash_norm.starts_with("//./") {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            "ch-sys file read denied: verbatim or device path prefixes are forbidden",
        ));
    }

    let mut comps = Path::new(raw).components();
    if matches!(comps.next(), Some(Component::Prefix(_)))
        && !matches!(comps.next(), Some(Component::RootDir))
    {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            "ch-sys file read denied: drive-relative Windows paths are forbidden",
        ));
    }

    if raw
        .split(['/', '\\'])
        .any(|seg| seg == ".." || seg.trim_end_matches(' ') == "..")
    {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            "ch-sys file read denied: parent directory traversal ('..') is forbidden",
        ));
    }

    let bytes = raw.as_bytes();
    let after_drive = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &raw[2..]
    } else {
        raw
    };
    if after_drive.contains(':') {
        return Err(WpError::new(
            ErrorCode::PolicyDenied,
            "ch-sys file read denied: NTFS alternate data stream syntax (':') is forbidden",
        ));
    }

    Ok(())
}

fn normalize_windows_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    let stripped = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    };
    if cfg!(windows) {
        PathBuf::from(stripped.to_lowercase())
    } else {
        PathBuf::from(stripped)
    }
}

fn resolve_and_normalize_target(raw: &str) -> Result<PathBuf, WpError> {
    let raw_path = Path::new(raw);
    let abs_target = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| {
                WpError::new(
                    ErrorCode::PolicyDenied,
                    format!("ch-sys file read denied: failed to resolve current_dir: {e}"),
                )
            })?
            .join(raw_path)
    };

    match std::fs::symlink_metadata(&abs_target) {
        Ok(_) => {
            let canon = std::fs::canonicalize(&abs_target).map_err(|e| {
                WpError::new(
                    ErrorCode::PolicyDenied,
                    format!("ch-sys file read denied: unresolvable symlink/path: {e}"),
                )
            })?;
            Ok(normalize_windows_path(&canon))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut cur = abs_target;
            let mut tail: Vec<std::ffi::OsString> = Vec::new();
            loop {
                match std::fs::symlink_metadata(&cur) {
                    Ok(_) => {
                        let canon = std::fs::canonicalize(&cur).map_err(|err| {
                            WpError::new(
                                ErrorCode::PolicyDenied,
                                format!("ch-sys file read denied: unresolvable ancestor symlink/path: {err}"),
                            )
                        })?;
                        let mut resolved = normalize_windows_path(&canon);
                        for seg in tail.iter().rev() {
                            let s = seg.to_string_lossy();
                            if s == "." {
                                continue;
                            }
                            if s == ".." {
                                return Err(WpError::new(
                                    ErrorCode::PolicyDenied,
                                    "ch-sys file read denied: parent directory traversal ('..') is forbidden",
                                ));
                            }
                            let part = if cfg!(windows) {
                                s.to_lowercase()
                            } else {
                                s.into_owned()
                            };
                            resolved.push(part);
                        }
                        return Ok(resolved);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        let Some(name) = cur.file_name().map(|n| n.to_os_string()) else {
                            return Err(WpError::new(
                                ErrorCode::PolicyDenied,
                                "ch-sys file read denied: no existing ancestor found",
                            ));
                        };
                        tail.push(name);
                        if !cur.pop() {
                            return Err(WpError::new(
                                ErrorCode::PolicyDenied,
                                "ch-sys file read denied: no existing ancestor found",
                            ));
                        }
                    }
                    Err(err) => {
                        return Err(WpError::new(
                            ErrorCode::PolicyDenied,
                            format!("ch-sys file read denied: ancestor metadata error: {err}"),
                        ));
                    }
                }
            }
        }
        Err(e) => Err(WpError::new(
            ErrorCode::PolicyDenied,
            format!("ch-sys file read denied: metadata check failed: {e}"),
        )),
    }
}

fn matches_denied_pattern(norm_slash_path: &str, pat: &str) -> bool {
    let pat = pat.replace('\\', "/").trim().to_lowercase();
    if pat.is_empty() {
        return false;
    }

    let path_lower = norm_slash_path.replace('\\', "/").to_lowercase();
    let path_stripped = path_lower
        .strip_prefix("//?/unc/")
        .map(|r| format!("//{r}"))
        .or_else(|| path_lower.strip_prefix("//?/").map(|r| r.to_string()))
        .unwrap_or(path_lower);

    let norm_clean = path_stripped
        .split('/')
        .enumerate()
        .map(|(idx, seg)| {
            let no_stream = if idx == 0
                && seg.len() == 2
                && seg.as_bytes()[0].is_ascii_alphabetic()
                && seg.as_bytes()[1] == b':'
            {
                seg
            } else {
                seg.split(':').next().unwrap_or(seg)
            };
            no_stream.trim_end_matches(['.', ' '])
        })
        .collect::<Vec<_>>()
        .join("/");

    let norm_with_slash = format!("{}/", norm_clean.trim_end_matches('/'));
    let file_name = norm_clean.rsplit('/').next().unwrap_or("");

    if pat == ".env" {
        norm_clean
            .split('/')
            .any(|seg| seg == ".env" || seg.starts_with(".env."))
    } else if pat.contains('/') {
        norm_clean.contains(&pat) || norm_with_slash.contains(&pat)
    } else {
        file_name == pat
            || file_name.starts_with(&format!("{pat}."))
            || norm_clean.split('/').any(|seg| seg == pat)
            || norm_clean.contains(&pat)
    }
}
