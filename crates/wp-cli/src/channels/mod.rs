//! Phase 3 multi-channel router (`ch-sys`, `ch-com` Excel STA, and `ch-cdp` Edge/Chrome).

pub mod browser_ext;
pub mod cdp;
pub mod excel;
pub mod sys;

use std::time::Duration;
use wp_core::error::WpError;
use wp_core::protocol::{
    CdpPageGuard, ChannelRequest, ChannelResponse, SysReadGuard, SysWriteGuard,
};

/// Per-worker router owning the dedicated Excel `STA` client and `CDP` Tokio runtime.
pub struct ChannelRouter {
    excel: excel::ExcelStaClient,
    cdp: cdp::CdpClient,
}

impl Default for ChannelRouter {
    fn default() -> Self {
        Self::new()
    }
}

impl ChannelRouter {
    pub fn new() -> Self {
        Self {
            excel: excel::ExcelStaClient::new(),
            cdp: cdp::CdpClient::new(),
        }
    }

    pub fn execute(
        &self,
        req: ChannelRequest,
        sys_guard: Option<SysReadGuard>,
        sys_write_guard: Option<SysWriteGuard>,
        cdp_guard: Option<CdpPageGuard>,
        excel_guard: Option<String>,
        office_guard: Option<String>,
    ) -> Result<ChannelResponse, WpError> {
        match req {
            ChannelRequest::Sys(op) => sys::execute_sys(op, sys_guard, sys_write_guard),
            ChannelRequest::Excel(op) => {
                self.excel.execute(op, excel_guard, Duration::from_secs(4))
            }
            ChannelRequest::Office(_) => {
                let _ = office_guard;
                Err(WpError::new(
                    wp_core::error::ErrorCode::ActionUnsupported,
                    "office_com adapter not initialized yet (Stage 5)",
                ))
            }
            ChannelRequest::Cdp(op) => self.cdp.execute_guarded(op, cdp_guard),
            ChannelRequest::BrowserExt(_) => Err(WpError::new(
                wp_core::error::ErrorCode::PolicyDenied,
                "browser_ext must be dispatched via daemon engine with channel policy config",
            )),
        }
    }
}
