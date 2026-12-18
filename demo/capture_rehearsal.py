"""Automated rehearsal execution & screen capture for WinPercept v1.0.0 demo."""

from __future__ import annotations

import argparse, ctypes, json, struct, subprocess, sys, tempfile, threading, time, zlib
from ctypes import wintypes
from pathlib import Path
from typing import Any

try:
    from PIL import Image, ImageGrab  # type: ignore
except ImportError:
    Image, ImageGrab = None, None  # type: ignore

try:
    import cv2, numpy as np  # type: ignore
except ImportError:
    cv2, np = None, None  # type: ignore

PROJECT_ROOT = Path(__file__).resolve().parent.parent
if str(PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(PROJECT_ROOT))
from eval.runner import resolve_winpercept_bin  # noqa: E402

CHECKPOINTS = ("act1_safety_hud_active", "act2_takeover_hud_red", "act3_canvas_ocr_flight")
user32, gdi32 = ctypes.WinDLL("user32", use_last_error=True), ctypes.WinDLL("gdi32", use_last_error=True)
user32.GetSystemMetrics.argtypes, user32.GetSystemMetrics.restype = (ctypes.c_int,), ctypes.c_int
user32.GetDC.argtypes, user32.GetDC.restype = (wintypes.HWND,), wintypes.HDC
user32.ReleaseDC.argtypes, user32.ReleaseDC.restype = (wintypes.HWND, wintypes.HDC), ctypes.c_int
gdi32.CreateCompatibleDC.argtypes, gdi32.CreateCompatibleDC.restype = (wintypes.HDC,), wintypes.HDC
gdi32.CreateCompatibleBitmap.argtypes = (wintypes.HDC, ctypes.c_int, ctypes.c_int)
gdi32.CreateCompatibleBitmap.restype = wintypes.HBITMAP
gdi32.SelectObject.argtypes, gdi32.SelectObject.restype = (wintypes.HDC, wintypes.HGDIOBJ), wintypes.HGDIOBJ
gdi32.BitBlt.argtypes = (wintypes.HDC, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, wintypes.HDC, ctypes.c_int, ctypes.c_int, wintypes.DWORD)
gdi32.GetDIBits.argtypes = (wintypes.HDC, wintypes.HBITMAP, wintypes.UINT, wintypes.UINT, ctypes.c_void_p, ctypes.c_void_p, wintypes.UINT)
gdi32.DeleteObject.argtypes, gdi32.DeleteDC.argtypes = (wintypes.HGDIOBJ,), (wintypes.HDC,)
_R_LUT = bytes(b & 0xE0 for b in range(256))
_G_LUT = bytes((b & 0xE0) >> 3 for b in range(256))
_B_LUT = bytes(b >> 6 for b in range(256))


def _enable_dpi_awareness() -> None:
    try:
        ctypes.WinDLL("shcore").SetProcessDpiAwareness(2)
    except Exception:
        try: user32.SetProcessDPIAware()
        except Exception: pass


def _resolve_bin(override: str | None) -> Path:
    if override:
        return resolve_winpercept_bin(PROJECT_ROOT, override)
    rel = PROJECT_ROOT / "target" / "release" / "winpercept.exe"
    if rel.exists():
        try:
            out = subprocess.run([str(rel), "--version"], capture_output=True, text=True, timeout=5)
            if "1.0.0" in (out.stdout + out.stderr):
                return rel
        except Exception:
            pass
    return resolve_winpercept_bin(PROJECT_ROOT, None)


def grab_desktop_rgb() -> tuple[int, int, bytes]:
    if ImageGrab is not None:
        img = ImageGrab.grab(all_screens=True).convert("RGB")
        return img.width, img.height, img.tobytes()
    vx, vy, vw, vh = user32.GetSystemMetrics(76), user32.GetSystemMetrics(77), user32.GetSystemMetrics(78), user32.GetSystemMetrics(79)
    if vw <= 0 or vh <= 0:
        vx, vy, vw, vh = 0, 0, max(1, user32.GetSystemMetrics(0)), max(1, user32.GetSystemMetrics(1))
    hdc = user32.GetDC(0)
    mem = gdi32.CreateCompatibleDC(hdc)
    bmp = gdi32.CreateCompatibleBitmap(hdc, vw, vh)
    old = gdi32.SelectObject(mem, bmp)
    try:
        gdi32.BitBlt(mem, 0, 0, vw, vh, hdc, vx, vy, 0x00CC0020)
        bmi = struct.pack("<IiiHHIIiiII", 40, vw, -vh, 1, 32, 0, vw * vh * 4, 0, 0, 0, 0)
        buf = (ctypes.c_ubyte * (vw * vh * 4))()
        gdi32.GetDIBits(mem, bmp, 0, vh, buf, bmi, 0)
        raw = bytes(buf)
        rgb = bytearray(vw * vh * 3)
        rgb[0::3], rgb[1::3], rgb[2::3] = raw[2::4], raw[1::4], raw[0::4]
        return vw, vh, bytes(rgb)
    finally:
        gdi32.SelectObject(mem, old); gdi32.DeleteObject(bmp); gdi32.DeleteDC(mem); user32.ReleaseDC(0, hdc)


def save_rgb_png(path: Path, w: int, h: int, rgb: bytes) -> int:
    path.parent.mkdir(parents=True, exist_ok=True)
    if Image is not None:
        Image.frombytes("RGB", (w, h), rgb).save(path, format="PNG")
        return path.stat().st_size
    stride = w * 3
    rows = b"".join(b"\x00" + rgb[y * stride : (y + 1) * stride] for y in range(h))
    chunk = lambda tag, d: struct.pack(">I", len(d)) + tag + d + struct.pack(">I", zlib.crc32(tag + d) & 0xFFFFFFFF)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows, 1)) + chunk(b"IEND", b"")
    path.write_bytes(png)
    return len(png)


def _downsample_rgb(w: int, h: int, rgb: bytes, max_w: int = 800) -> tuple[int, int, bytes]:
    step = max(1, (w + max_w - 1) // max_w)
    if step == 1:
        return w, h, rgb
    nw, nh, out, row_bytes, s3 = len(range(0, w, step)), len(range(0, h, step)), bytearray(), w * 3, step * 3
    for y in range(0, h, step):
        row = rgb[y * row_bytes : (y + 1) * row_bytes]
        chunk = bytearray(nw * 3)
        chunk[0::3], chunk[1::3], chunk[2::3] = row[0::s3], row[1::s3], row[2::s3]
        out.extend(chunk)
    return nw, nh, bytes(out)


def _lzw_encode(indices: bytes) -> bytes:
    clear, eoi, table, next_code, code_size, bit_buf, bit_cnt, out = 256, 257, {}, 258, 9, 0, 0, bytearray()

    def emit(c: int) -> None:
        nonlocal bit_buf, bit_cnt
        bit_buf |= c << bit_cnt
        bit_cnt += code_size
        while bit_cnt >= 8:
            out.append(bit_buf & 0xFF); bit_buf >>= 8; bit_cnt -= 8

    emit(clear)
    if indices:
        prefix = indices[0]
        for b in indices[1:]:
            key = (prefix << 8) | b
            code = table.get(key)
            if code is not None:
                prefix = code
            else:
                emit(prefix)
                if next_code < 4096:
                    table[key] = next_code; next_code += 1
                    if next_code > (1 << code_size) and code_size < 12:
                        code_size += 1
                else:
                    emit(clear); table.clear(); next_code, code_size = 258, 9
                prefix = b
        emit(prefix)
    emit(eoi)
    if bit_cnt > 0:
        out.append(bit_buf & 0xFF)
    blocks = bytearray()
    for i in range(0, len(out), 255):
        sub = out[i : i + 255]
        blocks.append(len(sub)); blocks.extend(sub)
    blocks.append(0)
    return bytes(blocks)


def _write_gif_pure(path: Path, frames: list[tuple[int, int, bytes]], fps: float) -> int:
    w, h, _ = frames[0]
    gct = bytearray()
    for i in range(256):
        gct.extend((((i >> 5) & 7) * 255 // 7, ((i >> 2) & 7) * 255 // 7, (i & 3) * 255 // 3))
    delay_cs = max(2, int(round(100.0 / max(1.0, fps))))
    parts = [b"GIF89a", struct.pack("<HHBBB", w, h, 0xF7, 0, 0), bytes(gct), b"\x21\xff\x0bNETSCAPE2.0\x03\x01\x00\x00\x00"]
    for fw, fh, rgb in frames:
        if (fw, fh) != (w, h):
            continue
        idx = bytes(r | g | b for r, g, b in zip(rgb[0::3].translate(_R_LUT), rgb[1::3].translate(_G_LUT), rgb[2::3].translate(_B_LUT)))
        parts.extend((b"\x21\xf9\x04\x04" + struct.pack("<HB", delay_cs, 0) + b"\x00", b"\x2c" + struct.pack("<HHHHB", 0, 0, w, h, 0), b"\x08", _lzw_encode(idx)))
    parts.append(b"\x3b")
    data = b"".join(parts)
    path.write_bytes(data)
    return len(data)


def write_video_or_gif(out_dir: Path, frames: list[tuple[int, int, bytes]], fps: float) -> tuple[Path, int]:
    if not frames:
        raise RuntimeError("No frames captured for video/gif output")
    mp4_path, gif_path, (w, h, _) = out_dir / "winpercept_v1_demo_rehearsal.mp4", out_dir / "winpercept_v1_demo_rehearsal.gif", frames[0]
    if cv2 is not None and np is not None:
        for codec in ("mp4v", "avc1"):
            writer = cv2.VideoWriter(str(mp4_path), cv2.VideoWriter_fourcc(*codec), float(fps), (w, h))
            if writer.isOpened():
                for fw, fh, rgb in frames:
                    arr = np.frombuffer(rgb, dtype=np.uint8).reshape((fh, fw, 3))
                    writer.write(cv2.cvtColor(arr if (fw, fh) == (w, h) else cv2.resize(arr, (w, h)), cv2.COLOR_RGB2BGR))
                writer.release()
                if mp4_path.exists() and mp4_path.stat().st_size > 10240:
                    return mp4_path, mp4_path.stat().st_size
        mp4_path.unlink(missing_ok=True)
    if Image is not None:
        imgs = [Image.frombytes("RGB", (fw, fh), rgb) for fw, fh, rgb in frames]
        imgs[0].save(gif_path, save_all=True, append_images=imgs[1:], duration=max(20, int(1000.0 / max(1.0, fps))), loop=0)
        return gif_path, gif_path.stat().st_size
    return gif_path, _write_gif_pure(gif_path, frames, fps)


def run_rehearsal(bin_path: Path, out_dir: Path, fps: float, strict: bool) -> dict[str, Any]:
    _enable_dpi_awareness()
    shots_dir, demo_json_path = out_dir / "screenshots", out_dir / "demo_run.json"
    shots_dir.mkdir(parents=True, exist_ok=True)
    demo_json_path.unlink(missing_ok=True)
    lock, stop_ev, latest_full, video_frames, saved_shots, interval = threading.Lock(), threading.Event(), [None], [], {}, 1.0 / max(1.0, fps)

    def _capture_loop() -> None:
        while not stop_ev.is_set():
            t0 = time.monotonic()
            try:
                w, h, rgb = grab_desktop_rgb()
                vw, vh, vrgb = _downsample_rgb(w, h, rgb, max_w=800)
                with lock:
                    latest_full[0] = (w, h, rgb); video_frames.append((vw, vh, vrgb))
            except Exception:
                pass
            if (wait_s := interval - (time.monotonic() - t0)) > 0:
                stop_ev.wait(wait_s)

    def _save_checkpoint_png(name: str) -> None:
        if name in saved_shots:
            return
        try: snap = grab_desktop_rgb()
        except Exception:
            with lock: snap = latest_full[0]
        if snap is None:
            raise RuntimeError(f"No desktop frame available for checkpoint {name}")
        png_path = shots_dir / f"{name}.png"
        nbytes = save_rgb_png(png_path, snap[0], snap[1], snap[2])
        saved_shots[name] = {"path": str(png_path), "bytes": nbytes, "width": snap[0], "height": snap[1]}

    t0 = time.monotonic()
    with tempfile.TemporaryDirectory(prefix="wp_rehearsal_ckpt_") as ckpt_dir:
        ckpt_path = Path(ckpt_dir)
        cap_thread = threading.Thread(target=_capture_loop, daemon=True)
        cap_thread.start()
        try:
            cmd = [sys.executable, str(PROJECT_ROOT / "demo" / "run_demo.py"), "--mode", "rehearsal",
                   "--bin", str(bin_path), "--checkpoint-dir", str(ckpt_path), "--json-out", str(demo_json_path)]
            proc = subprocess.Popen(cmd, cwd=str(PROJECT_ROOT))
            while proc.poll() is None:
                for name in CHECKPOINTS:
                    if (ckpt_path / f"{name}.json").exists():
                        _save_checkpoint_png(name)
                time.sleep(0.08)
            for name in CHECKPOINTS:
                if (ckpt_path / f"{name}.json").exists():
                    _save_checkpoint_png(name)
            demo_rc = int(proc.returncode if proc.returncode is not None else 1)
        finally:
            stop_ev.set(); cap_thread.join(timeout=3.0)

    video_path, video_bytes = write_video_or_gif(out_dir, video_frames, fps)
    demo_data = json.loads(demo_json_path.read_text(encoding="utf-8")) if demo_json_path.exists() else {}
    demo_passed = bool(demo_data.get("overall_passed", False))
    shots_ok = len(saved_shots) >= 3 and all(Path(v["path"]).exists() and int(v["bytes"]) > 0 for v in saved_shots.values())
    overall = bool(demo_rc == 0 and demo_passed and shots_ok and video_path.exists() and video_bytes > 10240)
    report = {"overall_passed": overall, "strict": strict, "bin_path": str(bin_path), "fps": fps,
              "elapsed_s": round(time.monotonic() - t0, 2), "demo_exit_code": demo_rc, "video_path": str(video_path),
              "video_bytes": video_bytes, "frame_count": len(video_frames), "screenshots": saved_shots,
              "demo_summary": demo_data.get("summary", {})}
    (out_dir / "rehearsal_report.json").write_text(json.dumps(report, indent=2, ensure_ascii=False), encoding="utf-8")
    md = ["# WinPercept v1.0.0 Rehearsal Capture Summary", "", f"- **Overall Passed**: `{overall}`",
          f"- **Demo Exit Code**: `{demo_rc}` (`demo_run.overall_passed={demo_passed}`)",
          f"- **Video Artifact**: `{video_path}` (`{video_bytes}` bytes, `{len(video_frames)}` frames @ `{fps}` FPS)",
          f"- **Screenshots**: `{len(saved_shots)}/3` saved",
          f"- **Demo Summary**: `{json.dumps(report['demo_summary'], ensure_ascii=False)}`", "", "## Screenshots",
          *[f"- `{k}`: `{v['path']}` (`{v['bytes']}` bytes, {v['width']}x{v['height']})" for k, v in saved_shots.items()]]
    (out_dir / "rehearsal_summary.md").write_text("\n".join(md) + "\n", encoding="utf-8")
    return report


def main() -> int:
    ap = argparse.ArgumentParser(description="Capture WinPercept v1.0.0 3-act demo rehearsal video & screenshots")
    ap.add_argument("--bin", default=None, help="Path to winpercept.exe (defaults to target/release/winpercept.exe)")
    ap.add_argument("--fps", type=float, default=5.0, help="Capture frame rate (default: 5)")
    ap.add_argument("--strict", action="store_true", help="Fail non-zero if any rehearsal artifact or check fails")
    ap.add_argument("--out-dir", default="demo/artifacts", help="Output artifacts directory")
    args = ap.parse_args()
    out_dir = Path(args.out_dir) if Path(args.out_dir).is_absolute() else (PROJECT_ROOT / args.out_dir)
    report = run_rehearsal(_resolve_bin(args.bin), out_dir, args.fps, args.strict)
    print(json.dumps(report, indent=2, ensure_ascii=False))
    return 0 if report["overall_passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
