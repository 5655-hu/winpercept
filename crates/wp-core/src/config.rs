//! Pure-Rust configuration loader and strict flat-TOML parser (`config/*.toml`).
//!
//! Zero external crate dependencies (`V3` + ReDoS-free).

use crate::consent::ConsentMode;
use crate::error::{ErrorCode, WpError};
use crate::flight::FlightConfig;
use crate::policy::PolicyProfile;
use crate::protocol::BudgetConfig;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffBudgetConfig {
    pub max_bytes: usize,
    pub max_nodes: usize,
}

impl Default for DiffBudgetConfig {
    fn default() -> Self {
        Self {
            max_bytes: 1200,
            max_nodes: 20,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonConfig {
    pub idle_exit_secs: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            idle_exit_secs: 300,
        }
    }
}

fn default_consent_ttl_ms() -> u64 {
    60_000
}

fn default_onnx_timeout_ms() -> u64 {
    1500
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SafetyConfig {
    pub allow_silent_rebind_on_destructive: bool,
    pub require_post_verify: bool,
    pub redact_passwords: bool,
    pub require_consent_on_destructive: bool,
    pub allow_pointer_fallback_default: bool,
    #[serde(default)]
    pub consent_mode: ConsentMode,
    #[serde(default = "default_consent_ttl_ms")]
    pub consent_challenge_ttl_ms: u64,
    #[serde(default = "default_true")]
    pub allow_session_consent_rules: bool,
}

impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            allow_silent_rebind_on_destructive: false,
            require_post_verify: true,
            redact_passwords: true,
            require_consent_on_destructive: true,
            allow_pointer_fallback_default: false,
            consent_mode: ConsentMode::Deterministic,
            consent_challenge_ttl_ms: default_consent_ttl_ms(),
            allow_session_consent_rules: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverConfig {
    pub raw_input_window_ms: u64,
    pub raw_input_threshold_units: i64,
    pub kill_switch: String,
}

impl Default for TakeoverConfig {
    fn default() -> Self {
        Self {
            raw_input_window_ms: 250,
            raw_input_threshold_units: 40,
            kill_switch: "Ctrl+Alt+Pause".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskBlockedConfig {
    pub process_names: Vec<String>,
    pub title_keywords: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualConfig {
    pub capture_ttl_ms: u64,
    pub max_dhash_distance: u32,
    pub max_consecutive_visual: u32,
    pub som_max_edge: u32,
    pub raw_max_edge: u32,
    pub som_max_marks: usize,
    #[serde(default = "default_true")]
    pub allow_capture_relative_click: bool,
    #[serde(default)]
    pub onnx_sidecar_enabled: bool,
    #[serde(default)]
    pub onnx_sidecar_pipe: String,
    #[serde(default = "default_onnx_timeout_ms")]
    pub onnx_timeout_ms: u64,
}

impl Default for VisualConfig {
    fn default() -> Self {
        Self {
            capture_ttl_ms: 5000,
            max_dhash_distance: 4,
            max_consecutive_visual: 3,
            som_max_edge: 1024,
            raw_max_edge: 1280,
            som_max_marks: 25,
            allow_capture_relative_click: true,
            onnx_sidecar_enabled: false,
            onnx_sidecar_pipe: String::new(),
            onnx_timeout_ms: default_onnx_timeout_ms(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerConfig {
    pub isolated_worker: bool,
    pub max_restarts: u64,
    pub ping_timeout_ms: u64,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            isolated_worker: true,
            max_restarts: 8,
            ping_timeout_ms: 1500,
        }
    }
}

impl Default for RiskBlockedConfig {
    fn default() -> Self {
        Self {
            process_names: vec![
                "CredentialUIBroker.exe".into(),
                "SecHealthUI.exe".into(),
                "regedit.exe".into(),
                "Taskmgr.exe".into(),
            ],
            title_keywords: vec![
                "windows security".into(),
                "user account control".into(),
                "registry editor".into(),
                "用户账户控制".into(),
                "注册表编辑器".into(),
            ],
        }
    }
}

/// Built-in sensitive path patterns denied for `ch-sys` file reads across `standard` and `readonly` profiles.
pub fn default_denied_path_patterns() -> Vec<String> {
    vec![
        "/.ssh/".into(),
        "/.aws/".into(),
        "/.gnupg/".into(),
        "/.kube/".into(),
        "/.azure/".into(),
        "/appdata/local/google/chrome/user data/".into(),
        "/appdata/local/microsoft/edge/user data/".into(),
        "/appdata/roaming/mozilla/firefox/profiles/".into(),
        "/windows/system32/config/".into(),
        "ntuser.dat".into(),
        ".env".into(),
    ]
}

fn default_true() -> bool {
    true
}

/// Fail-closed policy configuration for `ch-sys` file and clipboard reads/writes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysChannelPolicy {
    #[serde(default)]
    pub allowed_read_roots: Vec<String>,
    #[serde(default)]
    pub allowed_write_roots: Vec<String>,
    #[serde(default = "default_denied_path_patterns")]
    pub denied_path_patterns: Vec<String>,
    #[serde(default)]
    pub allow_clipboard_read: bool,
}

impl Default for SysChannelPolicy {
    fn default() -> Self {
        Self {
            allowed_read_roots: Vec::new(),
            allowed_write_roots: Vec::new(),
            denied_path_patterns: default_denied_path_patterns(),
            allow_clipboard_read: false,
        }
    }
}

/// Opt-in policy configuration for the MV3 WebExtension Native Messaging bridge (`v2.0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BrowserExtChannelPolicy {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub pipe_name: String,
}

/// Policy configuration for Word/PowerPoint/WPS COM (`ch-com`, `v2.0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfficeChannelPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for OfficeChannelPolicy {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Policy configuration for multi-channel (`ch-sys`, `ch-com`, `ch-cdp`, `browser_ext`) ops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelPolicyConfig {
    #[serde(default)]
    pub sys: SysChannelPolicy,
    #[serde(default)]
    pub office: OfficeChannelPolicy,
    #[serde(default)]
    pub browser_ext: BrowserExtChannelPolicy,
    #[serde(default = "default_true")]
    pub require_consent_on_mutating: bool,
}

impl Default for ChannelPolicyConfig {
    fn default() -> Self {
        Self {
            sys: SysChannelPolicy::default(),
            office: OfficeChannelPolicy::default(),
            browser_ext: BrowserExtChannelPolicy::default(),
            require_consent_on_mutating: true,
        }
    }
}

/// Complete runtime configuration merged from `budget.default.toml` and `policy.standard.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConfig {
    pub observe: BudgetConfig,
    #[serde(default = "default_true")]
    pub enable_msaa_fallback: bool,
    pub diff: DiffBudgetConfig,
    pub daemon: DaemonConfig,
    #[serde(default)]
    pub visual: VisualConfig,
    #[serde(default)]
    pub worker: WorkerConfig,
    #[serde(default)]
    pub flight_recorder: FlightConfig,
    pub profile: PolicyProfile,
    pub safety: SafetyConfig,
    pub takeover: TakeoverConfig,
    #[serde(default)]
    pub channels: ChannelPolicyConfig,
    pub destructive_keywords: Vec<String>,
    pub pii_deny_apps: Vec<String>,
    pub risk_blocked: RiskBlockedConfig,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            observe: BudgetConfig::default(),
            enable_msaa_fallback: true,
            diff: DiffBudgetConfig::default(),
            daemon: DaemonConfig::default(),
            visual: VisualConfig::default(),
            worker: WorkerConfig::default(),
            flight_recorder: FlightConfig::default(),
            profile: PolicyProfile::Standard,
            safety: SafetyConfig::default(),
            takeover: TakeoverConfig::default(),
            channels: ChannelPolicyConfig::default(),
            destructive_keywords: vec![
                "delete".into(),
                "remove".into(),
                "pay".into(),
                "purchase".into(),
                "send".into(),
                "transfer".into(),
                "format".into(),
                "删除".into(),
                "支付".into(),
                "付款".into(),
                "转账".into(),
                "发送".into(),
                "清空".into(),
            ],
            pii_deny_apps: vec![
                "KeePass.exe".into(),
                "1Password.exe".into(),
                "Bitwarden.exe".into(),
            ],
            risk_blocked: RiskBlockedConfig::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum TomlVal {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    StrArray(Vec<String>),
}

impl TomlVal {
    fn as_bool(&self, key: &str) -> Result<bool, WpError> {
        match self {
            Self::Bool(b) => Ok(*b),
            _ => Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("config key '{key}' expected boolean"),
            )),
        }
    }

    fn as_usize(&self, key: &str) -> Result<usize, WpError> {
        match self {
            Self::Int(n) if *n >= 0 => Ok(*n as usize),
            _ => Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("config key '{key}' expected non-negative integer"),
            )),
        }
    }

    fn as_u32(&self, key: &str) -> Result<u32, WpError> {
        match self {
            Self::Int(n) if *n >= 0 && *n <= u32::MAX as i64 => Ok(*n as u32),
            _ => Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("config key '{key}' expected non-negative 32-bit integer"),
            )),
        }
    }

    fn as_u64(&self, key: &str) -> Result<u64, WpError> {
        match self {
            Self::Int(n) if *n >= 0 => Ok(*n as u64),
            _ => Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("config key '{key}' expected non-negative integer"),
            )),
        }
    }

    fn as_i64(&self, key: &str) -> Result<i64, WpError> {
        match self {
            Self::Int(n) => Ok(*n),
            _ => Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("config key '{key}' expected integer"),
            )),
        }
    }

    fn as_f64(&self, key: &str) -> Result<f64, WpError> {
        match self {
            Self::Float(f) => Ok(*f),
            Self::Int(n) => Ok(*n as f64),
            _ => Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("config key '{key}' expected number"),
            )),
        }
    }

    fn as_str(&self, key: &str) -> Result<String, WpError> {
        match self {
            Self::Str(s) => Ok(s.clone()),
            _ => Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("config key '{key}' expected string"),
            )),
        }
    }

    fn as_str_array(&self, key: &str) -> Result<Vec<String>, WpError> {
        match self {
            Self::StrArray(arr) => Ok(arr.clone()),
            _ => Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("config key '{key}' expected string array"),
            )),
        }
    }
}

fn strip_comment_outside_quotes(line: &str) -> &str {
    let mut in_quote = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quote {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quote = false;
            }
        } else if ch == '"' {
            in_quote = true;
        } else if ch == '#' {
            return &line[..idx];
        }
    }
    line
}

fn parse_quoted_str(raw: &str) -> Result<(String, &str), WpError> {
    let s = raw.trim_start();
    if !s.starts_with('"') {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("expected quoted string near '{s}'"),
        ));
    }
    let mut out = String::new();
    let mut escaped = false;
    for (idx, ch) in s[1..].char_indices() {
        if escaped {
            match ch {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            let rest = &s[1 + idx + 1..];
            return Ok((out, rest));
        }
        out.push(ch);
    }
    Err(WpError::new(
        ErrorCode::InvalidRequest,
        "unterminated quoted string in TOML config",
    ))
}

fn parse_toml_value(raw: &str) -> Result<TomlVal, WpError> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "empty value in TOML config",
        ));
    }
    if s.starts_with('"') {
        let (val, rest) = parse_quoted_str(s)?;
        if !rest.trim().is_empty() {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("unexpected trailing characters after string: '{rest}'"),
            ));
        }
        return Ok(TomlVal::Str(val));
    }
    if s.starts_with('[') {
        if !s.ends_with(']') {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                "unterminated array in TOML config",
            ));
        }
        let mut inner = s[1..s.len() - 1].trim();
        let mut items = Vec::new();
        while !inner.is_empty() {
            let (item, rest) = parse_quoted_str(inner)?;
            items.push(item);
            let rest_trimmed = rest.trim_start();
            if rest_trimmed.is_empty() {
                break;
            }
            if let Some(after_comma) = rest_trimmed.strip_prefix(',') {
                inner = after_comma.trim_start();
            } else {
                return Err(WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("expected ',' in TOML array near '{rest_trimmed}'"),
                ));
            }
        }
        return Ok(TomlVal::StrArray(items));
    }
    if s == "true" {
        return Ok(TomlVal::Bool(true));
    }
    if s == "false" {
        return Ok(TomlVal::Bool(false));
    }
    if s.contains('.') {
        let f = s.parse::<f64>().map_err(|_| {
            WpError::new(
                ErrorCode::InvalidRequest,
                format!("invalid float literal '{s}' in TOML config"),
            )
        })?;
        return Ok(TomlVal::Float(f));
    }
    let n = s.parse::<i64>().map_err(|_| {
        WpError::new(
            ErrorCode::InvalidRequest,
            format!("invalid TOML literal '{s}'"),
        )
    })?;
    Ok(TomlVal::Int(n))
}

fn brackets_balanced_outside_quotes(s: &str) -> bool {
    let mut in_quote = false;
    let mut escaped = false;
    let mut depth = 0i32;
    for ch in s.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quote {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quote = false;
            }
        } else {
            match ch {
                '"' => in_quote = true,
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
        }
    }
    !in_quote && depth <= 0
}

fn parse_flat_toml_entries(content: &str) -> Result<Vec<(String, String, TomlVal)>, WpError> {
    let mut section = String::new();
    let mut entries = Vec::new();
    let mut pending_key: Option<String> = None;
    let mut pending_val = String::new();

    for raw_line in content.lines() {
        let line = strip_comment_outside_quotes(raw_line).trim();
        if line.is_empty() {
            continue;
        }

        if let Some(key) = pending_key.take() {
            pending_val.push(' ');
            pending_val.push_str(line);
            if brackets_balanced_outside_quotes(&pending_val) {
                let val = parse_toml_value(&pending_val)?;
                entries.push((section.clone(), key, val));
                pending_val.clear();
            } else {
                pending_key = Some(key);
            }
            continue;
        }

        if line.starts_with('[') {
            if !line.ends_with(']') || line.len() < 3 {
                return Err(WpError::new(
                    ErrorCode::InvalidRequest,
                    format!("malformed TOML section header '{line}'"),
                ));
            }
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }

        let Some((k, v)) = line.split_once('=') else {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!("malformed TOML line (expected key = value): '{line}'"),
            ));
        };
        let key = k.trim().to_string();
        if key.is_empty() {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                "empty TOML key before '='",
            ));
        }
        let val_str = v.trim();
        if val_str.starts_with('[') && !brackets_balanced_outside_quotes(val_str) {
            pending_key = Some(key);
            pending_val = val_str.to_string();
            continue;
        }
        let val = parse_toml_value(val_str)?;
        entries.push((section.clone(), key, val));
    }

    if pending_key.is_some() {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "unterminated multi-line array in TOML config",
        ));
    }

    Ok(entries)
}

impl RuntimeConfig {
    /// Parse and overlay `budget.default.toml` content onto `self`.
    pub fn parse_budget_toml(&mut self, content: &str) -> Result<(), WpError> {
        for (section, key, val) in parse_flat_toml_entries(content)? {
            match (section.as_str(), key.as_str()) {
                ("observe", "max_bytes") => self.observe.max_bytes = val.as_usize(&key)?,
                ("observe", "max_nodes") => self.observe.max_nodes = val.as_usize(&key)?,
                ("observe", "max_visited") => self.observe.max_visited = val.as_usize(&key)?,
                ("observe", "max_depth") => self.observe.max_depth = val.as_usize(&key)?,
                ("observe", "timeout_ms") => self.observe.timeout_ms = val.as_u64(&key)?,
                ("observe", "quality_threshold") => {
                    self.observe.quality_threshold = val.as_f64(&key)?
                }
                ("observe", "enable_msaa_fallback") => {
                    self.enable_msaa_fallback = val.as_bool(&key)?
                }
                ("diff", "max_bytes") => self.diff.max_bytes = val.as_usize(&key)?,
                ("diff", "max_nodes") => self.diff.max_nodes = val.as_usize(&key)?,
                ("daemon", "idle_exit_secs") => self.daemon.idle_exit_secs = val.as_u64(&key)?,
                ("visual", "capture_ttl_ms") => self.visual.capture_ttl_ms = val.as_u64(&key)?,
                ("visual", "max_dhash_distance") => {
                    self.visual.max_dhash_distance = val.as_u32(&key)?
                }
                ("visual", "max_consecutive_visual") => {
                    self.visual.max_consecutive_visual = val.as_u32(&key)?
                }
                ("visual", "som_max_edge") => self.visual.som_max_edge = val.as_u32(&key)?,
                ("visual", "raw_max_edge") => self.visual.raw_max_edge = val.as_u32(&key)?,
                ("visual", "som_max_marks") => self.visual.som_max_marks = val.as_usize(&key)?,
                ("visual", "allow_capture_relative_click") => {
                    self.visual.allow_capture_relative_click = val.as_bool(&key)?
                }
                ("visual", "onnx_sidecar_enabled") => {
                    self.visual.onnx_sidecar_enabled = val.as_bool(&key)?
                }
                ("visual", "onnx_sidecar_pipe") => {
                    self.visual.onnx_sidecar_pipe = val.as_str(&key)?
                }
                ("visual", "onnx_timeout_ms") => self.visual.onnx_timeout_ms = val.as_u64(&key)?,
                ("worker", "isolated_worker") => self.worker.isolated_worker = val.as_bool(&key)?,
                ("worker", "max_restarts") => self.worker.max_restarts = val.as_u64(&key)?,
                ("worker", "ping_timeout_ms") => self.worker.ping_timeout_ms = val.as_u64(&key)?,
                ("flight_recorder", "enabled") => {
                    self.flight_recorder.enabled = val.as_bool(&key)?
                }
                ("flight_recorder", "max_events") => {
                    self.flight_recorder.max_events = val.as_usize(&key)?
                }
                ("flight_recorder", "output_dir") => {
                    let s = val.as_str(&key)?;
                    self.flight_recorder.output_dir =
                        if s.trim().is_empty() { None } else { Some(s) };
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Parse and overlay `policy.standard.toml` content onto `self`.
    pub fn parse_policy_toml(&mut self, content: &str) -> Result<(), WpError> {
        for (section, key, val) in parse_flat_toml_entries(content)? {
            match (section.as_str(), key.as_str()) {
                ("policy", "profile") => {
                    let s = val.as_str(&key)?;
                    self.profile = PolicyProfile::parse(&s).ok_or_else(|| {
                        WpError::new(
                            ErrorCode::InvalidRequest,
                            format!("unknown policy profile '{s}'"),
                        )
                    })?;
                }
                ("safety", "allow_silent_rebind_on_destructive") => {
                    self.safety.allow_silent_rebind_on_destructive = val.as_bool(&key)?;
                }
                ("safety", "require_post_verify") => {
                    self.safety.require_post_verify = val.as_bool(&key)?;
                }
                ("safety", "redact_passwords") => {
                    self.safety.redact_passwords = val.as_bool(&key)?;
                }
                ("safety", "require_consent_on_destructive") => {
                    self.safety.require_consent_on_destructive = val.as_bool(&key)?;
                }
                ("safety", "allow_pointer_fallback_default") => {
                    self.safety.allow_pointer_fallback_default = val.as_bool(&key)?;
                }
                ("safety", "consent_mode") => {
                    let s = val.as_str(&key)?;
                    self.safety.consent_mode = ConsentMode::parse(&s).ok_or_else(|| {
                        WpError::new(
                            ErrorCode::InvalidRequest,
                            format!("unknown consent_mode '{s}'"),
                        )
                    })?;
                }
                ("safety", "consent_challenge_ttl_ms") => {
                    self.safety.consent_challenge_ttl_ms = val.as_u64(&key)?;
                }
                ("safety", "allow_session_consent_rules") => {
                    self.safety.allow_session_consent_rules = val.as_bool(&key)?;
                }
                ("takeover", "raw_input_window_ms") => {
                    self.takeover.raw_input_window_ms = val.as_u64(&key)?;
                }
                ("takeover", "raw_input_threshold_units") => {
                    self.takeover.raw_input_threshold_units = val.as_i64(&key)?;
                }
                ("takeover", "kill_switch") => {
                    self.takeover.kill_switch = val.as_str(&key)?;
                }
                ("destructive_keywords", "labels") => {
                    self.destructive_keywords = val.as_str_array(&key)?;
                }
                ("pii_deny_apps", "process_names") => {
                    self.pii_deny_apps = val.as_str_array(&key)?;
                }
                ("risk_blocked", "process_names") => {
                    self.risk_blocked.process_names = val.as_str_array(&key)?;
                }
                ("risk_blocked", "title_keywords") => {
                    self.risk_blocked.title_keywords = val.as_str_array(&key)?;
                }
                ("channels", "require_consent_on_mutating") => {
                    self.channels.require_consent_on_mutating = val.as_bool(&key)?;
                }
                ("channels.sys", "allowed_read_roots") => {
                    self.channels.sys.allowed_read_roots = val.as_str_array(&key)?;
                }
                ("channels.sys", "allowed_write_roots") => {
                    self.channels.sys.allowed_write_roots = val.as_str_array(&key)?;
                }
                ("channels.sys", "denied_path_patterns") => {
                    self.channels.sys.denied_path_patterns = val.as_str_array(&key)?;
                }
                ("channels.sys", "allow_clipboard_read") => {
                    self.channels.sys.allow_clipboard_read = val.as_bool(&key)?;
                }
                ("channels.office", "enabled") => {
                    self.channels.office.enabled = val.as_bool(&key)?;
                }
                ("channels.browser_ext", "enabled") => {
                    self.channels.browser_ext.enabled = val.as_bool(&key)?;
                }
                ("channels.browser_ext", "pipe_name") => {
                    self.channels.browser_ext.pipe_name = val.as_str(&key)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Load `budget.default.toml` and `policy.standard.toml` from `dir` (falling back
    /// to compiled defaults for any missing file, while failing on malformed TOML).
    pub fn load_from_dir(dir: &Path) -> Result<Self, WpError> {
        let mut cfg = Self::default();
        let budget_path = dir.join("budget.default.toml");
        if budget_path.exists() {
            let text = std::fs::read_to_string(&budget_path).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("failed to read {}: {e}", budget_path.display()),
                )
            })?;
            cfg.parse_budget_toml(&text)?;
        }
        let policy_path = dir.join("policy.standard.toml");
        if policy_path.exists() {
            let text = std::fs::read_to_string(&policy_path).map_err(|e| {
                WpError::new(
                    ErrorCode::InternalError,
                    format!("failed to read {}: {e}", policy_path.display()),
                )
            })?;
            cfg.parse_policy_toml(&text)?;
        }
        Ok(cfg)
    }

    /// Search `./config/`, `<exe_dir>/config/`, `../config/`, and `../../config/`,
    /// falling back cleanly to compiled defaults if absent.
    pub fn load_default() -> Self {
        let mut candidates: Vec<PathBuf> =
            vec![PathBuf::from("config"), PathBuf::from("../config")];
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                candidates.push(exe_dir.join("config"));
                candidates.push(exe_dir.join("../config"));
                candidates.push(exe_dir.join("../../config"));
            }
        }
        for dir in candidates {
            if dir.join("budget.default.toml").exists() || dir.join("policy.standard.toml").exists()
            {
                if let Ok(cfg) = Self::load_from_dir(&dir) {
                    return cfg;
                }
            }
        }
        Self::default()
    }
}
