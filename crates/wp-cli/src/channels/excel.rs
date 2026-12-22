//! `ch-com`: Microsoft Excel COM adapter running on a dedicated `STA` thread
//! (`COINIT_APARTMENTTHREADED`) with explicit `RPC_E_CALL_REJECTED` (`0x80010001`)
//! detection mapped to `ErrorCode::ExcelEditMode`.

use serde_json::json;
use std::ffi::c_void;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::{w, Interface, BSTR, GUID, HRESULT, PCWSTR, VARIANT};
use windows::Win32::System::Com::{
    CLSIDFromProgID, CoInitializeEx, CoUninitialize, IDispatch, COINIT_APARTMENTTHREADED,
    DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPATCH_PROPERTYPUT, DISPPARAMS,
    EXCEPINFO, SAFEARRAY, SAFEARRAYBOUND,
};
use windows::Win32::System::Ole::{
    GetActiveObject, SafeArrayCreate, SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound,
    SafeArrayGetUBound, SafeArrayPutElement, DISPID_PROPERTYPUT,
};
use windows::Win32::System::Variant::{
    VT_ARRAY, VT_BOOL, VT_BSTR, VT_EMPTY, VT_I2, VT_I4, VT_NULL, VT_R4, VT_R8, VT_UI4, VT_VARIANT,
};
use wp_core::error::{ErrorCode, WpError};
use wp_core::pack::truncate_utf8;
use wp_core::protocol::{ChannelKind, ChannelResponse, ExcelOp};
use wp_core::redact::{scrub_secrets, strip_invisible_chars};

const VT_ERROR_CODE: u16 = 10;

pub const RPC_E_CALL_REJECTED_HRESULT: i32 = 0x8001_0001_u32 as i32;
pub const VBA_E_IGNORE_HRESULT: i32 = 0x800A_03EC_u32 as i32;
pub const DISP_E_EXCEPTION_HRESULT: i32 = 0x8002_0009_u32 as i32;
const LOCALE_USER_DEFAULT: u32 = 0x0400;

struct StaComGuard;

impl Drop for StaComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// Returns true if `hr` indicates Excel is in cell edit mode or blocked by a modal dialog.
pub fn is_excel_edit_mode_hr(hr: HRESULT) -> bool {
    hr.0 == RPC_E_CALL_REJECTED_HRESULT || hr.0 == VBA_E_IGNORE_HRESULT
}

/// Classify a COM `HRESULT` (and optional `EXCEPINFO.scode`) into a `WpError`.
pub fn classify_excel_com_error(context: &str, hr: HRESULT, excep_scode: Option<i32>) -> WpError {
    if is_excel_edit_mode_hr(hr)
        || excep_scode
            .map(|sc| is_excel_edit_mode_hr(HRESULT(sc)))
            .unwrap_or(false)
    {
        return WpError::new(
            ErrorCode::ExcelEditMode,
            format!(
                "{context}: Excel rejected COM call (0x80010001 / edit mode or modal dialog active); finish cell edit before retrying"
            ),
        );
    }
    WpError::new(
        ErrorCode::ExcelUnavailable,
        format!(
            "{context}: Excel COM call failed (hr=0x{:08X})",
            hr.0 as u32
        ),
    )
}

/// Dedicated single-thread COM `STA` worker hosting `Excel.Application` late-binding.
pub struct ExcelStaClient {
    tx: mpsc::Sender<(
        ExcelOp,
        Option<String>,
        mpsc::Sender<Result<ChannelResponse, WpError>>,
    )>,
}

impl Default for ExcelStaClient {
    fn default() -> Self {
        Self::new()
    }
}

impl ExcelStaClient {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<(
            ExcelOp,
            Option<String>,
            mpsc::Sender<Result<ChannelResponse, WpError>>,
        )>();
        std::thread::Builder::new()
            .name("wp-excel-sta".into())
            .spawn(move || {
                let _com = unsafe {
                    let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                    if hr.is_err() {
                        eprintln!("[wp-excel-sta] CoInitializeEx(STA) failed: {hr:?}");
                        None
                    } else {
                        Some(StaComGuard)
                    }
                };
                while let Ok((op, excel_guard, reply_tx)) = rx.recv() {
                    let res = execute_excel_on_sta(op, excel_guard);
                    let _ = reply_tx.send(res);
                }
            })
            .expect("spawn wp-excel-sta thread");

        Self { tx }
    }

    pub fn execute(
        &self,
        op: ExcelOp,
        excel_guard: Option<String>,
        timeout: Duration,
    ) -> Result<ChannelResponse, WpError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx.send((op, excel_guard, reply_tx)).map_err(|_| {
            WpError::new(
                ErrorCode::ExcelUnavailable,
                "Excel STA thread channel closed",
            )
        })?;
        match reply_rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(WpError::new(
                ErrorCode::WorkerTimeout,
                format!("Excel STA call timed out after {}ms", timeout.as_millis()),
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(WpError::new(
                ErrorCode::ExcelUnavailable,
                "Excel STA thread terminated before replying",
            )),
        }
    }
}

fn attach_active_excel() -> Result<IDispatch, WpError> {
    unsafe {
        let clsid = CLSIDFromProgID(w!("Excel.Application")).map_err(|e| {
            WpError::new(
                ErrorCode::ExcelUnavailable,
                format!("Excel.Application ProgID not registered: {e:?}"),
            )
        })?;
        let mut unk = None;
        GetActiveObject(&clsid, None, &mut unk).map_err(|e| {
            WpError::new(
                ErrorCode::ExcelUnavailable,
                format!("no active Microsoft Excel instance found: {e:?}"),
            )
        })?;
        let unk = unk.ok_or_else(|| {
            WpError::new(
                ErrorCode::ExcelUnavailable,
                "GetActiveObject returned null Excel instance",
            )
        })?;
        unk.cast::<IDispatch>().map_err(|e| {
            WpError::new(
                ErrorCode::ExcelUnavailable,
                format!("Excel instance missing IDispatch: {e:?}"),
            )
        })
    }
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
    .map_err(|e| classify_excel_com_error(&format!("GetIDsOfNames({name})"), e.code(), None))?;
    Ok(dispid)
}

unsafe fn invoke_dispatch(
    disp: &IDispatch,
    name: &str,
    flags: DISPATCH_FLAGS,
    args_forward: &[VARIANT],
) -> Result<VARIANT, WpError> {
    let dispid = get_dispid(disp, name)?;
    // IDispatch expects arguments in reverse order.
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
        return Err(classify_excel_com_error(
            &format!("Invoke({name})"),
            hr,
            scode,
        ));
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
    if var.is_empty() {
        return Err(WpError::new(
            ErrorCode::ExcelUnavailable,
            format!("Excel property '{prop}' returned empty/null"),
        ));
    }
    IDispatch::try_from(&var).map_err(|_| {
        WpError::new(
            ErrorCode::ExcelUnavailable,
            format!("Excel property '{prop}' did not return a COM object"),
        )
    })
}

unsafe fn disp_get_var(disp: &IDispatch, prop: &str) -> Result<VARIANT, WpError> {
    invoke_dispatch(disp, prop, DISPATCH_PROPERTYGET, &[])
}

unsafe fn disp_put_var(disp: &IDispatch, prop: &str, value: VARIANT) -> Result<(), WpError> {
    let _ = invoke_dispatch(disp, prop, DISPATCH_PROPERTYPUT, &[value])?;
    Ok(())
}

fn variant_scalar_to_string(var: &VARIANT) -> String {
    unsafe {
        let vt = var.as_raw().Anonymous.Anonymous.vt;
        if vt == VT_EMPTY.0 || vt == VT_NULL.0 {
            return String::new();
        }
        if vt == VT_BSTR.0 {
            if let Ok(b) = BSTR::try_from(var) {
                return scrub_secrets(&strip_invisible_chars(&b.to_string()));
            }
        }
        if vt == VT_BOOL.0 {
            if let Ok(b) = bool::try_from(var) {
                return if b { "TRUE".into() } else { "FALSE".into() };
            }
        }
        if vt == VT_I2.0 || vt == VT_I4.0 || vt == VT_UI4.0 {
            if let Ok(n) = i64::try_from(var) {
                return n.to_string();
            }
        }
        if vt == VT_R4.0 || vt == VT_R8.0 {
            if let Ok(f) = f64::try_from(var) {
                if (f - f.trunc()).abs() < 1e-12 {
                    return format!("{}", f as i64);
                }
                return format!("{f}");
            }
        }
        if let Ok(b) = BSTR::try_from(var) {
            return scrub_secrets(&strip_invisible_chars(&b.to_string()));
        }
        if let Ok(f) = f64::try_from(var) {
            return format!("{f}");
        }
        if let Ok(n) = i64::try_from(var) {
            return n.to_string();
        }
        String::new()
    }
}

unsafe fn variant_to_2d_rows(var: &VARIANT) -> Result<Vec<Vec<String>>, WpError> {
    let raw = var.as_raw();
    let vt = raw.Anonymous.Anonymous.vt;
    if (vt & VT_ARRAY.0) == 0 {
        return Ok(vec![vec![variant_scalar_to_string(var)]]);
    }
    let psa = raw.Anonymous.Anonymous.Anonymous.parray as *const SAFEARRAY;
    if psa.is_null() {
        return Ok(Vec::new());
    }
    let dims = SafeArrayGetDim(psa);
    if dims != 2 {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("expected 2D SAFEARRAY from Excel range, got {dims}D"),
        ));
    }
    let r_lb = SafeArrayGetLBound(psa, 1).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("SafeArrayGetLBound(1): {e:?}"),
        )
    })?;
    let r_ub = SafeArrayGetUBound(psa, 1).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("SafeArrayGetUBound(1): {e:?}"),
        )
    })?;
    let c_lb = SafeArrayGetLBound(psa, 2).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("SafeArrayGetLBound(2): {e:?}"),
        )
    })?;
    let c_ub = SafeArrayGetUBound(psa, 2).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("SafeArrayGetUBound(2): {e:?}"),
        )
    })?;

    let mut rows = Vec::with_capacity((r_ub - r_lb + 1).max(0) as usize);
    for r in r_lb..=r_ub {
        let mut row = Vec::with_capacity((c_ub - c_lb + 1).max(0) as usize);
        for c in c_lb..=c_ub {
            let mut idx = [r, c];
            let mut cell = VARIANT::default();
            SafeArrayGetElement(psa, idx.as_mut_ptr(), &mut cell as *mut _ as *mut c_void)
                .map_err(|e| {
                    WpError::new(
                        ErrorCode::InternalError,
                        format!("SafeArrayGetElement: {e:?}"),
                    )
                })?;
            row.push(variant_scalar_to_string(&cell));
        }
        rows.push(row);
    }
    Ok(rows)
}

unsafe fn vec_2d_to_variant(values: &[Vec<String>]) -> Result<VARIANT, WpError> {
    let row_count = values.len();
    let col_count = values.iter().map(|r| r.len()).max().unwrap_or(0);
    if row_count == 0 || col_count == 0 {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            "write_range requires non-empty 2D values",
        ));
    }

    let bounds = [
        SAFEARRAYBOUND {
            cElements: row_count as u32,
            lLbound: 1,
        },
        SAFEARRAYBOUND {
            cElements: col_count as u32,
            lLbound: 1,
        },
    ];
    let psa = SafeArrayCreate(VT_VARIANT, 2, bounds.as_ptr());
    if psa.is_null() {
        return Err(WpError::new(
            ErrorCode::InternalError,
            "SafeArrayCreate failed for Excel WriteRange",
        ));
    }

    for (ri, row) in values.iter().enumerate() {
        for ci in 0..col_count {
            let text = row.get(ci).map(|s| s.as_str()).unwrap_or("");
            let cell_var = VARIANT::from(BSTR::from(text));
            let mut idx = [(ri + 1) as i32, (ci + 1) as i32];
            if let Err(e) = SafeArrayPutElement(
                psa,
                idx.as_mut_ptr(),
                &cell_var as *const _ as *const c_void,
            ) {
                let _ = windows::Win32::System::Ole::SafeArrayDestroy(psa);
                return Err(WpError::new(
                    ErrorCode::InternalError,
                    format!("SafeArrayPutElement failed: {e:?}"),
                ));
            }
        }
    }

    let mut raw: windows::core::imp::VARIANT = std::mem::zeroed();
    raw.Anonymous.Anonymous.vt = VT_ARRAY.0 | VT_VARIANT.0;
    raw.Anonymous.Anonymous.Anonymous.parray = psa as *mut _;
    Ok(VARIANT::from_raw(raw))
}

fn variant_scalar_to_typed_json(var: &VARIANT) -> (&'static str, serde_json::Value) {
    unsafe {
        let vt = var.as_raw().Anonymous.Anonymous.vt;
        if vt == VT_EMPTY.0 || vt == VT_NULL.0 {
            return ("empty", json!(null));
        }
        if vt == VT_ERROR_CODE {
            return ("error", json!(variant_scalar_to_string(var)));
        }
        if vt == VT_BOOL.0 {
            if let Ok(b) = bool::try_from(var) {
                return ("boolean", json!(b));
            }
        }
        if vt == VT_I2.0 || vt == VT_I4.0 || vt == VT_UI4.0 {
            if let Ok(n) = i64::try_from(var) {
                return ("number", json!(n));
            }
        }
        if vt == VT_R4.0 || vt == VT_R8.0 {
            if let Ok(f) = f64::try_from(var) {
                if !f.is_finite() {
                    return ("error", json!(format!("{f}")));
                }
                if (f - f.trunc()).abs() < 1e-12 && f.abs() < 9_007_199_254_740_992.0 {
                    return ("number", json!(f as i64));
                }
                return ("number", json!(f));
            }
        }
        if vt == VT_BSTR.0 {
            if let Ok(b) = BSTR::try_from(var) {
                return (
                    "string",
                    json!(scrub_secrets(&strip_invisible_chars(&b.to_string()))),
                );
            }
        }
        if let Ok(b) = BSTR::try_from(var) {
            return (
                "string",
                json!(scrub_secrets(&strip_invisible_chars(&b.to_string()))),
            );
        }
        if let Ok(f) = f64::try_from(var) {
            if f.is_finite() {
                return ("number", json!(f));
            }
        }
        if let Ok(n) = i64::try_from(var) {
            return ("number", json!(n));
        }
        ("other", json!(null))
    }
}

unsafe fn variant_to_2d_typed_cells(
    var: &VARIANT,
    formulas: Option<&[Vec<String>]>,
) -> Result<(Vec<Vec<String>>, Vec<Vec<serde_json::Value>>), WpError> {
    let make_cell_json = |cell: &VARIANT, ri: usize, ci: usize| -> serde_json::Value {
        let (kind, val) = variant_scalar_to_typed_json(cell);
        let formula = formulas
            .and_then(|rows| rows.get(ri))
            .and_then(|row| row.get(ci))
            .filter(|f| f.starts_with('='))
            .cloned();
        match formula {
            Some(f) => json!({ "value": val, "type": kind, "formula": f }),
            None => json!({ "value": val, "type": kind }),
        }
    };

    let raw = var.as_raw();
    let vt = raw.Anonymous.Anonymous.vt;
    if (vt & VT_ARRAY.0) == 0 {
        return Ok((
            vec![vec![variant_scalar_to_string(var)]],
            vec![vec![make_cell_json(var, 0, 0)]],
        ));
    }
    let psa = raw.Anonymous.Anonymous.Anonymous.parray as *const SAFEARRAY;
    if psa.is_null() {
        return Ok((Vec::new(), Vec::new()));
    }
    let dims = SafeArrayGetDim(psa);
    if dims != 2 {
        return Err(WpError::new(
            ErrorCode::InvalidRequest,
            format!("expected 2D SAFEARRAY from Excel range, got {dims}D"),
        ));
    }
    let r_lb = SafeArrayGetLBound(psa, 1).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("SafeArrayGetLBound(1): {e:?}"),
        )
    })?;
    let r_ub = SafeArrayGetUBound(psa, 1).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("SafeArrayGetUBound(1): {e:?}"),
        )
    })?;
    let c_lb = SafeArrayGetLBound(psa, 2).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("SafeArrayGetLBound(2): {e:?}"),
        )
    })?;
    let c_ub = SafeArrayGetUBound(psa, 2).map_err(|e| {
        WpError::new(
            ErrorCode::InternalError,
            format!("SafeArrayGetUBound(2): {e:?}"),
        )
    })?;

    let cap = (r_ub - r_lb + 1).max(0) as usize;
    let mut rows = Vec::with_capacity(cap);
    let mut typed_rows = Vec::with_capacity(cap);
    for (ri, r) in (r_lb..=r_ub).enumerate() {
        let ccap = (c_ub - c_lb + 1).max(0) as usize;
        let mut row = Vec::with_capacity(ccap);
        let mut trow = Vec::with_capacity(ccap);
        for (ci, c) in (c_lb..=c_ub).enumerate() {
            let mut idx = [r, c];
            let mut cell = VARIANT::default();
            SafeArrayGetElement(psa, idx.as_mut_ptr(), &mut cell as *mut _ as *mut c_void)
                .map_err(|e| {
                    WpError::new(
                        ErrorCode::InternalError,
                        format!("SafeArrayGetElement: {e:?}"),
                    )
                })?;
            row.push(variant_scalar_to_string(&cell));
            trow.push(make_cell_json(&cell, ri, ci));
        }
        rows.push(row);
        typed_rows.push(trow);
    }
    Ok((rows, typed_rows))
}

unsafe fn query_excel_pid(app: &IDispatch) -> Option<u32> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let hwnd_var = disp_get_var(app, "Hwnd").ok()?;
    let hwnd_raw = i64::try_from(&hwnd_var).ok()?;
    let mut pid = 0u32;
    GetWindowThreadProcessId(HWND(hwnd_raw as usize as *mut c_void), Some(&mut pid));
    (pid != 0).then_some(pid)
}

fn workbook_matches(expected: &str, full_name: &str, name: &str, allow_basename: bool) -> bool {
    let exp = expected.trim();
    if exp.is_empty() {
        return true;
    }
    if !allow_basename {
        if !wp_core::policy::PolicyEngine::is_explicit_full_workbook_path(exp) {
            return false;
        }
        return !full_name.trim().is_empty()
            && wp_core::journal::same_path(
                std::path::Path::new(exp),
                std::path::Path::new(full_name),
            );
    }
    if exp.contains('\\') || exp.contains('/') || exp.contains(':') {
        return !full_name.trim().is_empty()
            && wp_core::journal::same_path(
                std::path::Path::new(exp),
                std::path::Path::new(full_name),
            );
    }
    name.eq_ignore_ascii_case(exp)
        || std::path::Path::new(full_name)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|b| b.eq_ignore_ascii_case(exp))
            .unwrap_or(false)
}

unsafe fn resolve_worksheet(
    app: &IDispatch,
    sheet: Option<&str>,
    expected_workbook: Option<&str>,
    allow_basename: bool,
    excel_guard: Option<&str>,
) -> Result<(IDispatch, String, String, bool), WpError> {
    let wb = disp_get_obj(app, "ActiveWorkbook", &[]).map_err(|e| {
        if e.code == ErrorCode::ExcelEditMode {
            e
        } else {
            WpError::new(
                ErrorCode::ExcelUnavailable,
                format!("Excel has no ActiveWorkbook: {}", e.message),
            )
        }
    })?;
    let wb_name = disp_get_var(&wb, "Name")
        .map(|v| variant_scalar_to_string(&v))
        .unwrap_or_default();
    let wb_full_path = disp_get_var(&wb, "FullName")
        .map(|v| variant_scalar_to_string(&v))
        .unwrap_or_else(|_| wb_name.clone());
    let wb_read_only = disp_get_var(&wb, "ReadOnly")
        .ok()
        .and_then(|v| bool::try_from(&v).ok())
        .unwrap_or(false);

    if let Some(exp) = expected_workbook.map(str::trim).filter(|s| !s.is_empty()) {
        if !allow_basename && !wp_core::policy::PolicyEngine::is_explicit_full_workbook_path(exp) {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "excel write requires an explicit absolute 'workbook' path (got '{exp}', refusing basename/relative match)"
                ),
            ));
        }
        if !workbook_matches(exp, &wb_full_path, &wb_name, allow_basename) {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "active workbook mismatch: expected '{exp}', got '{wb_full_path}' (name='{wb_name}')"
                ),
            ));
        }
    }

    if let Some(guard_path) = excel_guard.map(str::trim).filter(|s| !s.is_empty()) {
        let guard_ok = !wb_full_path.trim().is_empty()
            && wp_core::journal::same_path(
                std::path::Path::new(guard_path),
                std::path::Path::new(&wb_full_path),
            );
        if !guard_ok {
            return Err(WpError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "active workbook changed after policy verification (TOCTOU guard): expected canonical '{guard_path}', got '{wb_full_path}'"
                ),
            ));
        }
    }

    let ws = match sheet {
        Some(name) if !name.trim().is_empty() => {
            let sheets = disp_get_obj(&wb, "Worksheets", &[])?;
            let arg = VARIANT::from(BSTR::from(name));
            disp_get_obj(&sheets, "Item", &[arg]).map_err(|e| {
                if e.code == ErrorCode::ExcelEditMode {
                    e
                } else {
                    WpError::new(
                        ErrorCode::InvalidRequest,
                        format!("worksheet '{name}' not found: {}", e.message),
                    )
                }
            })?
        }
        _ => disp_get_obj(app, "ActiveSheet", &[])?,
    };
    Ok((ws, wb_name, wb_full_path, wb_read_only))
}

fn execute_excel_on_sta(
    op: ExcelOp,
    excel_guard: Option<String>,
) -> Result<ChannelResponse, WpError> {
    let t0 = Instant::now();
    let app = attach_active_excel()?;

    unsafe {
        match op {
            ExcelOp::GetWorkbookStatus => {
                let wb = disp_get_obj(&app, "ActiveWorkbook", &[])?;
                let wb_name = variant_scalar_to_string(&disp_get_var(&wb, "Name")?);
                let wb_full_path = disp_get_var(&wb, "FullName")
                    .map(|v| variant_scalar_to_string(&v))
                    .unwrap_or_else(|_| wb_name.clone());
                let read_only = disp_get_var(&wb, "ReadOnly")
                    .ok()
                    .and_then(|v| bool::try_from(&v).ok())
                    .unwrap_or(false);
                let excel_pid = query_excel_pid(&app);
                let saved = bool::try_from(&disp_get_var(&wb, "Saved")?).unwrap_or(false);
                let ws = disp_get_obj(&app, "ActiveSheet", &[])?;
                let sheet_name = variant_scalar_to_string(&disp_get_var(&ws, "Name")?);
                let selection_addr = disp_get_obj(&app, "Selection", &[])
                    .and_then(|sel| disp_get_var(&sel, "Address"))
                    .map(|v| variant_scalar_to_string(&v))
                    .unwrap_or_default();

                Ok(ChannelResponse {
                    channel: ChannelKind::ExcelCom,
                    ok: true,
                    summary: format!(
                        "workbook=\"{}\" sheet=\"{}\" selection={} saved={} read_only={}",
                        wb_name, sheet_name, selection_addr, saved, read_only
                    ),
                    data: json!({
                        "workbook": wb_name,
                        "full_path": wb_full_path,
                        "read_only": read_only,
                        "excel_pid": excel_pid,
                        "active_sheet": sheet_name,
                        "selection": selection_addr,
                        "saved": saved,
                    }),
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                })
            }
            ExcelOp::ReadRange {
                workbook,
                sheet,
                range,
            } => {
                if range.trim().is_empty() {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        "excel read_range requires a non-empty 'range'",
                    ));
                }
                let (ws, wb_name, wb_full_path, _) =
                    resolve_worksheet(&app, sheet.as_deref(), workbook.as_deref(), true, None)?;
                let sheet_name = variant_scalar_to_string(&disp_get_var(&ws, "Name")?);
                let range_arg = VARIANT::from(BSTR::from(range.as_str()));
                let rng = disp_get_obj(&ws, "Range", &[range_arg])?;
                let val_var = disp_get_var(&rng, "Value2")?;
                let formulas = disp_get_var(&rng, "Formula")
                    .ok()
                    .and_then(|fv| variant_to_2d_rows(&fv).ok());
                let (rows, cells) = variant_to_2d_typed_cells(&val_var, formulas.as_deref())?;

                let row_count = rows.len();
                let col_count = rows.first().map(|r| r.len()).unwrap_or(0);
                let preview_lines: Vec<String> =
                    rows.iter().take(25).map(|r| r.join("\t")).collect();
                let summary_raw = format!(
                    "sheet=\"{}\" range={} rows={} cols={}\n{}",
                    sheet_name,
                    range,
                    row_count,
                    col_count,
                    preview_lines.join("\n")
                );
                let summary = truncate_utf8(&summary_raw, 4096).to_string();

                Ok(ChannelResponse {
                    channel: ChannelKind::ExcelCom,
                    ok: true,
                    summary,
                    data: json!({
                        "workbook": wb_name,
                        "workbook_full_path": wb_full_path,
                        "sheet": sheet_name,
                        "range": range,
                        "rows_count": row_count,
                        "cols_count": col_count,
                        "values": rows,
                        "cells": cells,
                    }),
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                })
            }
            ExcelOp::WriteCell {
                workbook,
                sheet,
                cell,
                value,
            } => {
                if cell.trim().is_empty() {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        "excel write_cell requires a non-empty 'cell'",
                    ));
                }
                let (ws, wb_name, wb_full_path, wb_read_only) = resolve_worksheet(
                    &app,
                    sheet.as_deref(),
                    workbook.as_deref(),
                    false,
                    excel_guard.as_deref(),
                )?;
                if wb_read_only {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!(
                            "target workbook '{wb_full_path}' is read-only; refusing write_cell"
                        ),
                    ));
                }
                let sheet_name = variant_scalar_to_string(&disp_get_var(&ws, "Name")?);
                let cell_arg = VARIANT::from(BSTR::from(cell.as_str()));
                let rng = disp_get_obj(&ws, "Range", &[cell_arg])?;
                disp_put_var(&rng, "Value2", VARIANT::from(BSTR::from(value.as_str())))?;
                let readback = variant_scalar_to_string(&disp_get_var(&rng, "Value2")?);

                Ok(ChannelResponse {
                    channel: ChannelKind::ExcelCom,
                    ok: true,
                    summary: format!(
                        "wrote sheet=\"{}\" cell={} readback=\"{}\"",
                        sheet_name, cell, readback
                    ),
                    data: json!({
                        "workbook": wb_name,
                        "workbook_full_path": wb_full_path,
                        "sheet": sheet_name,
                        "cell": cell,
                        "readback": readback,
                    }),
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                })
            }
            ExcelOp::WriteRange {
                workbook,
                sheet,
                range,
                values,
            } => {
                if range.trim().is_empty() {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        "excel write_range requires a non-empty 'range'",
                    ));
                }
                let (ws, wb_name, wb_full_path, wb_read_only) = resolve_worksheet(
                    &app,
                    sheet.as_deref(),
                    workbook.as_deref(),
                    false,
                    excel_guard.as_deref(),
                )?;
                if wb_read_only {
                    return Err(WpError::new(
                        ErrorCode::InvalidRequest,
                        format!(
                            "target workbook '{wb_full_path}' is read-only; refusing write_range"
                        ),
                    ));
                }
                let sheet_name = variant_scalar_to_string(&disp_get_var(&ws, "Name")?);
                let arr_var = vec_2d_to_variant(&values)?;
                let range_arg = VARIANT::from(BSTR::from(range.as_str()));
                let rng = disp_get_obj(&ws, "Range", &[range_arg])?;
                disp_put_var(&rng, "Value2", arr_var)?;

                let rows = values.len();
                let cols = values.iter().map(|r| r.len()).max().unwrap_or(0);
                Ok(ChannelResponse {
                    channel: ChannelKind::ExcelCom,
                    ok: true,
                    summary: format!(
                        "wrote range {} ({}x{}) on sheet=\"{}\"",
                        range, rows, cols, sheet_name
                    ),
                    data: json!({
                        "workbook": wb_name,
                        "workbook_full_path": wb_full_path,
                        "sheet": sheet_name,
                        "range": range,
                        "rows_written": rows,
                        "cols_written": cols,
                    }),
                    elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excel_rpc_e_call_rejected_maps_to_excel_edit_mode() {
        let err =
            classify_excel_com_error("Invoke(Value2)", HRESULT(RPC_E_CALL_REJECTED_HRESULT), None);
        assert_eq!(err.code, ErrorCode::ExcelEditMode);

        let err2 = classify_excel_com_error(
            "Invoke(Range)",
            HRESULT(DISP_E_EXCEPTION_HRESULT),
            Some(RPC_E_CALL_REJECTED_HRESULT),
        );
        assert_eq!(err2.code, ErrorCode::ExcelEditMode);

        let err3 = classify_excel_com_error("Invoke(Range)", HRESULT(VBA_E_IGNORE_HRESULT), None);
        assert_eq!(err3.code, ErrorCode::ExcelEditMode);

        let unavail =
            classify_excel_com_error("GetActiveObject", HRESULT(0x8004_01E3_u32 as i32), None);
        assert_eq!(unavail.code, ErrorCode::ExcelUnavailable);
    }

    #[test]
    fn workbook_matching_and_typed_scalar_conversion() {
        // Read-only matching permits basename convenience.
        assert!(workbook_matches(
            "report.xlsx",
            r"C:\Temp\report.xlsx",
            "report.xlsx",
            true
        ));
        // Write matching (allow_basename = false) rejects basenames, relative, drive-relative, and wrong dirs.
        assert!(!workbook_matches(
            "same.xlsx",
            r"C:\dirA\same.xlsx",
            "same.xlsx",
            false
        ));
        assert!(!workbook_matches(
            r".\same.xlsx",
            r"C:\dirA\same.xlsx",
            "same.xlsx",
            false
        ));
        assert!(!workbook_matches(
            r"dirA\same.xlsx",
            r"C:\dirA\same.xlsx",
            "same.xlsx",
            false
        ));
        assert!(!workbook_matches(
            "C:same.xlsx",
            r"C:\dirA\same.xlsx",
            "same.xlsx",
            false
        ));
        assert!(!workbook_matches(
            r"C:\dirA\same.xlsx",
            r"C:\dirB\same.xlsx",
            "same.xlsx",
            false
        ));
        assert!(workbook_matches(
            r"C:\Temp\sub\..\REPORT.XLSX",
            r"C:\Temp\report.xlsx",
            "report.xlsx",
            false
        ));
        assert!(!workbook_matches(
            "other.xlsx",
            r"C:\Temp\report.xlsx",
            "report.xlsx",
            true
        ));

        assert_eq!(
            variant_scalar_to_typed_json(&VARIANT::default()),
            ("empty", json!(null))
        );
        assert_eq!(
            variant_scalar_to_typed_json(&VARIANT::from(42i32)),
            ("number", json!(42))
        );
        assert_eq!(
            variant_scalar_to_typed_json(&VARIANT::from(true)),
            ("boolean", json!(true))
        );
        assert_eq!(
            variant_scalar_to_typed_json(&VARIANT::from(BSTR::from("hello"))),
            ("string", json!("hello"))
        );
    }
}
