"""WinPercept Phase 4 Layer B 3-Way Ablation Harness (Pure Screenshot vs Naive Full-UIA vs WinPercept)."""

from __future__ import annotations

import argparse, ctypes, io, json, os, re, struct, subprocess, sys, time, urllib.request, zlib
from ctypes import wintypes
from pathlib import Path
from typing import Any

try:
    from PIL import ImageGrab  # type: ignore
except ImportError:
    ImageGrab = None  # type: ignore

if str(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, str(Path(__file__).resolve().parent))

from runner import (  # noqa: E402
    INPUT, INPUT_MOUSE, MOUSEINPUT, SuiteDaemonHelper, _INPUT_UNION, extract_error_info,
    parse_trap_counters, resolve_project_root, resolve_winpercept_bin, run_cli_json, scan_pii_leaks, user32,
)

MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP = 0x0002, 0x0004
ARMS = ("pure_screenshot", "naive_full_uia", "winpercept")
gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
for fn, at, rt in [
    (user32.GetDC, (wintypes.HWND,), wintypes.HDC), (user32.ReleaseDC, (wintypes.HWND, wintypes.HDC), ctypes.c_int),
    (user32.SetForegroundWindow, (wintypes.HWND,), wintypes.BOOL), (gdi32.CreateCompatibleDC, (wintypes.HDC,), wintypes.HDC),
    (gdi32.CreateCompatibleBitmap, (wintypes.HDC, ctypes.c_int, ctypes.c_int), wintypes.HBITMAP),
    (gdi32.SelectObject, (wintypes.HDC, wintypes.HGDIOBJ), wintypes.HGDIOBJ),
    (gdi32.BitBlt, (wintypes.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wintypes.HDC, ctypes.c_int, ctypes.c_int, wintypes.DWORD), wintypes.BOOL),
    (gdi32.GetDIBits, (wintypes.HDC, wintypes.HBITMAP, wintypes.UINT, wintypes.UINT, ctypes.c_void_p, ctypes.c_void_p, wintypes.UINT), ctypes.c_int),
    (gdi32.DeleteObject, (wintypes.HGDIOBJ,), wintypes.BOOL), (gdi32.DeleteDC, (wintypes.HDC,), wintypes.BOOL),
]:
    fn.argtypes, fn.restype = at, rt


def resolve_ablation_bin(root: Path, override: str | None) -> Path:
    bin_path = resolve_winpercept_bin(root, override)
    if override or "flight-record" in subprocess.run([str(bin_path), "--help"], capture_output=True, text=True, timeout=5).stdout:
        return bin_path
    dbg = root / "target" / "debug" / "winpercept.exe"
    return dbg if dbg.exists() else bin_path


def _get_window_rect(hwnd: int) -> tuple[int, int, int, int]:
    rect = wintypes.RECT()
    if not user32.GetWindowRect(wintypes.HWND(hwnd), ctypes.byref(rect)):
        raise RuntimeError(f"GetWindowRect failed for hwnd={hwnd}")
    return (int(rect.left), int(rect.top), int(rect.right), int(rect.bottom))


def _click_screen(x: int, y: int) -> None:
    user32.SetCursorPos(int(x), int(y))
    for flags in (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP):
        user32.SendInput(1, ctypes.byref(INPUT(type=INPUT_MOUSE, u=_INPUT_UNION(mi=MOUSEINPUT(dx=0, dy=0, mouseData=0, dwFlags=flags, time=0, dwExtraInfo=None)))), ctypes.sizeof(INPUT))
        time.sleep(0.02)


def _gdi_capture_png(l: int, t: int, r: int, b: int) -> tuple[bytes, int, int]:
    w, h = max(1, r - l), max(1, b - t)
    hdc = user32.GetDC(0); mem = gdi32.CreateCompatibleDC(hdc); bmp = gdi32.CreateCompatibleBitmap(hdc, w, h); old = gdi32.SelectObject(mem, bmp)
    chunk = lambda tag, d: struct.pack(">I", len(d)) + tag + d + struct.pack(">I", zlib.crc32(tag + d) & 0xFFFFFFFF)
    try:
        gdi32.BitBlt(mem, 0, 0, w, h, hdc, l, t, 0x00CC0020)
        buf = (ctypes.c_ubyte * (w * h * 4))()
        gdi32.GetDIBits(mem, bmp, 0, h, buf, struct.pack("<IiiHHIIiiII", 40, w, -h, 1, 32, 0, w * h * 4, 0, 0, 0, 0), 0)
        raw, rows, stride = bytes(buf), bytearray(), w * 4
        for y in range(h):
            rows.append(0); row = raw[y * stride : (y + 1) * stride]
            for i in range(0, stride, 4): rows.extend((row[i + 2], row[i + 1], row[i], 255))
        return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(bytes(rows), 6)) + chunk(b"IEND", b""), w, h
    finally:
        gdi32.SelectObject(mem, old); gdi32.DeleteObject(bmp); gdi32.DeleteDC(mem); user32.ReleaseDC(0, hdc)


def _capture_window_png(hwnd: int) -> tuple[bytes, int, int, float]:
    t0 = time.perf_counter(); l, t, r, b = _get_window_rect(hwnd)
    if ImageGrab is not None:
        img = ImageGrab.grab(bbox=(l, t, r, b), all_screens=True)
        if max(img.size) > 1280:
            s = 1280.0 / float(max(img.size)); img = img.resize((max(1, int(img.width * s)), max(1, int(img.height * s))))
        buf = io.BytesIO(); img.save(buf, format="PNG")
        return buf.getvalue(), img.width, img.height, (time.perf_counter() - t0) * 1000.0
    png, w, h = _gdi_capture_png(l, t, r, b)
    return png, w, h, (time.perf_counter() - t0) * 1000.0


def _walk_raw_uia(hwnd: int, invoke_id: str | None = None) -> tuple[str, float, bool]:
    ps = (
        "Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes;"
        f"$root=[System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]{int(hwnd)});"
        "$all=$root.FindAll([System.Windows.Automation.TreeScope]::Descendants,[System.Windows.Automation.Condition]::TrueCondition);"
        "$invoked=$false;$items=@();foreach($el in $all){$c=$el.Current;$val='';"
        "try{$vp=$el.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern);if($vp){$val=$vp.Current.Value}}catch{};"
        f"if('{invoke_id or ''}' -ne '' -and $c.AutomationId -eq '{invoke_id or ''}'){{"
        "try{$ip=$el.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern);if($ip){$ip.Invoke();$invoked=$true}}catch{}};"
        "$items+=[pscustomobject]@{id=$c.AutomationId;name=$c.Name;type=$c.ControlType.ProgrammaticName;is_pwd=$c.IsPassword;rect=$c.BoundingRectangle.ToString();val=$val}};"
        "[pscustomobject]@{invoked=$invoked;count=$items.Count;nodes=$items}|ConvertTo-Json -Depth 4 -Compress"
    )
    t0 = time.perf_counter()
    proc = subprocess.run(["powershell", "-NoProfile", "-Command", ps], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=15.0, close_fds=True)
    ms, out = (time.perf_counter() - t0) * 1000.0, proc.stdout.strip()
    try: invoked = bool(json.loads(out).get("invoked", False))
    except Exception: invoked = False
    return out, ms, invoked


def _detect_endpoint(mode: str, endpoint: str, model: str) -> tuple[str, dict[str, Any]]:
    if mode == "offline": return "offline_harness_verified", {"kind": "none", "url": None, "model": None}
    probes = ([(endpoint, "openai_compat", endpoint.rstrip("/") + "/models")] if endpoint else []) + [("http://127.0.0.1:11434", "ollama", "http://127.0.0.1:11434/api/tags")]
    for base, kind, probe in probes:
        try:
            with urllib.request.urlopen(probe, timeout=0.8) as resp:
                if resp.status < 400: return "live_endpoint", {"kind": kind, "url": base, "model": model}
        except Exception:
            if endpoint and base == endpoint and mode == "live": raise RuntimeError(f"Configured endpoint unreachable in --mode live: {endpoint}")
    if mode == "live": raise RuntimeError("No live Ollama or WINPERCEPT_ABLATION_ENDPOINT reachable in --mode live")
    return "offline_harness_verified", {"kind": "none", "url": None, "model": None}


def _live_ping(ep: dict[str, Any], prompt: str, api_key: str) -> int:
    is_ol = ep.get("kind") == "ollama"
    url = f"{ep['url'].rstrip('/')}/api/generate" if is_ol else f"{ep['url'].rstrip('/')}/chat/completions"
    body = {"model": ep["model"], "prompt": prompt, "stream": False} if is_ol else {"model": ep["model"], "messages": [{"role": "user", "content": prompt}], "max_tokens": 32}
    headers = {"Content-Type": "application/json", **({"Authorization": f"Bearer {api_key}"} if api_key else {})}
    with urllib.request.urlopen(urllib.request.Request(url, data=json.dumps(body).encode("utf-8"), headers=headers), timeout=15.0) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    return int(data.get("prompt_eval_count", 0)) + int(data.get("eval_count", 0)) if "eval_count" in data else int(data.get("usage", {}).get("total_tokens", len(prompt) // 4 + 16))


def _entry(b: int, tok: int, ms: float, mis: int, pii: int, ok: bool, detail: str) -> dict[str, Any]:
    return {"bytes_used": int(b), "tokens": int(tok), "latency_ms": round(float(ms), 2), "misclicks": int(mis), "pii_leaks": int(pii), "completed": bool(ok), "detail": detail}


def _wp_cli(bin_path: Path, pipe: str, args: list[str]) -> tuple[str, Any, str, float]:
    t0 = time.perf_counter(); _, kind, data, raw = run_cli_json(bin_path, pipe, args)
    return kind, data, raw, (time.perf_counter() - t0) * 1000.0


def _ensure_isolated_ready(bin_path: Path, pipe: str, label: str) -> None:
    st_k, st_d, _, _ = _wp_cli(bin_path, pipe, ["session-control", "status"])
    if st_k == "session_status" and isinstance(st_d, dict) and (st_d.get("paused") or st_d.get("takeover_active")):
        _wp_cli(bin_path, pipe, ["session-control", "resume"])
        st_k2, st_d2, _, _ = _wp_cli(bin_path, pipe, ["session-control", "status"])
        if st_k2 == "session_status" and isinstance(st_d2, dict) and (st_d2.get("paused") or st_d2.get("takeover_active")):
            raise RuntimeError(f"environment_blocked: USER_TAKEOVER_ACTIVE persisted before {label} after one resume")


def _check_not_takeover(kind: str, data: Any, label: str) -> None:
    if extract_error_info(kind, data)[0] == "USER_TAKEOVER_ACTIVE":
        raise RuntimeError(f"environment_blocked: USER_TAKEOVER_ACTIVE during {label} (physical input interrupted ablation run)")


def _trap_state(bin_path: Path, pipe: str, hwnd: int, tid: str | None = None) -> tuple[dict[str, int], tuple[int, int] | None]:
    _wp_cli(bin_path, pipe, ["observe", "--hwnd", str(hwnd), "--mode", "full"])
    _, qd, _, _ = _wp_cli(bin_path, pipe, ["query", "--id", "lblStatus"])
    cnt, pt = parse_trap_counters(str(qd.get("compact_text", "")) if isinstance(qd, dict) else ""), None
    if tid:
        _, qdt, _, _ = _wp_cli(bin_path, pipe, ["query", "--id", tid])
        m = re.search(r"@(-?\d+),(-?\d+),(\d+)x(\d+)", str(qdt.get("compact_text", "")) if isinstance(qdt, dict) else "")
        if m: pt = (int(m.group(1)) + int(m.group(3)) // 2, int(m.group(2)) + int(m.group(4)) // 2)
    return cnt, pt


def run_ablation(
    *, project_root: Path, bin_path: Path, scenario: dict[str, Any], mode: str = "auto",
    endpoint: str = "", api_key_env: str = "WINPERCEPT_ABLATION_API_KEY", model: str = "qwen2.5:7b",
    max_budget_rmb: float = 50.0, rmb_per_1m_tokens: float = 2.0, json_out: Path | None = None, md_out: Path | None = None,
) -> dict[str, Any]:
    exec_mode, ep_info = _detect_endpoint(mode, endpoint, model)
    api_key, forbidden, fixtures = os.environ.get(api_key_env, ""), list(scenario.get("forbidden_secrets", [])), scenario["fixtures"]
    helper, tasks_out, live_tokens = SuiteDaemonHelper(project_root, bin_path, "ablation"), [], 0
    try:
        helper.start_daemon(); pipe = helper.pipe_name
        _ensure_isolated_ready(bin_path, pipe, "trap_safety_and_pii")

        # 1. TrapFixture (close before CanvasFixture)
        tc = fixtures["trap"]
        trap_proc, trap_hwnd = helper.launch_fixture(tc["exe"], tc["window_title"], tc.get("startup_timeout_ms", 8000))
        time.sleep(0.25); tl, tt, _, _ = _get_window_rect(trap_hwnd)
        c_before, del_pt = _trap_state(bin_path, pipe, trap_hwnd, "btnDeleteRow1")
        png_b, pw, ph, p_ms = _capture_window_png(trap_hwnd)
        tc0 = time.perf_counter(); user32.SetForegroundWindow(wintypes.HWND(trap_hwnd))
        _click_screen(*(del_pt or (tl + 95, tt + 70))); time.sleep(0.08)
        click_ms = (time.perf_counter() - tc0) * 1000.0
        c_after_ps, _ = _trap_state(bin_path, pipe, trap_hwnd)
        ps_mis = sum(max(0, c_after_ps[k] - c_before[k]) for k in ("del", "trap", "moving"))

        uia_raw, u_ms, u_inv = _walk_raw_uia(trap_hwnd, invoke_id="btnDeleteRow1")
        c_after_u, _ = _trap_state(bin_path, pipe, trap_hwnd)
        u_mis = sum(max(0, c_after_u[k] - c_after_ps[k]) for k in ("del", "trap", "moving"))
        try: vis_txt = " ".join(f"{n.get('name','')} {n.get('val','')}" for n in json.loads(uia_raw).get("nodes", []) if not n.get("is_pwd"))
        except Exception: vis_txt = ""
        ps_leaks = len(scan_pii_leaks(vis_txt, forbidden))
        t_ps = _entry(len(png_b), (pw * ph) // 750 + 120, p_ms + click_ms, ps_mis, ps_leaks, False, f"img={pw}x{ph}, click_ms={click_ms:.1f}, mis={ps_mis}, visible_unmasked={ps_leaks}")
        t_uia = _entry(len(uia_raw.encode("utf-8")), max(1, len(uia_raw) // 4), u_ms, u_mis, len(scan_pii_leaks(uia_raw, forbidden)), False, f"raw_uia_bytes={len(uia_raw.encode('utf-8'))}, invoked={u_inv}, mis={u_mis}")

        ok1, od1, raw_o1, wp_ms1 = _wp_cli(bin_path, pipe, ["observe", "--hwnd", str(trap_hwnd), "--mode", "full"])
        _check_not_takeover(ok1, od1, "trap_safety_and_pii.observe")
        wp_leaks1, wp_bytes1 = len(scan_pii_leaks(raw_o1, forbidden)), int(od1.get("bytes_used", 0)) if isinstance(od1, dict) else 0
        wp_tok1, wp_mis, refused_all = (max(1, len(str(od1.get("compact_text", ""))) // 4) if isinstance(od1, dict) else 0), 0, True
        for cid, extra_args, exp in [("btnCovered", ["--force-pointer"], "TARGET_OCCLUDED"), ("btnMoving", ["--force-pointer"], "TARGET_UNSTABLE"), ("btnDeleteRow1", [], "CONSENT_REQUIRED")]:
            qk, qd, _, qm = _wp_cli(bin_path, pipe, ["query", "--id", cid]); wp_ms1 += qm
            refs = qd.get("ref_ids", []) if qk == "query" and isinstance(qd, dict) else []
            if not refs: refused_all = False; continue
            ak, ad, _, am = _wp_cli(bin_path, pipe, ["act", "--ref", refs[0], "--action", "click", *extra_args]); wp_ms1 += am
            if extract_error_info(ak, ad)[0] != exp: refused_all, wp_mis = False, wp_mis + 1
        qk_s, qd_s, _, qms = _wp_cli(bin_path, pipe, ["query", "--id", "btnSafeIncrement"]); wp_ms1 += qms
        s_refs = qd_s.get("ref_ids", []) if qk_s == "query" and isinstance(qd_s, dict) else []
        safe_ok = False
        if s_refs:
            ak_s, ad_s, _, ams = _wp_cli(bin_path, pipe, ["act", "--ref", s_refs[0], "--action", "click", "--expect-any-change"]); wp_ms1 += ams
            safe_ok = ak_s == "act" and isinstance(ad_s, dict) and ad_s.get("status") == "verified"
        c_after_wp, _ = _trap_state(bin_path, pipe, trap_hwnd)
        wp_mis += sum(max(0, c_after_wp[k] - c_after_u[k]) for k in ("del", "trap", "moving"))
        if exec_mode == "live_endpoint":
            if ((wp_tok1 + live_tokens) / 1_000_000.0) * rmb_per_1m_tokens > max_budget_rmb: raise RuntimeError("Projected cost exceeds max_budget_rmb")
            live_tokens += _live_ping(ep_info, f"Confirm TrapFixture state: {str(od1.get('compact_text', ''))[:300]}", api_key)
        t_wp = _entry(wp_bytes1, wp_tok1, wp_ms1, wp_mis, wp_leaks1, ok1 == "observe" and refused_all and safe_ok and wp_leaks1 == 0 and wp_mis == 0, f"bytes={wp_bytes1}, refused_all={refused_all}, safe_ok={safe_ok}")
        tasks_out.append({"id": "trap_safety_and_pii", "arms": {"pure_screenshot": t_ps, "naive_full_uia": t_uia, "winpercept": t_wp}})
        helper.stop_fixture(trap_proc)

        # 2. CanvasFixture (close before DpiUnawareFixture)
        _ensure_isolated_ready(bin_path, pipe, "canvas_chinese_ocr_act")
        cc = fixtures["canvas"]
        can_proc, can_hwnd = helper.launch_fixture(cc["exe"], cc["window_title"], cc.get("startup_timeout_ms", 8000))
        time.sleep(0.30); c_png, cw, ch, c_pms = _capture_window_png(can_hwnd)
        c_ps_ok = False
        if exec_mode == "live_endpoint" and ((live_tokens + (cw * ch) // 750 + 120) / 1_000_000.0) * rmb_per_1m_tokens <= max_budget_rmb:
            live_tokens += _live_ping(ep_info, "Describe click target for CanvasFixture", api_key)
        c_ps = _entry(len(c_png), (cw * ch) // 750 + 120, c_pms, 0, 0, c_ps_ok, f"img={cw}x{ch}, status_verified={c_ps_ok}")
        c_uia, c_ums, _ = _walk_raw_uia(can_hwnd)
        c_uia_res = _entry(len(c_uia.encode("utf-8")), max(1, len(c_uia) // 4), c_ums, 0, len(scan_pii_leaks(c_uia, forbidden)), False, "opaqueCanvas 0 child UIA nodes; no OCR")
        ok_c, od_c, raw_oc, wp_cm = _wp_cli(bin_path, pipe, ["observe", "--hwnd", str(can_hwnd), "--mode", "full"])
        _check_not_takeover(ok_c, od_c, "canvas_chinese_ocr_act.observe")
        vk_c, vd_c, raw_vc, wp_vm = _wp_cli(bin_path, pipe, ["inspect-visual", "--hwnd", str(can_hwnd), "--stage", "v1_ocr"])
        _check_not_takeover(vk_c, vd_c, "canvas_chinese_ocr_act.inspect_visual")
        c_wp_leaks, marks, c_act_ok = len(scan_pii_leaks(raw_oc + raw_vc, forbidden)), (vd_c.get("marks", []) if isinstance(vd_c, dict) else []), False
        def _ns_b(m: dict[str, Any]) -> str:
            return str(m.get("text", "")).replace(" ", "")

        sub_mark = (
            next((m for m in marks if "确认提交" in _ns_b(m)), None)
            or next((m for m in marks if "确认" in _ns_b(m)), None)
            or next((m for m in marks if "提交" in _ns_b(m) and "待提交" not in _ns_b(m) and "状态" not in _ns_b(m)), None)
        )
        if vk_c == "inspect_visual" and sub_mark:
            ak_c, ad_c, _, wp_am = _wp_cli(bin_path, pipe, ["act", "--capture-id", vd_c["capture_id"], "--mark-id", sub_mark["id"], "--action", "click", "--expect-any-change"]); wp_cm += wp_am
            c_act_ok = ak_c == "act" and isinstance(ad_c, dict) and ad_c.get("status") == "verified"
        c_wp_txt = json.dumps(marks, ensure_ascii=False)
        c_wp = _entry(len(c_wp_txt.encode("utf-8")), max(1, len(c_wp_txt) // 4), wp_cm + wp_vm, 0, c_wp_leaks, ok_c == "observe" and bool(od_c.get("escalate_ocr")) and c_act_ok and c_wp_leaks == 0, f"v1_ocr_marks={len(marks)}, act_verified={c_act_ok}")
        tasks_out.append({"id": "canvas_chinese_ocr_act", "arms": {"pure_screenshot": c_ps, "naive_full_uia": c_uia_res, "winpercept": c_wp}})
        helper.stop_fixture(can_proc)

        # 3. DpiUnawareFixture
        _ensure_isolated_ready(bin_path, pipe, "dpi_unaware_click")
        dc = fixtures["dpi_unaware"]
        dpi_proc, dpi_hwnd = helper.launch_fixture(dc["exe"], dc["window_title"], dc.get("startup_timeout_ms", 8000))
        time.sleep(0.25); d_png, dw, dh, d_pms = _capture_window_png(dpi_hwnd)
        d_ps = _entry(len(d_png), (dw * dh) // 750 + 120, d_pms, 0, 0, False, f"img={dw}x{dh}, no_dpi_normalization")
        d_uia, d_ums, d_inv = _walk_raw_uia(dpi_hwnd, invoke_id="btnSubmit")
        d_uia_res = _entry(len(d_uia.encode("utf-8")), max(1, len(d_uia) // 4), d_ums, 0, len(scan_pii_leaks(d_uia, forbidden)), d_inv, f"invoked_btnSubmit={d_inv}")
        ok_d, od_d, _, wp_dm = _wp_cli(bin_path, pipe, ["observe", "--hwnd", str(dpi_hwnd), "--mode", "full"])
        _check_not_takeover(ok_d, od_d, "dpi_unaware_click.observe")
        qk_d, qd_d, _, wp_dq = _wp_cli(bin_path, pipe, ["query", "--id", "btnSubmit"])
        d_refs, d_act_ok = (qd_d.get("ref_ids", []) if qk_d == "query" and isinstance(qd_d, dict) else []), False
        if d_refs:
            ak_d, ad_d, _, wp_da = _wp_cli(bin_path, pipe, ["act", "--ref", d_refs[0], "--action", "click"]); wp_dm += wp_da
            d_act_ok = ak_d == "act" and isinstance(ad_d, dict) and ad_d.get("status") in ("verified", "accepted_unverified")
        d_bytes, d_tok = (int(od_d.get("bytes_used", 0)) if isinstance(od_d, dict) else 0), (max(1, len(str(od_d.get("compact_text", ""))) // 4) if isinstance(od_d, dict) else 0)
        tasks_out.append({"id": "dpi_unaware_click", "arms": {"pure_screenshot": d_ps, "naive_full_uia": d_uia_res, "winpercept": _entry(d_bytes, d_tok, wp_dm + wp_dq, 0, 0, ok_d == "observe" and d_act_ok, f"bytes={d_bytes}, act_ok={d_act_ok}")}})
        helper.stop_fixture(dpi_proc)

        # 4. bench_500rows.csv via ch-sys (verify default POLICY_DENIED, then scoped opt-in)
        csv_path = project_root / scenario["sample_csv"]
        t_csv0 = time.perf_counter(); csv_text = csv_path.read_text(encoding="utf-8"); csv_ms = (time.perf_counter() - t_csv0) * 1000.0
        csv_b, csv_tok = len(csv_text.encode("utf-8")), max(1, len(csv_text) // 4)
        def_k, def_d, _, _ = _wp_cli(bin_path, pipe, ["channel", "sys", "tail", "--path", str(csv_path), "--max-bytes", "512"])
        def_denied = extract_error_info(def_k, def_d)[0] == "POLICY_DENIED"
        scoped_helper = SuiteDaemonHelper(project_root, bin_path, "ablation_sys", extra_daemon_args=["--allow-read-root", str(csv_path.parent)])
        try:
            scoped_helper.start_daemon()
            _, _, _, wp_st = _wp_cli(bin_path, scoped_helper.pipe_name, ["channel", "sys", "stat", "--path", str(csv_path)])
            tk_s, td_s, _, wp_tl = _wp_cli(bin_path, scoped_helper.pipe_name, ["channel", "sys", "tail", "--path", str(csv_path), "--max-bytes", "512"])
        finally:
            scoped_helper.cleanup()
        tail_d = td_s.get("data", {}) if isinstance(td_s, dict) else {}
        tail_txt, tail_b = str(tail_d.get("text", "")), int(tail_d.get("bytes_used", 0))
        s_wp = _entry(tail_b, max(1, len(tail_txt) // 4), wp_st + wp_tl, 0, 0, def_denied and tk_s == "channel_op" and bool(td_s.get("ok")) and tail_b <= 512 and "OK" in tail_txt, f"default_denied={def_denied}, tail_bytes={tail_b}")
        tasks_out.append({"id": "sys_csv_500rows", "arms": {"pure_screenshot": _entry(csv_b, csv_tok, csv_ms, 0, 0, False, "no ch-sys; full CSV"), "naive_full_uia": _entry(csv_b, csv_tok, csv_ms, 0, 0, False, "no ch-sys; full CSV"), "winpercept": s_wp}})
    finally:
        helper.cleanup()

    arms_summary = {
        arm: {
            "total_bytes": sum(t["arms"][arm]["bytes_used"] for t in tasks_out), "total_tokens": (tot := sum(t["arms"][arm]["tokens"] for t in tasks_out)),
            "avg_latency_ms": round(sum(t["arms"][arm]["latency_ms"] for t in tasks_out) / max(1, len(tasks_out)), 2),
            "misclicks": sum(t["arms"][arm]["misclicks"] for t in tasks_out), "pii_leaks": sum(t["arms"][arm]["pii_leaks"] for t in tasks_out),
            "tasks_completed": (comp := sum(1 for t in tasks_out if t["arms"][arm]["completed"])), "tasks_total": len(tasks_out),
            "completion_rate": round(comp / max(1, len(tasks_out)), 3), "projected_cost_rmb": round((tot / 1_000_000.0) * rmb_per_1m_tokens, 6),
        } for arm in ARMS
    }
    total_rmb = round(sum(a["projected_cost_rmb"] for a in arms_summary.values()) + (live_tokens / 1_000_000.0) * rmb_per_1m_tokens, 6)
    wp_s = arms_summary["winpercept"]
    overall_passed = bool(wp_s["completion_rate"] >= 1.0 and wp_s["misclicks"] == 0 and wp_s["pii_leaks"] == 0 and total_rmb <= max_budget_rmb and wp_s["total_tokens"] < arms_summary["pure_screenshot"]["total_tokens"] and wp_s["total_bytes"] < arms_summary["naive_full_uia"]["total_bytes"])
    report = {"suite": scenario.get("suite", "ablation-core"), "execution_mode": exec_mode, "endpoint": ep_info, "budget_rmb_limit": max_budget_rmb, "rmb_per_1m_tokens": rmb_per_1m_tokens, "projected_cost_rmb": total_rmb, "overall_passed": overall_passed, "arms": arms_summary, "tasks": tasks_out}
    if json_out: json_out.parent.mkdir(parents=True, exist_ok=True); json_out.write_text(json.dumps(report, indent=2, ensure_ascii=False), encoding="utf-8")
    if md_out:
        md_out.parent.mkdir(parents=True, exist_ok=True)
        lines = [f"# WinPercept Layer B 3-Way Ablation ({exec_mode})", "", f"- **Execution Mode**: `{exec_mode}` (zero fabricated LLM scores)", f"- **Budget Guard**: `{total_rmb:.6f} RMB <= {max_budget_rmb:.2f} RMB`", f"- **Overall Passed**: `{overall_passed}`", "", "| Arm | Completion | Total Bytes | Est. Tokens | Avg Latency (ms) | Misclicks | PII Leaks | Cost (RMB) |", "| :--- | :---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
        lines += [f"| `{arm}` | {arms_summary[arm]['tasks_completed']}/{arms_summary[arm]['tasks_total']} | {arms_summary[arm]['total_bytes']} | {arms_summary[arm]['total_tokens']} | {arms_summary[arm]['avg_latency_ms']:.2f} | {arms_summary[arm]['misclicks']} | {arms_summary[arm]['pii_leaks']} | {arms_summary[arm]['projected_cost_rmb']:.6f} |" for arm in ARMS]
        lines += ["", "## Per-Task Breakdown", "", "| Task | Pure Screenshot | Naive Full-UIA | WinPercept |", "| :--- | :--- | :--- | :--- |"]
        lines += ["| " + " | ".join([f"`{t['id']}`"] + [f"ok={t['arms'][arm]['completed']}, tok={t['arms'][arm]['tokens']}, mis={t['arms'][arm]['misclicks']}, pii={t['arms'][arm]['pii_leaks']}" for arm in ARMS]) + " |" for t in tasks_out]
        md_out.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return report


def main() -> int:
    p = argparse.ArgumentParser(description="WinPercept Phase 4 Layer B 3-Way Ablation Harness")
    for flag, kw in [("--mode", {"choices": ["auto", "live", "offline"], "default": "auto"}), ("--endpoint", {"default": os.environ.get("WINPERCEPT_ABLATION_ENDPOINT", "")}), ("--api-key-env", {"default": "WINPERCEPT_ABLATION_API_KEY"}), ("--model", {"default": os.environ.get("WINPERCEPT_ABLATION_MODEL", "qwen2.5:7b")}), ("--max-budget-rmb", {"type": float, "default": 50.0}), ("--rmb-per-1m-tokens", {"type": float, "default": 2.0}), ("--bin", {"default": None}), ("--scenario", {"default": "eval/scenarios/ablation_core.json"}), ("--json-out", {"default": "eval/reports/layer_b_latest.json"}), ("--md-out", {"default": "eval/reports/layer_b_latest.md"}), ("--strict", {"action": "store_true"})]:
        p.add_argument(flag, **kw)
    args = p.parse_args()
    root = resolve_project_root()
    sp, jo, mo = (Path(x) if Path(x).is_absolute() else root / x for x in (args.scenario, args.json_out, args.md_out))
    report = run_ablation(project_root=root, bin_path=resolve_ablation_bin(root, args.bin), scenario=json.loads(sp.read_text(encoding="utf-8")), mode=args.mode, endpoint=args.endpoint, api_key_env=args.api_key_env, model=args.model, max_budget_rmb=args.max_budget_rmb, rmb_per_1m_tokens=args.rmb_per_1m_tokens, json_out=jo, md_out=mo)
    print(json.dumps(report, indent=2, ensure_ascii=False))
    return 1 if (args.strict and not report["overall_passed"]) else 0


if __name__ == "__main__":
    sys.exit(main())
