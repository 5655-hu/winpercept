"""Verified JSON Playbook Replay runner for WinPercept (zero-dep stdlib).

Runs repeated desktop workflows locally with zero LLM thinking round-trips while
keeping 100% of WinPercept's G1-G7 safety gates, fail-closed consent/takeover
guards, and bounded re-observe recovery intact.

Usage:
    python -m winpercept.playbook validate task.json
    python -m winpercept.playbook run task.json --auto-spawn --json
"""

from __future__ import annotations

import argparse
import asyncio
from dataclasses import dataclass, field
import json
from pathlib import Path
import sys
import time
from typing import Any, Awaitable, Callable, Mapping

from .client import WinPerceptClient
from .planner import (
    ConsentChallenge,
    RecoveryPolicy,
    extract_expected_consent_token,
)
from .types import (
    ActionReceipt,
    BatchReceipt,
    ChannelResponse,
    ObserveReceipt,
    WaitForReceipt,
    WinPerceptError,
    normalize_action,
    normalize_expect,
    normalize_wait_condition,
)

SUPPORTED_CHANNELS = {
    "sys": "channel_sys",
    "excel": "channel_excel",
    "excel_com": "channel_excel",
    "office": "channel_office",
    "office_com": "channel_office",
    "cdp": "channel_cdp",
    "browser_ext": "channel_browser_ext",
}


async def _maybe_await(val: Any) -> Any:
    if asyncio.iscoroutine(val) or isinstance(val, Awaitable):
        return await val
    return val


@dataclass(slots=True)
class ControlSelector:
    """Stable UIA selector mapped to a live `ref_id` via `query` after `observe`."""

    automation_id: str | None = None
    role: str | None = None
    name_contains: str | None = None
    interactive_only: bool = True
    index: int = 0

    def to_query_kwargs(self) -> dict[str, Any]:
        kw: dict[str, Any] = {
            "interactive_only": bool(self.interactive_only),
            "limit": max(5, self.index + 1),
        }
        if self.automation_id:
            kw["automation_id"] = self.automation_id
        if self.role:
            kw["role"] = self.role
        if self.name_contains:
            kw["name_contains"] = self.name_contains
        return kw

    def to_dict(self) -> dict[str, Any]:
        out: dict[str, Any] = {"interactive_only": self.interactive_only}
        if self.automation_id is not None:
            out["automation_id"] = self.automation_id
        if self.role is not None:
            out["role"] = self.role
        if self.name_contains is not None:
            out["name_contains"] = self.name_contains
        if self.index != 0:
            out["index"] = self.index
        return out

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> ControlSelector:
        return cls(
            automation_id=str(data["automation_id"]) if data.get("automation_id") else None,
            role=str(data["role"]) if data.get("role") else None,
            name_contains=str(data["name_contains"]) if data.get("name_contains") else None,
            interactive_only=bool(data.get("interactive_only", True)),
            index=int(data.get("index", 0)),
        )

    def has_criterion(self) -> bool:
        return bool(self.automation_id or self.role or self.name_contains)


@dataclass(slots=True)
class PlaybookStep:
    """Single deterministic step inside a reusable JSON Playbook."""

    kind: str = "act"  # act | wait_for | channel
    name: str = ""
    selector: ControlSelector | None = None
    action: str | Mapping[str, Any] = "click"
    text: str | None = None
    dx: int | None = None
    dy: int | None = None
    expect: str | Mapping[str, Any] | None = None
    settle_ms: int | None = None
    allow_pointer_fallback: bool = False
    force_pointer: bool = False
    idempotency_key: str | None = None
    condition: str | Mapping[str, Any] | None = None
    timeout_ms: int = 3000
    channel: str | None = None
    op: str | Mapping[str, Any] | None = None
    op_kwargs: dict[str, Any] = field(default_factory=dict)

    def to_dict(self) -> dict[str, Any]:
        out: dict[str, Any] = {"kind": self.kind}
        if self.name:
            out["name"] = self.name
        if self.kind == "act":
            if self.selector is not None:
                out["selector"] = self.selector.to_dict()
            out["action"] = self.action
            if self.text is not None:
                out["text"] = self.text
            if self.dx is not None:
                out["dx"] = self.dx
            if self.dy is not None:
                out["dy"] = self.dy
            if self.expect is not None:
                out["expect"] = self.expect
            if self.settle_ms is not None:
                out["settle_ms"] = self.settle_ms
            if self.allow_pointer_fallback:
                out["allow_pointer_fallback"] = True
            if self.force_pointer:
                out["force_pointer"] = True
            if self.idempotency_key is not None:
                out["idempotency_key"] = self.idempotency_key
        elif self.kind == "wait_for":
            if self.selector is not None:
                out["selector"] = self.selector.to_dict()
            out["condition"] = self.condition
            out["timeout_ms"] = self.timeout_ms
        elif self.kind == "channel":
            out["channel"] = self.channel
            out["op"] = self.op
            if self.op_kwargs:
                out["op_kwargs"] = dict(self.op_kwargs)
        return out

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> PlaybookStep:
        kind = str(data.get("kind") or data.get("type") or "act").strip().lower()
        sel_raw = data.get("selector")
        selector = ControlSelector.from_dict(sel_raw) if isinstance(sel_raw, Mapping) else None
        op_kw = data.get("op_kwargs")
        return cls(
            kind=kind,
            name=str(data.get("name") or ""),
            selector=selector,
            action=data.get("action", "click"),
            text=str(data["text"]) if data.get("text") is not None else None,
            dx=int(data["dx"]) if data.get("dx") is not None else None,
            dy=int(data["dy"]) if data.get("dy") is not None else None,
            expect=data.get("expect"),
            settle_ms=int(data["settle_ms"]) if data.get("settle_ms") is not None else None,
            allow_pointer_fallback=bool(data.get("allow_pointer_fallback", False)),
            force_pointer=bool(data.get("force_pointer", False)),
            idempotency_key=(
                str(data["idempotency_key"]) if data.get("idempotency_key") is not None else None
            ),
            condition=data.get("condition"),
            timeout_ms=int(data.get("timeout_ms", 3000)),
            channel=str(data["channel"]).strip().lower() if data.get("channel") is not None else None,
            op=data.get("op"),
            op_kwargs=dict(op_kw) if isinstance(op_kw, Mapping) else {},
        )


@dataclass(slots=True)
class Playbook:
    """Reusable verified task definition saved as portable JSON."""

    name: str
    target: int | str | Mapping[str, Any]
    steps: list[PlaybookStep]
    skip_delta: bool = True
    max_batch_steps: int = 20
    version: int = 1

    def validate(self) -> list[str]:
        errs: list[str] = []
        if not self.name.strip():
            errs.append("playbook 'name' must be non-empty")
        if not self.steps:
            errs.append("playbook 'steps' must contain at least one step")
        if not (1 <= self.max_batch_steps <= 20):
            errs.append("playbook 'max_batch_steps' must be within 1..=20")
        for idx, step in enumerate(self.steps):
            label = step.name or f"step[{idx}]"
            if step.kind == "act":
                if step.selector is None or not step.selector.has_criterion():
                    errs.append(f"{label}: 'act' requires selector with automation_id/role/name_contains")
            elif step.kind == "wait_for":
                if step.condition is None:
                    errs.append(f"{label}: 'wait_for' requires 'condition'")
            elif step.kind == "channel":
                if step.channel not in SUPPORTED_CHANNELS:
                    errs.append(f"{label}: unsupported channel {step.channel!r}")
                if step.op is None:
                    errs.append(f"{label}: 'channel' requires 'op'")
            else:
                errs.append(f"{label}: unknown step kind {step.kind!r}")
        return errs

    def to_dict(self) -> dict[str, Any]:
        return {
            "version": self.version,
            "name": self.name,
            "target": self.target,
            "skip_delta": self.skip_delta,
            "max_batch_steps": self.max_batch_steps,
            "steps": [s.to_dict() for s in self.steps],
        }

    def to_json(self, indent: int = 2) -> str:
        return json.dumps(self.to_dict(), indent=indent, ensure_ascii=False)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> Playbook:
        raw_steps = data.get("steps")
        if not isinstance(raw_steps, list):
            raise ValueError("playbook requires 'steps' list")
        return cls(
            name=str(data.get("name") or ""),
            target=data["target"],
            steps=[PlaybookStep.from_dict(s) for s in raw_steps],
            skip_delta=bool(data.get("skip_delta", True)),
            max_batch_steps=int(data.get("max_batch_steps", 20)),
            version=int(data.get("version", 1)),
        )

    @classmethod
    def from_json(cls, raw: str) -> Playbook:
        parsed = json.loads(raw)
        if not isinstance(parsed, Mapping):
            raise ValueError("playbook JSON root must be an object")
        return cls.from_dict(parsed)

    @classmethod
    def load(cls, path: str | Path) -> Playbook:
        return cls.from_json(Path(path).read_text(encoding="utf-8"))

    def save(self, path: str | Path) -> None:
        out = Path(path)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(self.to_json() + "\n", encoding="utf-8")


@dataclass(slots=True)
class PlaybookReport:
    """Telemetry summary returned by `PlaybookRunner.run`."""

    ok: bool
    status: str  # completed | needs_human | paused_takeover | failed
    playbook_name: str
    total_steps: int
    completed_steps: int = 0
    batch_calls: int = 0
    reobserves: int = 0
    recoveries: int = 0
    consent_barriers: int = 0
    takeover_pauses: int = 0
    total_bytes_observed: int = 0
    elapsed_ms: float = 0.0
    step_statuses: list[str] = field(default_factory=list)
    failed_step_index: int | None = None
    error_code: str | None = None
    error_message: str | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "ok": self.ok,
            "status": self.status,
            "playbook_name": self.playbook_name,
            "total_steps": self.total_steps,
            "completed_steps": self.completed_steps,
            "batch_calls": self.batch_calls,
            "reobserves": self.reobserves,
            "recoveries": self.recoveries,
            "consent_barriers": self.consent_barriers,
            "takeover_pauses": self.takeover_pauses,
            "total_bytes_observed": self.total_bytes_observed,
            "elapsed_ms": round(self.elapsed_ms, 2),
            "step_statuses": list(self.step_statuses),
            "failed_step_index": self.failed_step_index,
            "error_code": self.error_code,
            "error_message": self.error_message,
        }


def _extract_receipt_status(sr: Any) -> tuple[str, Any]:
    if hasattr(sr, "receipt"):
        rec = sr.receipt
    elif isinstance(sr, Mapping):
        rec = sr.get("receipt", sr)
    else:
        rec = sr
    if isinstance(rec, ActionReceipt):
        return rec.status, rec.error
    if isinstance(rec, WaitForReceipt):
        return ("verified" if rec.satisfied else "refused"), rec.error
    if isinstance(rec, Mapping):
        if "satisfied" in rec:
            return ("verified" if rec.get("satisfied") else "refused"), rec.get("error")
        return str(rec.get("status") or "failed"), rec.get("error")
    return "failed", None


def _err_fields(err: Any) -> tuple[str | None, str | None, str | None, str | None]:
    if err is None:
        return None, None, None, None
    if isinstance(err, WinPerceptError):
        return err.code, err.disposition, err.message, err.details
    if isinstance(err, Mapping):
        return (
            str(err["code"]) if err.get("code") is not None else None,
            str(err["disposition"]) if err.get("disposition") is not None else None,
            str(err["message"]) if err.get("message") is not None else None,
            str(err["details"]) if err.get("details") is not None else None,
        )
    return (
        getattr(err, "code", None),
        getattr(err, "disposition", None),
        getattr(err, "message", None),
        getattr(err, "details", None),
    )


class PlaybookRunner:
    """Lossless auto-batching replay executor with bounded `reobserve` recovery."""

    def __init__(self, client: Any, policy: RecoveryPolicy | None = None) -> None:
        self.client = client
        self.policy = policy or RecoveryPolicy()

    async def _observe_full(self, target: Any, report: PlaybookReport) -> ObserveReceipt:
        obs = await self.client.observe(target, mode="full")
        report.total_bytes_observed += max(0, int(getattr(obs, "bytes_used", 0)))
        return obs

    async def _resolve_selector(
        self,
        snapshot_id: str | None,
        selector: ControlSelector,
    ) -> str | None:
        q = await self.client.query(snapshot_id=snapshot_id, **selector.to_query_kwargs())
        refs = getattr(q, "ref_ids", None) or []
        if selector.index < len(refs):
            return str(refs[selector.index])
        return None

    def _build_batch_step(
        self,
        step: PlaybookStep,
        ref_id: str | None,
        target: Any,
        consent_token: str | None,
    ) -> dict[str, Any]:
        if step.kind == "act":
            payload: dict[str, Any] = {
                "type": "act",
                "ref_id": str(ref_id),
                "action": normalize_action(step.action, text=step.text, dx=step.dx, dy=step.dy),
                "allow_pointer_fallback": bool(step.allow_pointer_fallback),
                "force_pointer": bool(step.force_pointer),
            }
            if step.expect is not None:
                payload["expect"] = normalize_expect(step.expect)
            if step.settle_ms is not None:
                payload["settle_ms"] = int(step.settle_ms)
            if step.idempotency_key is not None:
                payload["idempotency_key"] = step.idempotency_key
            if consent_token is not None:
                payload["consent_token"] = consent_token
            return payload

        cond = normalize_wait_condition(step.condition or {}, outer_target=target)
        if ref_id is not None and isinstance(cond, dict) and "ref_id" not in cond:
            cond["ref_id"] = str(ref_id)
        return {
            "type": "wait_for",
            "target": target if isinstance(target, Mapping) else {"hwnd": target} if isinstance(target, int) else {"title_contains": target},
            "condition": cond,
            "timeout_ms": int(step.timeout_ms),
        }

    async def run(self, playbook: Playbook) -> PlaybookReport:
        errs = playbook.validate()
        if errs:
            raise ValueError("Invalid playbook: " + "; ".join(errs))

        t0 = time.perf_counter()
        report = PlaybookReport(
            ok=True,
            status="completed",
            playbook_name=playbook.name,
            total_steps=len(playbook.steps),
        )

        snapshot_id: str | None = None
        needs_initial_obs = any(s.kind == "act" or s.selector is not None for s in playbook.steps)
        reobserves_used = 0
        retries_used = 0
        consent_tokens: dict[int, str] = {}

        try:
            if needs_initial_obs:
                obs = await self._observe_full(playbook.target, report)
                snapshot_id = obs.snapshot_id

            idx = 0
            while idx < len(playbook.steps):
                step = playbook.steps[idx]

                if step.kind == "channel":
                    method_name = SUPPORTED_CHANNELS[step.channel or ""]
                    method = getattr(self.client, method_name)
                    try:
                        resp: ChannelResponse = await method(
                            step.op,
                            consent_token=consent_tokens.get(idx),
                            **step.op_kwargs,
                        )
                        _ = resp
                        report.completed_steps += 1
                        report.step_statuses.append("verified")
                        idx += 1
                        retries_used = 0
                        continue
                    except WinPerceptError as exc:
                        handled, new_status = await self._handle_error(
                            idx,
                            step,
                            exc.code,
                            exc.disposition,
                            exc.message,
                            exc.details,
                            playbook,
                            report,
                            consent_tokens,
                            reobserves_used,
                            retries_used,
                        )
                        if handled == "retry_consent":
                            continue
                        if handled == "retry_reobserve":
                            reobserves_used += 1
                            obs = await self._observe_full(playbook.target, report)
                            snapshot_id = obs.snapshot_id
                            continue
                        if handled == "retry_safe":
                            retries_used += 1
                            continue
                        return self._finish_failure(
                            report, new_status, idx, exc.code, exc.message, t0
                        )

                # Gather contiguous UIA steps whose selectors resolve right now (auto-batching).
                batch_payloads: list[dict[str, Any]] = []
                batch_indices: list[int] = []
                j = idx
                while j < len(playbook.steps) and len(batch_payloads) < playbook.max_batch_steps:
                    cand = playbook.steps[j]
                    if cand.kind == "channel":
                        break
                    resolved_ref: str | None = None
                    if cand.selector is not None:
                        resolved_ref = await self._resolve_selector(snapshot_id, cand.selector)
                        if resolved_ref is None:
                            # If we already queued earlier steps, execute them first so they can reveal this control.
                            if batch_payloads:
                                break
                            # Otherwise trigger bounded re-observe recovery.
                            if reobserves_used < self.policy.max_reobserves:
                                reobserves_used += 1
                                report.reobserves += 1
                                report.recoveries += 1
                                obs = await self._observe_full(playbook.target, report)
                                snapshot_id = obs.snapshot_id
                                resolved_ref = await self._resolve_selector(snapshot_id, cand.selector)
                            if resolved_ref is None:
                                return self._finish_failure(
                                    report,
                                    "failed",
                                    j,
                                    "REF_NOT_FOUND",
                                    f"selector did not match any control for step {cand.name or j}",
                                    t0,
                                )
                    batch_payloads.append(
                        self._build_batch_step(
                            cand, resolved_ref, playbook.target, consent_tokens.get(j)
                        )
                    )
                    batch_indices.append(j)
                    j += 1

                if not batch_payloads:
                    continue

                report.batch_calls += 1
                try:
                    brec: BatchReceipt = await self.client.batch(
                        batch_payloads,
                        stop_on_error=True,
                        max_steps=playbook.max_batch_steps,
                        skip_delta=playbook.skip_delta,
                    )
                except WinPerceptError as exc:
                    handled, new_status = await self._handle_error(
                        idx,
                        playbook.steps[idx],
                        exc.code,
                        exc.disposition,
                        exc.message,
                        exc.details,
                        playbook,
                        report,
                        consent_tokens,
                        reobserves_used,
                        retries_used,
                    )
                    if handled == "retry_consent":
                        continue
                    if handled == "retry_reobserve":
                        reobserves_used += 1
                        obs = await self._observe_full(playbook.target, report)
                        snapshot_id = obs.snapshot_id
                        continue
                    if handled == "retry_safe":
                        retries_used += 1
                        continue
                    return self._finish_failure(report, new_status, idx, exc.code, exc.message, t0)

                failed_local = brec.failed_step_index
                if failed_local is None and brec.status in ("verified", "accepted_unverified"):
                    for sr in brec.step_results:
                        st, _ = _extract_receipt_status(sr)
                        report.step_statuses.append(st)
                    report.completed_steps += len(batch_indices)
                    idx += len(batch_indices)
                    retries_used = 0
                    continue

                # Record steps completed strictly before the failed step so we never re-run them.
                done_before = failed_local if failed_local is not None else brec.completed_steps
                for sr in brec.step_results[:done_before]:
                    st, _ = _extract_receipt_status(sr)
                    report.step_statuses.append(st)
                report.completed_steps += done_before
                fail_idx = idx + done_before

                # Pull error details from the failed step receipt or top-level batch receipt.
                err_obj = brec.error
                if (
                    failed_local is not None
                    and failed_local < len(brec.step_results)
                    and err_obj is None
                ):
                    _, err_obj = _extract_receipt_status(brec.step_results[failed_local])
                code, disp, msg, details = _err_fields(err_obj)

                handled, new_status = await self._handle_error(
                    fail_idx,
                    playbook.steps[fail_idx],
                    code,
                    disp,
                    msg or "batch step refused",
                    details,
                    playbook,
                    report,
                    consent_tokens,
                    reobserves_used,
                    retries_used,
                )
                idx = fail_idx
                if handled == "retry_consent":
                    continue
                if handled == "retry_reobserve":
                    reobserves_used += 1
                    obs = await self._observe_full(playbook.target, report)
                    snapshot_id = obs.snapshot_id
                    continue
                if handled == "retry_safe":
                    retries_used += 1
                    continue
                return self._finish_failure(
                    report, new_status, fail_idx, code, msg or "batch step refused", t0
                )

            report.elapsed_ms = (time.perf_counter() - t0) * 1000.0
            return report
        except WinPerceptError as exc:
            return self._finish_failure(report, "failed", report.completed_steps, exc.code, exc.message, t0)

    async def _handle_error(
        self,
        step_idx: int,
        step: PlaybookStep,
        code: str | None,
        disp: str | None,
        message: str,
        details: str | None,
        playbook: Playbook,
        report: PlaybookReport,
        consent_tokens: dict[int, str],
        reobserves_used: int,
        retries_used: int,
    ) -> tuple[str, str]:
        _ = playbook
        disp_l = (disp or "").strip().lower()
        if disp_l == "user_takeover" or code == "USER_TAKEOVER_ACTIVE":
            report.takeover_pauses += 1
            if self.policy.takeover_handler is not None:
                resumed = bool(await _maybe_await(self.policy.takeover_handler(message)))
                if resumed:
                    report.recoveries += 1
                    return "retry_reobserve", ""
            return "halt", "paused_takeover"

        if disp_l == "need_user_approval" or code == "CONSENT_REQUIRED":
            report.consent_barriers += 1
            if self.policy.consent_handler is not None and step_idx not in consent_tokens:
                tok = extract_expected_consent_token(details, message)
                challenge = ConsentChallenge(
                    step_name=step.name or f"step[{step_idx}]",
                    code=code or "CONSENT_REQUIRED",
                    message=message,
                    expected_token=tok,
                    attempt=1,
                )
                approved = await _maybe_await(self.policy.consent_handler(challenge))
                if approved:
                    consent_tokens[step_idx] = str(approved)
                    report.recoveries += 1
                    return "retry_consent", ""
            return "halt", "needs_human"

        if disp_l == "inspect_before_retry":
            return "halt", "needs_human"

        if disp_l == "reobserve_required" and reobserves_used < self.policy.max_reobserves:
            report.reobserves += 1
            report.recoveries += 1
            return "retry_reobserve", ""

        if disp_l == "safe_retry" and retries_used < self.policy.max_safe_retries:
            report.recoveries += 1
            if self.policy.retry_backoff_s > 0:
                await asyncio.sleep(self.policy.retry_backoff_s * (retries_used + 1))
            return "retry_safe", ""

        return "halt", "failed"

    @staticmethod
    def _finish_failure(
        report: PlaybookReport,
        status: str,
        failed_idx: int,
        code: str | None,
        message: str,
        t0: float,
    ) -> PlaybookReport:
        report.ok = False
        report.status = status
        report.failed_step_index = failed_idx
        report.error_code = code
        report.error_message = message
        report.elapsed_ms = (time.perf_counter() - t0) * 1000.0
        return report


def _cli_main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="WinPercept Verified Playbook Replay CLI")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p_val = sub.add_parser("validate", help="Validate a JSON playbook file")
    p_val.add_argument("file", help="Path to playbook JSON file")

    p_run = sub.add_parser("run", help="Run a JSON playbook against wp-daemon")
    p_run.add_argument("file", help="Path to playbook JSON file")
    p_run.add_argument("--pipe", default=None, help="Named Pipe path override")
    p_run.add_argument("--exe", default=None, help="winpercept.exe path override")
    p_run.add_argument("--auto-spawn", action="store_true", help="Auto-spawn wp-daemon if absent")
    p_run.add_argument("--json", action="store_true", help="Emit JSON report")

    args = ap.parse_args(argv)
    pb = Playbook.load(args.file)
    errs = pb.validate()
    if args.cmd == "validate":
        if errs:
            print(json.dumps({"ok": False, "errors": errs}, ensure_ascii=False))
            return 1
        print(json.dumps({"ok": True, "name": pb.name, "steps": len(pb.steps)}, ensure_ascii=False))
        return 0

    if errs:
        print(json.dumps({"ok": False, "errors": errs}, ensure_ascii=False), file=sys.stderr)
        return 2

    async def _exec() -> PlaybookReport:
        async with WinPerceptClient(
            pipe_name=args.pipe,
            exe_path=args.exe,
            auto_spawn=bool(args.auto_spawn),
        ) as client:
            runner = PlaybookRunner(client)
            return await runner.run(pb)

    rep = asyncio.run(_exec())
    if args.json:
        print(json.dumps(rep.to_dict(), indent=2, ensure_ascii=False))
    else:
        print(
            f"playbook={rep.playbook_name} status={rep.status} "
            f"completed={rep.completed_steps}/{rep.total_steps} "
            f"batches={rep.batch_calls} recoveries={rep.recoveries} elapsed_ms={rep.elapsed_ms:.1f}"
        )
    return 0 if rep.ok else 1


if __name__ == "__main__":
    raise SystemExit(_cli_main())
