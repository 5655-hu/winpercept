//! Stage 5 `ch-com`: Microsoft Word / PowerPoint / WPS Writer / WPS Presentation COM adapter
//! running on a dedicated `STA` thread (`COINIT_APARTMENTTHREADED`) with late-binding `IDispatch`,
//! `RPC_E_CALL_REJECTED` handling, `ReadOnly` write refusal, and strict `office_guard` canonical
//! document path binding (zero basename fallback).

use serde_json::json;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::{Interface, BSTR, GUID, HRESULT, PCWSTR, VARIANT};
use windows::Win32::System::Com::{
    CLSIDFromProgID, CoInitializeEx, CoUninitialize, IDispatch, COINIT_APARTMENTTHREADED,
    DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPPARAMS,
    EXCEPINFO,
};
use windows::Win32::System::Ole::{GetActiveObject, DISPID_PROPERTYPUT};
use wp_core::error::{ErrorCode, WpError};
use wp_core::journal::same_path;
use wp_core::pack::truncate_utf8;
use wp_core::policy::PolicyEngine;
use wp_core::protocol::{ChannelKind, ChannelResponse, OfficeAppKind, OfficeOp};
use wp_core::redact::{scrub_secrets, strip_invisible_chars};

const RPC_E_CALL_REJECTED_HRESULT: i32 = 0x8001_0001_u32 as i32;
const DISP_E_EXCEPTION_HRESULT: i32 = 0x8002_0009_u32 as i32;
const LOCALE_USER_DEFAULT: u32 = 0x0400;

struct StaComGuard;

impl Drop for StaComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OfficeDocFlavor {
    Word,
    Presentation,
}

fn prog_ids_for_app(app: OfficeAppKind) -> Vec<(&'static str, OfficeAppKind, OfficeDocFlavor)> {
    match app {
        OfficeAppKind::Word => vec![(
            "Word.Application",
            OfficeAppKind::Word,
            OfficeDocFlavor::Word,
        )],
        OfficeAppKind::PowerPoint => vec![(
            "PowerPoint.Application",
            OfficeAppKind::PowerPoint,
            OfficeDocFlavor::Presentation,
        )],
        OfficeAppKind::WpsWriter => vec![
            (
                "KWPS.Application",
                OfficeAppKind::WpsWriter,
                OfficeDocFlavor::Word,
            ),
            (
                "wps.Application",
                OfficeAppKind::WpsWriter,
                OfficeDocFlavor::Word,
            ),
        ],
        OfficeAppKind::WpsPresentation => vec![
            (
                "KWPP.Application",
                OfficeAppKind::WpsPresentation,
                OfficeDocFlavor::Presentation,
            ),
            (
                "wpp.Application",
                OfficeAppKind::WpsPresentation,
                OfficeDocFlavor::Presentation,
            ),
        ],
        OfficeAppKind::Auto => vec![
            (
                "Word.Application",
                OfficeAppKind::Word,
                OfficeDocFlavor::Word,
            ),
            (
                "KWPS.Application",
                OfficeAppKind::WpsWriter,
                OfficeDocFlavor::Word,
            ),
            (
                "PowerPoint.Application",
                OfficeAppKind::PowerPoint,
                OfficeDocFlavor::Presentation,
            ),
            (
                "KWPP.Application",
                OfficeAppKind::WpsPresentation,
                OfficeDocFlavor::Presentation,
            ),
        ],
    }
}

fn classify_office_hr(context: &str, hr: HRESULT, excep_scode: Option<i32>) -> WpError {
    if hr.0 == RPC_E_CALL_REJECTED_HRESULT || excep_scode == Some(RPC_E_CALL_REJECTED_HRESULT) {
        return WpError::new(
            ErrorCode::ExcelEditMode,
            format!("{context}: Office rejected COM call (0x80010001 / modal dialog or busy)"),
        );
    }
    WpError::new(
        ErrorCode::ExcelUnavailable,
        format!(
            "{context}: Office COM call failed (hr=0x{:08X})",
            hr.0 as u32
        ),
    )
}

pub struct OfficeStaClient {
    tx: mpsc::Sender<(
        OfficeOp,
        Option<String>,
        mpsc::Sender<Result<ChannelResponse, WpError>>,
    )>,
}

impl Default for OfficeStaClient {
    fn default() -> Self {
        Self::new()
    }
}

impl OfficeStaClient {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<(
            OfficeOp,
            Option<String>,
            mpsc::Sender<Result<ChannelResponse, WpError>>,
        )>();
        std::thread::Builder::new()
            .name("wp-office-sta".into())
            .spawn(move || {
                let _com = unsafe {
                    let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                    if hr.is_err() {
                        None
                    } else {
                        Some(StaComGuard)
                    }
                };
                while let Ok((op, office_guard, reply_tx)) = rx.recv() {
                    let res = execute_office_on_sta(op, office_guard);
                    let _ = reply_tx.send(res);
                }
            })
            .expect("spawn wp-office-sta thread");
        Self { tx }
    }

    pub fn execute(
        &self,
        op: OfficeOp,
        office_guard: Option<String>,
        timeout: Duration,
    ) -> Result<ChannelResponse, WpError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx.send((op, office_guard, reply_tx)).map_err(|_| {
            WpError::new(
                ErrorCode::ExcelUnavailable,
                "Office STA thread channel closed",
            )
        })?;
        match reply_rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(WpError::new(
                ErrorCode::WorkerTimeout,
                format!("Office STA call timed out after {}ms", timeout.as_millis()),
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(WpError::new(
                ErrorCode::ExcelUnavailable,
                "Office STA thread terminated before replying",
            )),
        }
    }
}

fn attach_active_office(
    app: OfficeAppKind,
) -> Result<(IDispatch, OfficeAppKind, OfficeDocFlavor), WpError> {
    let mut last_err = None;
    for (prog_id, kind, flavor) in prog_ids_for_app(app) {
        let wide: Vec<u16> = prog_id.encode_utf16().chain(std::iter::once(0)).collect();
        let clsid = match unsafe { CLSIDFromProgID(PCWSTR(wide.as_ptr())) } {
            Ok(c) => c,
            Err(e) => {
                last_err = Some(format!("{prog_id} not registered: {e:?}"));
                continue;
            }
        };
        let mut unk = None;
        if let Err(e) = unsafe { GetActiveObject(&clsid, None, &mut unk) } {
            last_err = Some(format!("no active {prog_id}: {e:?}"));
            continue;
        }
        if let Some(u) = unk {
            if let Ok(disp) = u.cast::<IDispatch>() {
                return Ok((disp, kind, flavor));
            }
        }
    }
    Err(WpError::new(
        ErrorCode::ExcelUnavailable,
        format!(
            "no active Office/WPS instance for app='{}' ({})",
            app.as_str(),
            last_err.unwrap_or_else(|| "none found".into())
        ),
    ))
}

unsafe fn get_dispid(disp: &IDispatch, name: &str) -> Result<i32, WpError> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let names = [PCWSTR(wide.as_ptr())];
    let mut dispid = 0i32;
    disp.GetIDsOfNames(
        &GUID::zeroed(),
        names.as_ptr(),
        1,
        LOCALE_USER_DEFAULT,
        &mut dispid,
    )
    .map_err(|e| classify_office_hr(&format!("GetIDsOfNames({name})"), e.code(), None))?;
    Ok(dispid)
}

unsafe fn invoke_dispatch(
    disp: &IDispatch,
    name: &str,
    flags: DISPATCH_FLAGS,
    args_forward: &[VARIANT],
) -> Result<VARIANT, WpError> {
    let dispid = get_dispid(disp, name)?;
    let mut args_rev: Vec<VARIANT> = args_forward.iter().rev().cloned().collect();
    let mut dispid_put = DISPID_PROPERTYPUT;
    let mut params = DISPPARAMS {
        rgvarg: if args_rev.is_empty() {
            std::ptr::null_mut()
        } else {
            args_rev.as_mut_ptr()
        },
        rgdispidNamedArgs: if (flags.0 & DISPATCH_PROPERTYPUT.0) != 0 {
            &mut dispid_put
        } else {
            std::ptr::null_mut()
        },
        cArgs: args_rev.len() as u32,
        cNamedArgs: if (flags.0 & DISPATCH_PROPERTYPUT.0) != 0 {
            1
        } else {
            0
        },
    };
    let mut result = VARIANT::default();
    let mut excep = EXCEPINFO::default();
    let mut arg_err = 0u32;
    let res = disp.Invoke(
        dispid,
        &GUID::zeroed(),
        LOCALE_USER_DEFAULT,
        flags,
        &mut params,
        if (flags.0 & DISPATCH_PROPERTYPUT.0) != 0 {
            None
        } else {
            Some(&mut result)
        },
        Some(&mut excep),
        Some(&mut arg_err),
    );
    if let Err(e) = res {
        let hr = e.code();
        let scode = if hr.0 == DISP_E_EXCEPTION_HRESULT {
            Some(excep.scode)
        } else {
            None
        };
        return Err(classify_office_hr(&format!("Invoke({name})"), hr, scode));
    }
    Ok(result)
}

unsafe fn disp_get_obj(
    disp: &IDispatch,
    prop: &str,
    args: &[VARIANT],
) -> Result<IDispatch, WpError> {
    let flags = if args.is_empty() {
        DISPATCH_PROPERTYGET
    } else {
        DISPATCH_PROPERTYGET | DISPATCH_METHOD
    };
    let var = invoke_dispatch(disp, prop, flags, args)?;
    IDispatch::try_from(&var).map_err(|_| {
        WpError::new(
            ErrorCode::ExcelUnavailable,
            format!("Office property '{prop}' did not return a COM object"),
        )
    })
}

unsafe fn disp_get_string(disp: &IDispatch, prop: &str) -> String {
    invoke_dispatch(disp, prop, DISPATCH_PROPERTYGET, &[])
        .ok()
        .and_then(|v| BSTR::try_from(&v).ok())
        .map(|b| b.to_string())
        .unwrap_or_default()
}

unsafe fn disp_get_bool(disp: &IDispatch, prop: &str) -> bool {
    invoke_dispatch(disp, prop, DISPATCH_PROPERTYGET, &[])
        .ok()
        .and_then(|v| bool::try_from(&v).ok())
        .unwrap_or(false)
}

unsafe fn disp_get_i32(disp: &IDispatch, prop: &str) -> i32 {
    invoke_dispatch(disp, prop, DISPATCH_PROPERTYGET, &[])
        .ok()
        .and_then(|v| i32::try_from(&v).ok())
        .unwrap_or(0)
}

pub fn document_path_matches(expected: &str, full_name: &str, allow_basename: bool) -> bool {
    let exp = expected.trim();
    if exp.is_empty() {
        return true;
    }
    if !allow_basename {
        if !PolicyEngine::is_explicit_full_workbook_path(exp) {
            return false;
        }
        return !full_name.trim().is_empty() && same_path(Path::new(exp), Path::new(full_name));
    }
    if exp.contains('\\') || exp.contains('/') || exp.contains(':') {
        return !full_name.trim().is_empty() && same_path(Path::new(exp), Path::new(full_name));
    }
    Path::new(full_name)
        .file_name()
        .and_then(|s| s.to_str())
        .map(|n| n.eq_ignore_ascii_case(exp))
        .unwrap_or(false)
}

unsafe fn find_open_document(
    app_disp: &IDispatch,
    flavor: OfficeDocFlavor,
    target_doc: Option<&str>,
    strict_guard: Option<&str>,
) -> Result<IDispatch, WpError> {
    let (coll_name, active_name) = match flavor {
        OfficeDocFlavor::Word => ("Documents", "ActiveDocument"),
        OfficeDocFlavor::Presentation => ("Presentations", "ActivePresentation"),
    };
    let required = strict_guard
        .or(target_doc)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let allow_basename = strict_guard.is_none();
    if let Some(exp) = required {
        if let Ok(coll) = disp_get_obj(app_disp, coll_name, &[]) {
            let count = disp_get_i32(&coll, "Count").clamp(0, 128);
            for i in 1..=count {
                if let Ok(doc) = disp_get_obj(&coll, "Item", &[VARIANT::from(i)]) {
                    let full = disp_get_string(&doc, "FullName");
                    if document_path_matches(exp, &full, allow_basename) {
                        return Ok(doc);
                    }
                }
            }
        }
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("target Office document '{exp}' is not open in active instance"),
        ));
    }
    match disp_get_obj(app_disp, active_name, &[]) {
        Ok(doc) => Ok(doc),
        Err(active_err) => {
            if let Ok(coll) = disp_get_obj(app_disp, coll_name, &[]) {
                if disp_get_i32(&coll, "Count") >= 1 {
                    if let Ok(doc) = disp_get_obj(&coll, "Item", &[VARIANT::from(1i32)]) {
                        return Ok(doc);
                    }
                }
            }
            Err(active_err)
        }
    }
}

fn execute_office_on_sta(
    op: OfficeOp,
    office_guard: Option<String>,
) -> Result<ChannelResponse, WpError> {
    let t0 = Instant::now();
    match op {
        OfficeOp::GetDocumentStatus { app } => {
            let (disp, kind, flavor) = attach_active_office(app)?;
            let doc = unsafe { find_open_document(&disp, flavor, None, None)? };
            let name = scrub_secrets(&strip_invisible_chars(&unsafe {
                disp_get_string(&doc, "Name")
            }));
            let full_path = scrub_secrets(&strip_invisible_chars(&unsafe {
                disp_get_string(&doc, "FullName")
            }));
            let read_only = unsafe { disp_get_bool(&doc, "ReadOnly") };
            Ok(ChannelResponse {
                channel: ChannelKind::OfficeCom,
                ok: true,
                summary: format!(
                    "{} active=\"{}\" read_only={read_only}",
                    kind.as_str(),
                    name
                ),
                data: json!({
                    "app": kind.as_str(),
                    "name": name,
                    "full_path": full_path,
                    "read_only": read_only,
                }),
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            })
        }
        OfficeOp::ReadDocumentText {
            app,
            document,
            slide_index,
            max_bytes,
        } => {
            let cap = max_bytes.unwrap_or(4096).clamp(256, 32_768);
            let (disp, kind, flavor) = attach_active_office(app)?;
            let doc = unsafe { find_open_document(&disp, flavor, document.as_deref(), None)? };
            let raw_text = unsafe {
                match flavor {
                    OfficeDocFlavor::Word => {
                        let range = disp_get_obj(&doc, "Content", &[])?;
                        disp_get_string(&range, "Text")
                    }
                    OfficeDocFlavor::Presentation => {
                        let slides = disp_get_obj(&doc, "Slides", &[])?;
                        let total = disp_get_i32(&slides, "Count").clamp(0, 500);
                        let indices: Vec<i32> = match slide_index {
                            Some(idx) if idx >= 1 && (idx as i32) <= total => vec![idx as i32],
                            Some(idx) => {
                                return Err(WpError::new(
                                    ErrorCode::InvalidRequest,
                                    format!("slide_index {idx} out of range (1..={total})"),
                                ));
                            }
                            None => (1..=total).collect(),
                        };
                        let mut acc = String::new();
                        for si in indices {
                            if let Ok(slide) = disp_get_obj(&slides, "Item", &[VARIANT::from(si)]) {
                                if let Ok(shapes) = disp_get_obj(&slide, "Shapes", &[]) {
                                    let sc = disp_get_i32(&shapes, "Count").clamp(0, 200);
                                    for sh_i in 1..=sc {
                                        if let Ok(sh) =
                                            disp_get_obj(&shapes, "Item", &[VARIANT::from(sh_i)])
                                        {
                                            if disp_get_bool(&sh, "HasTextFrame") {
                                                if let Ok(tf) = disp_get_obj(&sh, "TextFrame", &[])
                                                {
                                                    if let Ok(tr) =
                                                        disp_get_obj(&tf, "TextRange", &[])
                                                    {
                                                        let t = disp_get_string(&tr, "Text");
                                                        if !t.trim().is_empty() {
                                                            acc.push_str(&format!(
                                                                "[s{si}.{sh_i}] {}\n",
                                                                t.trim()
                                                            ));
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if acc.len() >= cap {
                                break;
                            }
                        }
                        acc
                    }
                }
            };
            let clean = scrub_secrets(&strip_invisible_chars(&raw_text));
            let bounded = truncate_utf8(&clean, cap).to_string();
            Ok(ChannelResponse {
                channel: ChannelKind::OfficeCom,
                ok: true,
                summary: bounded.clone(),
                data: json!({
                    "app": kind.as_str(),
                    "bytes_used": bounded.len(),
                    "truncated": clean.len() > bounded.len(),
                    "text": bounded,
                }),
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            })
        }
        OfficeOp::ReplaceText {
            app,
            document,
            find,
            replace,
            match_case,
        } => {
            if find.is_empty() {
                return Err(WpError::new(
                    ErrorCode::InvalidRequest,
                    "office replace_text requires non-empty 'find'",
                ));
            }
            let (disp, kind, flavor) = attach_active_office(app)?;
            if flavor != OfficeDocFlavor::Word {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "replace_text is only supported on Word / WPS Writer documents",
                ));
            }
            let doc = unsafe {
                find_open_document(&disp, flavor, document.as_deref(), office_guard.as_deref())?
            };
            if unsafe { disp_get_bool(&doc, "ReadOnly") } {
                return Err(WpError::new(
                    ErrorCode::PolicyDenied,
                    "office replace_text denied: target document is ReadOnly",
                ));
            }
            let replaced = unsafe {
                let content = disp_get_obj(&doc, "Content", &[])?;
                let find_obj = disp_get_obj(&content, "Find", &[])?;
                let _ = invoke_dispatch(&find_obj, "ClearFormatting", DISPATCH_METHOD, &[]);
                let res = invoke_dispatch(
                    &find_obj,
                    "Execute",
                    DISPATCH_METHOD,
                    &[
                        VARIANT::from(BSTR::from(find.as_str())),
                        VARIANT::from(match_case),
                        VARIANT::from(false),
                        VARIANT::from(false),
                        VARIANT::from(false),
                        VARIANT::from(false),
                        VARIANT::from(true),
                        VARIANT::from(1i32),
                        VARIANT::from(false),
                        VARIANT::from(BSTR::from(replace.as_str())),
                        VARIANT::from(2i32), // wdReplaceAll
                    ],
                )?;
                bool::try_from(&res).unwrap_or(false)
            };
            Ok(ChannelResponse {
                channel: ChannelKind::OfficeCom,
                ok: true,
                summary: format!(
                    "{} replace_text executed (matched={replaced})",
                    kind.as_str()
                ),
                data: json!({
                    "app": kind.as_str(),
                    "matched": replaced,
                }),
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            })
        }
        OfficeOp::SetSlideText {
            app,
            document,
            slide_index,
            shape_index,
            text,
        } => {
            if slide_index == 0 || shape_index == 0 {
                return Err(WpError::new(
                    ErrorCode::InvalidRequest,
                    "slide_index and shape_index are 1-based (>= 1)",
                ));
            }
            let (disp, kind, flavor) = attach_active_office(app)?;
            if flavor != OfficeDocFlavor::Presentation {
                return Err(WpError::new(
                    ErrorCode::ActionUnsupported,
                    "set_slide_text is only supported on PowerPoint / WPS Presentation",
                ));
            }
            let doc = unsafe {
                find_open_document(&disp, flavor, document.as_deref(), office_guard.as_deref())?
            };
            if unsafe { disp_get_bool(&doc, "ReadOnly") } {
                return Err(WpError::new(
                    ErrorCode::PolicyDenied,
                    "office set_slide_text denied: target presentation is ReadOnly",
                ));
            }
            let readback = unsafe {
                let slides = disp_get_obj(&doc, "Slides", &[])?;
                let slide = disp_get_obj(&slides, "Item", &[VARIANT::from(slide_index as i32)])?;
                let shapes = disp_get_obj(&slide, "Shapes", &[])?;
                let shape = disp_get_obj(&shapes, "Item", &[VARIANT::from(shape_index as i32)])?;
                let tf = disp_get_obj(&shape, "TextFrame", &[])?;
                let tr = disp_get_obj(&tf, "TextRange", &[])?;
                let _ = invoke_dispatch(
                    &tr,
                    "Text",
                    DISPATCH_PROPERTYPUT,
                    &[VARIANT::from(BSTR::from(text.as_str()))],
                )?;
                scrub_secrets(&strip_invisible_chars(&disp_get_string(&tr, "Text")))
            };
            Ok(ChannelResponse {
                channel: ChannelKind::OfficeCom,
                ok: true,
                summary: format!(
                    "{} set_slide_text s{slide_index}.{shape_index} ok",
                    kind.as_str()
                ),
                data: json!({
                    "app": kind.as_str(),
                    "slide_index": slide_index,
                    "shape_index": shape_index,
                    "readback": readback,
                }),
                elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn office_progid_mapping_and_strict_document_path_guard() {
        assert_eq!(prog_ids_for_app(OfficeAppKind::Word).len(), 1);
        assert_eq!(prog_ids_for_app(OfficeAppKind::Auto).len(), 4);
        assert!(document_path_matches(
            r"C:\work\spec.docx",
            r"c:\work\spec.docx",
            false
        ));
        // Basename fallback MUST be rejected under strict guard (allow_basename=false).
        assert!(!document_path_matches(
            "spec.docx",
            r"C:\work\spec.docx",
            false
        ));
        assert!(document_path_matches(
            "spec.docx",
            r"C:\work\spec.docx",
            true
        ));
        assert_eq!(
            classify_office_hr("test", HRESULT(RPC_E_CALL_REJECTED_HRESULT), None).code,
            ErrorCode::ExcelEditMode
        );
        // Wire serde matches `as_str()` ("powerpoint") and still accepts legacy alias.
        assert_eq!(
            serde_json::to_string(&OfficeAppKind::PowerPoint).unwrap(),
            "\"powerpoint\""
        );
        assert_eq!(
            serde_json::from_str::<OfficeAppKind>("\"powerpoint\"").unwrap(),
            OfficeAppKind::PowerPoint
        );
        assert_eq!(
            serde_json::from_str::<OfficeAppKind>("\"power_point\"").unwrap(),
            OfficeAppKind::PowerPoint
        );
    }
}
