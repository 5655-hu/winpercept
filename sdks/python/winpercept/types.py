"""Typed data structures and request normalizers for the WinPercept Named-Pipe protocol."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Mapping, Sequence


class WinPerceptError(Exception):
    """Typed error raised when `wp-daemon` returns `DaemonResponse::Error`."""

    def __init__(
        self,
        code: str,
        disposition: str,
        message: str,
        details: str | None = None,
    ) -> None:
        self.code = code
        self.disposition = disposition
        self.message = message
        self.details = details
        summary = f"{code} ({disposition}): {message}"
        if details:
            summary = f"{summary} [{details}]"
        super().__init__(summary)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> WinPerceptError:
        return cls(
            code=str(data.get("code", "INTERNAL_ERROR")),
            disposition=str(data.get("disposition", "fatal")),
            message=str(data.get("message", "")),
            details=data.get("details"),
        )


@dataclass(slots=True)
class WpErrorData:
    code: str
    disposition: str
    message: str
    details: str | None = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> WpErrorData:
        return cls(
            code=str(data.get("code", "INTERNAL_ERROR")),
            disposition=str(data.get("disposition", "fatal")),
            message=str(data.get("message", "")),
            details=data.get("details"),
        )

    def to_dict(self) -> dict[str, Any]:
        out: dict[str, Any] = {
            "code": self.code,
            "disposition": self.disposition,
            "message": self.message,
        }
        if self.details is not None:
            out["details"] = self.details
        return out


@dataclass(slots=True)
class Rect:
    left: int
    top: int
    right: int
    bottom: int

    @property
    def width(self) -> int:
        return max(0, self.right - self.left)

    @property
    def height(self) -> int:
        return max(0, self.bottom - self.top)

    @property
    def area(self) -> int:
        return self.width * self.height

    @property
    def center(self) -> tuple[int, int]:
        return (self.left + self.width // 2, self.top + self.height // 2)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> Rect:
        return cls(
            left=int(data["left"]),
            top=int(data["top"]),
            right=int(data["right"]),
            bottom=int(data["bottom"]),
        )

    def to_dict(self) -> dict[str, int]:
        return {
            "left": int(self.left),
            "top": int(self.top),
            "right": int(self.right),
            "bottom": int(self.bottom),
        }


@dataclass(slots=True)
class RelativePoint:
    x_norm: float
    y_norm: float
    patch_px: int | None = None

    def to_dict(self) -> dict[str, Any]:
        x = float(self.x_norm)
        y = float(self.y_norm)
        if not (0.0 <= x <= 1.0 and 0.0 <= y <= 1.0):
            raise ValueError(f"rel_point coords must be within [0.0, 1.0], got ({x}, {y})")
        out: dict[str, Any] = {"x_norm": x, "y_norm": y}
        if self.patch_px is not None:
            px = int(self.patch_px)
            if px <= 0:
                raise ValueError(f"rel_point patch_px must be > 0, got {px}")
            out["patch_px"] = px
        return out


@dataclass(slots=True)
class WindowSummary:
    hwnd: int
    pid: int
    process_name: str
    title: str
    class_name: str
    dpi: int
    awareness: str
    rect: Rect
    is_foreground: bool = False

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> WindowSummary:
        return cls(
            hwnd=int(data["hwnd"]),
            pid=int(data["pid"]),
            process_name=str(data.get("process_name", "")),
            title=str(data.get("title", "")),
            class_name=str(data.get("class_name", "")),
            dpi=int(data.get("dpi", 96)),
            awareness=str(data.get("awareness", "")),
            rect=Rect.from_dict(data["rect"]),
            is_foreground=bool(data.get("is_foreground", False)),
        )


@dataclass(slots=True)
class ObserveReceipt:
    snapshot_id: str
    epoch: int
    window: WindowSummary
    raw_nodes: int
    folded_nodes: int
    nodes_emitted: int
    nodes_truncated: int
    bytes_used: int
    max_bytes: int
    quality_score: float
    escalate_ocr: bool
    timed_out: bool
    elapsed_ms: float
    mode_used: str
    diff_change_ratio: float | None
    compact_text: str
    a11y_backend: str | None = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ObserveReceipt:
        ratio = data.get("diff_change_ratio")
        return cls(
            snapshot_id=str(data["snapshot_id"]),
            epoch=int(data["epoch"]),
            window=WindowSummary.from_dict(data["window"]),
            raw_nodes=int(data["raw_nodes"]),
            folded_nodes=int(data["folded_nodes"]),
            nodes_emitted=int(data["nodes_emitted"]),
            nodes_truncated=int(data["nodes_truncated"]),
            bytes_used=int(data["bytes_used"]),
            max_bytes=int(data["max_bytes"]),
            quality_score=float(data["quality_score"]),
            escalate_ocr=bool(data["escalate_ocr"]),
            timed_out=bool(data["timed_out"]),
            elapsed_ms=float(data["elapsed_ms"]),
            mode_used=str(data.get("mode_used", "full")),
            diff_change_ratio=float(ratio) if ratio is not None else None,
            compact_text=str(data.get("compact_text", "")),
            a11y_backend=data.get("a11y_backend"),
        )


@dataclass(slots=True)
class QueryReceipt:
    snapshot_id: str
    epoch: int
    total_matches: int
    compact_text: str
    ref_ids: list[str] = field(default_factory=list)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> QueryReceipt:
        return cls(
            snapshot_id=str(data["snapshot_id"]),
            epoch=int(data["epoch"]),
            total_matches=int(data["total_matches"]),
            compact_text=str(data.get("compact_text", "")),
            ref_ids=[str(r) for r in data.get("ref_ids", [])],
        )


@dataclass(slots=True)
class EffectWitness:
    verified: bool
    confidence: str
    signals: list[str] = field(default_factory=list)
    settle_elapsed_ms: int = 0

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> EffectWitness:
        return cls(
            verified=bool(data["verified"]),
            confidence=str(data["confidence"]),
            signals=[str(s) for s in data.get("signals", [])],
            settle_elapsed_ms=int(data.get("settle_elapsed_ms", 0)),
        )


@dataclass(slots=True)
class ActionReceipt:
    status: str
    ref_id: str
    epoch: int
    channel: str
    detail: str
    error: WpErrorData | None = None
    witness: EffectWitness | None = None
    delta_compact: str | None = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ActionReceipt:
        err = data.get("error")
        wit = data.get("witness")
        return cls(
            status=str(data["status"]),
            ref_id=str(data["ref_id"]),
            epoch=int(data["epoch"]),
            channel=str(data["channel"]),
            detail=str(data.get("detail", "")),
            error=WpErrorData.from_dict(err) if isinstance(err, Mapping) else None,
            witness=EffectWitness.from_dict(wit) if isinstance(wit, Mapping) else None,
            delta_compact=data.get("delta_compact"),
        )


@dataclass(slots=True)
class WaitForReceipt:
    satisfied: bool
    elapsed_ms: int
    condition: str
    matched_ref_id: str | None = None
    freeze_latency_ms: float | None = None
    error: WpErrorData | None = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> WaitForReceipt:
        err = data.get("error")
        freeze_lat = data.get("freeze_latency_ms")
        return cls(
            satisfied=bool(data["satisfied"]),
            elapsed_ms=int(data["elapsed_ms"]),
            condition=str(data["condition"]),
            matched_ref_id=data.get("matched_ref_id"),
            freeze_latency_ms=float(freeze_lat) if freeze_lat is not None else None,
            error=WpErrorData.from_dict(err) if isinstance(err, Mapping) else None,
        )


@dataclass(slots=True)
class BatchStepResult:
    step_kind: str
    receipt: ActionReceipt | WaitForReceipt

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> BatchStepResult:
        kind = str(data.get("step_kind", ""))
        if kind == "act":
            return cls(step_kind=kind, receipt=ActionReceipt.from_dict(data))
        if kind == "wait_for":
            return cls(step_kind=kind, receipt=WaitForReceipt.from_dict(data))
        raise ValueError(f"Unknown BatchStepResult step_kind: {kind!r}")


@dataclass(slots=True)
class BatchReceipt:
    status: str
    total_steps: int
    completed_steps: int
    failed_step_index: int | None
    step_results: list[BatchStepResult] = field(default_factory=list)
    error: WpErrorData | None = None
    freeze_latency_ms: float | None = None
    delta_compact: str | None = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> BatchReceipt:
        err = data.get("error")
        freeze_lat = data.get("freeze_latency_ms")
        return cls(
            status=str(data["status"]),
            total_steps=int(data["total_steps"]),
            completed_steps=int(data["completed_steps"]),
            failed_step_index=data.get("failed_step_index"),
            step_results=[
                BatchStepResult.from_dict(item)
                for item in data.get("step_results", [])
            ],
            error=WpErrorData.from_dict(err) if isinstance(err, Mapping) else None,
            freeze_latency_ms=float(freeze_lat) if freeze_lat is not None else None,
            delta_compact=data.get("delta_compact"),
        )


@dataclass(slots=True)
class VisualMark:
    id: str
    text: str
    rect: Rect
    dhash: int
    source: str | None = None
    confidence: float | None = None

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> VisualMark:
        conf = data.get("confidence")
        return cls(
            id=str(data["id"]),
            text=str(data.get("text", "")),
            rect=Rect.from_dict(data["rect"]),
            dhash=int(data["dhash"]),
            source=data.get("source"),
            confidence=float(conf) if conf is not None else None,
        )


@dataclass(slots=True)
class InspectVisualReceipt:
    capture_id: str
    hwnd: int
    stage: str
    dpi: int
    roi: Rect
    marks: list[VisualMark] = field(default_factory=list)
    compact_text: str = ""
    image_b64: str | None = None
    image_mime: str | None = None
    bytes_used: int = 0
    elapsed_ms: float = 0.0

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> InspectVisualReceipt:
        return cls(
            capture_id=str(data["capture_id"]),
            hwnd=int(data["hwnd"]),
            stage=str(data["stage"]),
            dpi=int(data["dpi"]),
            roi=Rect.from_dict(data["roi"]),
            marks=[VisualMark.from_dict(m) for m in data.get("marks", [])],
            compact_text=str(data.get("compact_text", "")),
            image_b64=data.get("image_b64"),
            image_mime=data.get("image_mime"),
            bytes_used=int(data.get("bytes_used", 0)),
            elapsed_ms=float(data.get("elapsed_ms", 0.0)),
        )


@dataclass(slots=True)
class ChannelResponse:
    channel: str
    ok: bool
    summary: str
    data: Any
    elapsed_ms: float

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ChannelResponse:
        return cls(
            channel=str(data["channel"]),
            ok=bool(data["ok"]),
            summary=str(data.get("summary", "")),
            data=data.get("data"),
            elapsed_ms=float(data.get("elapsed_ms", 0.0)),
        )


@dataclass(slots=True)
class SessionStatus:
    daemon_pid: int
    paused: bool
    active_epoch: int
    active_snapshot_id: str | None
    live_refs: int
    tombstoned_refs: int
    journal_entries: int
    takeover_active: bool = False
    takeover_reason: str | None = None
    takeover_events_count: int = 0
    takeover_episode_count: int = 0
    takeover_events_in_episode: int = 0
    last_freeze_latency_ms: float | None = None
    watched_hwnds: int = 0
    policy_profile: str = "standard"
    worker_pid: int | None = None
    worker_restarts: int = 0
    worker_exhausted: bool = False
    flight_recorder_enabled: bool = False
    flight_events_count: int = 0
    hud_enabled: bool = False
    journal_path: str | None = None
    consent_mode: str = ""
    active_session_rules: int = 0

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> SessionStatus:
        freeze_lat = data.get("last_freeze_latency_ms")
        wpid = data.get("worker_pid")
        return cls(
            daemon_pid=int(data["daemon_pid"]),
            paused=bool(data["paused"]),
            active_epoch=int(data["active_epoch"]),
            active_snapshot_id=data.get("active_snapshot_id"),
            live_refs=int(data["live_refs"]),
            tombstoned_refs=int(data["tombstoned_refs"]),
            journal_entries=int(data["journal_entries"]),
            takeover_active=bool(data.get("takeover_active", False)),
            takeover_reason=data.get("takeover_reason"),
            takeover_events_count=int(data.get("takeover_events_count", 0)),
            takeover_episode_count=int(data.get("takeover_episode_count", 0)),
            takeover_events_in_episode=int(data.get("takeover_events_in_episode", 0)),
            last_freeze_latency_ms=float(freeze_lat) if freeze_lat is not None else None,
            watched_hwnds=int(data.get("watched_hwnds", 0)),
            policy_profile=str(data.get("policy_profile", "standard")),
            worker_pid=int(wpid) if wpid is not None else None,
            worker_restarts=int(data.get("worker_restarts", 0)),
            worker_exhausted=bool(data.get("worker_exhausted", False)),
            flight_recorder_enabled=bool(data.get("flight_recorder_enabled", False)),
            flight_events_count=int(data.get("flight_events_count", 0)),
            hud_enabled=bool(data.get("hud_enabled", False)),
            journal_path=data.get("journal_path"),
            consent_mode=str(data.get("consent_mode", "")),
            active_session_rules=int(data.get("active_session_rules", 0)),
        )


# ---------------------------------------------------------------------------
# Wire normalization helpers (matching crates/wp-core/src/protocol.rs)
# ---------------------------------------------------------------------------


def normalize_target(target: int | str | Mapping[str, Any]) -> dict[str, Any] | str:
    if isinstance(target, bool):
        raise TypeError("target cannot be a bool")
    if isinstance(target, int):
        return {"hwnd": target}
    if isinstance(target, str):
        return {"title_contains": target}
    if isinstance(target, Mapping):
        if target.get("foreground") is True:
            return "foreground"
        if "hwnd" in target and target["hwnd"] is not None:
            return {"hwnd": int(target["hwnd"])}
        if "title_contains" in target and target["title_contains"] is not None:
            return {"title_contains": str(target["title_contains"])}
        raise ValueError("target dict must contain 'hwnd', 'title_contains', or foreground=True")
    raise TypeError(f"unsupported target type: {type(target).__name__}")


def normalize_relative_point(
    rel_point: RelativePoint | Mapping[str, Any] | Sequence[float] | None,
) -> dict[str, Any] | None:
    if rel_point is None:
        return None
    if isinstance(rel_point, RelativePoint):
        return rel_point.to_dict()
    if isinstance(rel_point, Mapping):
        return RelativePoint(
            x_norm=float(rel_point["x_norm"]),
            y_norm=float(rel_point["y_norm"]),
            patch_px=int(rel_point["patch_px"]) if rel_point.get("patch_px") is not None else None,
        ).to_dict()
    if (
        isinstance(rel_point, Sequence)
        and not isinstance(rel_point, (str, bytes))
        and len(rel_point) in (2, 3)
    ):
        px = int(rel_point[2]) if len(rel_point) == 3 and rel_point[2] is not None else None
        return RelativePoint(
            x_norm=float(rel_point[0]),
            y_norm=float(rel_point[1]),
            patch_px=px,
        ).to_dict()
    raise ValueError(
        "rel_point must be RelativePoint, {x_norm, y_norm, patch_px?}, or (x_norm, y_norm[, patch_px])"
    )


def normalize_rect(
    roi: Rect | Mapping[str, Any] | Sequence[int] | None,
) -> dict[str, int] | None:
    if roi is None:
        return None
    if isinstance(roi, Rect):
        return roi.to_dict()
    if isinstance(roi, Mapping):
        return {
            "left": int(roi["left"]),
            "top": int(roi["top"]),
            "right": int(roi["right"]),
            "bottom": int(roi["bottom"]),
        }
    if isinstance(roi, Sequence) and not isinstance(roi, (str, bytes)) and len(roi) == 4:
        return {
            "left": int(roi[0]),
            "top": int(roi[1]),
            "right": int(roi[2]),
            "bottom": int(roi[3]),
        }
    raise ValueError("roi must be Rect, {left, top, right, bottom}, or 4-element sequence")


def normalize_action(
    action: str | Mapping[str, Any],
    text: str | None = None,
    *,
    dx: int | None = None,
    dy: int | None = None,
) -> dict[str, Any]:
    if isinstance(action, Mapping):
        out = dict(action)
        if out.get("type") == "set_value" and "text" not in out:
            if text is None:
                raise ValueError("set_value action requires 'text'")
            out["text"] = text
        return out
    if isinstance(action, str):
        norm = action.strip().lower()
        if norm in ("click", "double_click", "right_click", "middle_click", "focus", "toggle"):
            return {"type": norm}
        if norm == "scroll":
            out_dx = 0 if dx is None else int(dx)
            out_dy = 0 if dy is None else int(dy)
            if out_dx == 0 and out_dy == 0:
                raise ValueError("action='scroll' requires non-zero dx or dy")
            return {"type": "scroll", "dx": out_dx, "dy": out_dy}
        if norm == "set_value":
            if text is None:
                raise ValueError("action='set_value' requires 'text'")
            return {"type": "set_value", "text": text}
        raise ValueError(
            f"unknown action {action!r} (expected click|double_click|right_click|middle_click|focus|toggle|scroll|set_value)"
        )
    raise TypeError(f"unsupported action type: {type(action).__name__}")


def normalize_expect(expect: str | Mapping[str, Any] | None) -> dict[str, Any] | None:
    if expect is None:
        return None
    if isinstance(expect, str):
        return {"kind": expect}
    if isinstance(expect, Mapping):
        return dict(expect)
    raise TypeError(f"unsupported expect type: {type(expect).__name__}")


def normalize_query_filter(filter_kwargs: Mapping[str, Any]) -> dict[str, Any]:
    raw = dict(filter_kwargs)
    nested = raw.pop("filter", None)
    if isinstance(nested, Mapping):
        merged = dict(nested)
        merged.update(raw)
        raw = merged

    if "name" in raw and "name_contains" not in raw:
        raw["name_contains"] = raw.pop("name")
    if "id" in raw and "automation_id" not in raw:
        raw["automation_id"] = raw.pop("id")
    if "interactive" in raw and "interactive_only" not in raw:
        raw["interactive_only"] = raw.pop("interactive")

    allowed = {"role", "name_contains", "automation_id", "interactive_only", "limit"}
    unknown = set(raw.keys()) - allowed
    if unknown:
        raise ValueError(f"unknown query filter field(s): {sorted(unknown)}")

    return {
        "role": raw.get("role"),
        "name_contains": raw.get("name_contains"),
        "automation_id": raw.get("automation_id"),
        "interactive_only": bool(raw.get("interactive_only", False)),
        "limit": int(raw["limit"]) if raw.get("limit") is not None else None,
    }


def normalize_wait_condition(
    condition: str | Mapping[str, Any],
    outer_target: dict[str, Any] | None = None,
) -> dict[str, Any]:
    if isinstance(condition, str):
        return {"kind": condition}
    if not isinstance(condition, Mapping):
        raise TypeError(f"unsupported wait_for condition type: {type(condition).__name__}")

    cond = dict(condition)
    kind = cond.get("kind")
    if kind in ("window_open", "window_closed"):
        if "target" in cond and cond["target"] is not None:
            cond["target"] = normalize_target(cond["target"])
        elif outer_target is not None:
            cond["target"] = outer_target
    if "filter" in cond and isinstance(cond["filter"], Mapping):
        cond["filter"] = normalize_query_filter(cond["filter"])
    return cond


def normalize_batch_step(step: Mapping[str, Any]) -> dict[str, Any]:
    if not isinstance(step, Mapping):
        raise TypeError("each batch step must be a mapping")

    if "act" in step and isinstance(step["act"], Mapping):
        payload = dict(step["act"])
        step_type = "act"
    elif "wait_for" in step and isinstance(step["wait_for"], Mapping):
        payload = dict(step["wait_for"])
        step_type = "wait_for"
    else:
        payload = dict(step)
        step_type = str(payload.get("type", ""))

    if step_type == "act":
        text = payload.pop("text", None)
        action = normalize_action(payload["action"], text=text)
        idempotency_key = payload.get("idempotency_key", payload.get("key"))
        return {
            "type": "act",
            "ref_id": str(payload["ref_id"]),
            "action": action,
            "idempotency_key": idempotency_key,
            "allow_pointer_fallback": bool(payload.get("allow_pointer_fallback", False)),
            "expect": normalize_expect(payload.get("expect")),
            "settle_ms": payload.get("settle_ms"),
            "consent_token": payload.get("consent_token"),
            "force_pointer": bool(payload.get("force_pointer", False)),
        }

    if step_type == "wait_for":
        raw_target = payload.get("target")
        target = normalize_target(raw_target) if raw_target is not None else None
        return {
            "type": "wait_for",
            "target": target,
            "condition": normalize_wait_condition(payload["condition"], outer_target=target),
            "timeout_ms": payload.get("timeout_ms"),
        }

    raise ValueError(f"batch step must have type 'act' or 'wait_for', got {step_type!r}")


_SYS_OP_ALIASES: dict[str, str] = {
    "list_processes": "list_processes",
    "processes": "list_processes",
    "file_stat": "file_stat",
    "stat": "file_stat",
    "read_file_tail": "read_file_tail",
    "tail": "read_file_tail",
    "list_dir": "list_dir",
    "list-dir": "list_dir",
    "ls": "list_dir",
    "write_file_text": "write_file_text",
    "write_file": "write_file_text",
    "write-file": "write_file_text",
    "copy_file": "copy_file",
    "copy-file": "copy_file",
    "cp": "copy_file",
    "move_file": "move_file",
    "move-file": "move_file",
    "mv": "move_file",
    "get_clipboard_text": "get_clipboard_text",
    "clipboard_get": "get_clipboard_text",
    "clipboard-get": "get_clipboard_text",
    "set_clipboard_text": "set_clipboard_text",
    "clipboard_set": "set_clipboard_text",
    "clipboard-set": "set_clipboard_text",
}

_EXCEL_OP_ALIASES: dict[str, str] = {
    "get_workbook_status": "get_workbook_status",
    "status": "get_workbook_status",
    "read_range": "read_range",
    "read": "read_range",
    "write_cell": "write_cell",
    "write-cell": "write_cell",
    "write_range": "write_range",
    "write-range": "write_range",
}

_OFFICE_OP_ALIASES: dict[str, str] = {
    "get_document_status": "get_document_status",
    "status": "get_document_status",
    "read_document_text": "read_document_text",
    "read": "read_document_text",
    "read-text": "read_document_text",
    "replace_text": "replace_text",
    "replace-text": "replace_text",
    "replace": "replace_text",
    "set_slide_text": "set_slide_text",
    "set-slide-text": "set_slide_text",
}

_CDP_OP_ALIASES: dict[str, str] = {
    "list_targets": "list_targets",
    "targets": "list_targets",
    "list_frames": "list_frames",
    "list-frames": "list_frames",
    "frames": "list_frames",
    "observe_dom": "observe_dom",
    "observe": "observe_dom",
    "click_selector": "click_selector",
    "click": "click_selector",
    "set_value_selector": "set_value_selector",
    "set_value": "set_value_selector",
    "set-value": "set_value_selector",
}

_BROWSER_EXT_OP_ALIASES: dict[str, str] = {
    "list_approved_tabs": "list_approved_tabs",
    "list-tabs": "list_approved_tabs",
    "tabs": "list_approved_tabs",
    "observe_dom": "observe_dom",
    "observe-dom": "observe_dom",
    "observe": "observe_dom",
    "click_selector": "click_selector",
    "click-selector": "click_selector",
    "click": "click_selector",
    "set_value_selector": "set_value_selector",
    "set-value-selector": "set_value_selector",
    "set_value": "set_value_selector",
    "set-value": "set_value_selector",
}


def normalize_channel_op(
    channel: str,
    op: str | Mapping[str, Any],
    kwargs: Mapping[str, Any],
    consent_token: str | None = None,
) -> dict[str, Any]:
    norm_channel = channel.strip().lower().replace("-", "_")
    kw = dict(kwargs)
    kw_tok = kw.pop("consent_token", None)

    if isinstance(op, Mapping):
        op_payload = dict(op)
        op_tok = op_payload.pop("consent_token", None)
        op_payload.update(kw)
    else:
        raw_op = op.strip().lower()
        if norm_channel == "sys":
            canonical = _SYS_OP_ALIASES.get(raw_op)
        elif norm_channel == "excel":
            canonical = _EXCEL_OP_ALIASES.get(raw_op)
        elif norm_channel == "office":
            canonical = _OFFICE_OP_ALIASES.get(raw_op)
        elif norm_channel == "cdp":
            canonical = _CDP_OP_ALIASES.get(raw_op)
        elif norm_channel == "browser_ext":
            canonical = _BROWSER_EXT_OP_ALIASES.get(raw_op)
        else:
            raise ValueError(f"unsupported channel: {channel!r}")

        if canonical is None:
            raise ValueError(f"unknown {norm_channel} op: {op!r}")

        op_payload = {"op": canonical}
        op_payload.update(kw)
        op_tok = None

    tok = consent_token if consent_token is not None else (kw_tok if kw_tok is not None else op_tok)
    params: dict[str, Any] = {"channel": norm_channel, "op": op_payload}
    if tok is not None:
        params["consent_token"] = str(tok)
    return params
