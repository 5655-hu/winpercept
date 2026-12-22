"""Model-agnostic autonomous closed-loop planner harness & multi-step failure recovery.

Lives strictly in the optional Python SDK layer (never inside `wp-core` or `winpercept.exe`)
so the core WinPercept runtime remains 100% model-agnostic (`V4`).

Handles WinPercept's structured `ErrorDisposition` contract without bypassing safety gates:
- `reobserve_required` -> bounded re-observe + fresh target resolution;
- `fallback_visual` -> bounded `v1_ocr` -> `v2_som` escalation (or explicit pointer fallback);
- `safe_retry` -> bounded retry with backoff;
- `inspect_before_retry` -> never blindly retries non-idempotent ops; verifies state first;
- `need_user_approval` -> invokes explicit `consent_handler` callback; halts if declined/absent;
- `user_takeover` -> pauses immediately without fighting the human operator.
"""

from __future__ import annotations

import asyncio
import re
import time
from dataclasses import dataclass, field
from typing import Any, Awaitable, Callable, Protocol

from .types import ActionReceipt, InspectVisualReceipt, ObserveReceipt, WinPerceptError

EXPECTED_CONSENT_RE = re.compile(r"expected_consent_token=([^\s\"']+)")


def extract_expected_consent_token(details: str | None, message: str | None = None) -> str | None:
    for src in (details or "", message or ""):
        m = EXPECTED_CONSENT_RE.search(src)
        if m:
            return m.group(1)
    return None


@dataclass(slots=True)
class ConsentChallenge:
    step_name: str
    code: str
    message: str
    expected_token: str | None
    attempt: int


@dataclass(slots=True)
class RecoveryPolicy:
    max_reobserves: int = 3
    max_visual_escalations: int = 2
    max_safe_retries: int = 2
    retry_backoff_s: float = 0.08
    allow_pointer_fallback_on_unsupported: bool = False
    consent_handler: Callable[[ConsentChallenge], str | None | Awaitable[str | None]] | None = None
    takeover_handler: Callable[[str], bool | Awaitable[bool]] | None = None


@dataclass(slots=True)
class StepTelemetry:
    name: str
    status: str  # verified | accepted_unverified | recovered | needs_human | paused_takeover | failed
    attempts: int = 0
    recoveries: int = 0
    visual_escalations: int = 0
    consent_barriers: int = 0
    takeover_pauses: int = 0
    bytes_observed: int = 0
    elapsed_ms: float = 0.0
    last_error_code: str | None = None
    last_disposition: str | None = None
    detail: str = ""


@dataclass(slots=True)
class LoopRunReport:
    ok: bool
    status: str  # completed | needs_human | paused_takeover | failed
    steps: list[StepTelemetry] = field(default_factory=list)
    total_attempts: int = 0
    total_recoveries: int = 0
    total_visual_escalations: int = 0
    total_consent_barriers: int = 0
    total_takeover_pauses: int = 0
    total_bytes_observed: int = 0
    total_elapsed_ms: float = 0.0

    @property
    def est_tokens(self) -> int:
        # Rough model-agnostic byte->token proxy for ablation reports (1 tok ~= 4 UTF-8 B).
        return max(0, (self.total_bytes_observed + 3) // 4)


@dataclass(slots=True)
class StepOutcome:
    """Result returned by a single planner step execution."""

    status: str  # verified | accepted_unverified | refused | needs_human | paused_takeover | failed
    error_code: str | None = None
    disposition: str | None = None
    message: str = ""
    details: str | None = None
    bytes_observed: int = 0
    receipt: ActionReceipt | ObserveReceipt | InspectVisualReceipt | Any = None

    @classmethod
    def from_action_receipt(cls, receipt: ActionReceipt, *, bytes_observed: int = 0) -> StepOutcome:
        if receipt.status == "refused":
            err = receipt.error
            return cls(
                status="refused",
                error_code=err.code if err else "REFUSED",
                disposition=err.disposition if err else "reobserve_required",
                message=err.message if err else receipt.detail,
                details=err.details if err else None,
                bytes_observed=bytes_observed,
                receipt=receipt,
            )
        return cls(
            status=receipt.status,
            message=receipt.detail,
            bytes_observed=bytes_observed,
            receipt=receipt,
        )

    @classmethod
    def from_error(cls, exc: WinPerceptError, *, bytes_observed: int = 0) -> StepOutcome:
        return cls(
            status="refused",
            error_code=exc.code,
            disposition=exc.disposition,
            message=exc.message,
            details=exc.details,
            bytes_observed=bytes_observed,
        )


@dataclass(slots=True)
class StepContext:
    attempt: int
    consent_token: str | None = None
    use_pointer_fallback: bool = False
    visual_stage: str | None = None
    reobserve_count: int = 0
    recovery_reason: str | None = None


class PlannedStep(Protocol):
    name: str

    async def execute(self, ctx: StepContext) -> StepOutcome: ...

    async def reobserve(self) -> int: ...

    async def verify_after_uncertain(self) -> bool: ...


async def _maybe_await(value: Any) -> Any:
    if asyncio.iscoroutine(value) or isinstance(value, Awaitable):
        return await value
    return value


class AutonomousRunner:
    """Closed-loop autonomous executor applying WinPercept's `ErrorDisposition` recovery rules."""

    def __init__(self, policy: RecoveryPolicy | None = None) -> None:
        self.policy = policy or RecoveryPolicy()

    async def run_step(self, step: PlannedStep) -> StepTelemetry:
        t0 = time.perf_counter()
        tel = StepTelemetry(name=step.name, status="failed")
        ctx = StepContext(attempt=0)
        reobserves = 0
        escalations = 0
        retries = 0
        max_total_attempts = (
            1
            + self.policy.max_reobserves
            + self.policy.max_visual_escalations
            + self.policy.max_safe_retries
            + 2
        )

        while ctx.attempt < max_total_attempts:
            ctx.attempt += 1
            tel.attempts += 1
            try:
                outcome = await step.execute(ctx)
            except WinPerceptError as exc:
                outcome = StepOutcome.from_error(exc)
            tel.bytes_observed += max(0, outcome.bytes_observed)

            if outcome.status in ("verified", "accepted_unverified"):
                if outcome.status == "accepted_unverified":
                    if await step.verify_after_uncertain():
                        tel.status = "recovered" if tel.recoveries > 0 else "verified"
                        tel.detail = outcome.message or "verified_by_post_check"
                        tel.elapsed_ms = (time.perf_counter() - t0) * 1000.0
                        return tel
                tel.status = "recovered" if (tel.recoveries > 0 and outcome.status == "verified") else outcome.status
                tel.detail = outcome.message
                tel.elapsed_ms = (time.perf_counter() - t0) * 1000.0
                return tel

            disp = (outcome.disposition or "").strip().lower()
            tel.last_error_code = outcome.error_code
            tel.last_disposition = disp or None
            tel.detail = outcome.message

            if disp == "user_takeover" or outcome.error_code == "USER_TAKEOVER_ACTIVE":
                tel.takeover_pauses += 1
                if self.policy.takeover_handler is not None:
                    resumed = bool(await _maybe_await(self.policy.takeover_handler(outcome.message)))
                    if resumed:
                        tel.recoveries += 1
                        ctx.recovery_reason = "takeover_resumed"
                        continue
                tel.status = "paused_takeover"
                tel.elapsed_ms = (time.perf_counter() - t0) * 1000.0
                return tel

            if disp == "need_user_approval" or outcome.error_code == "CONSENT_REQUIRED":
                tel.consent_barriers += 1
                tok = extract_expected_consent_token(outcome.details, outcome.message)
                if self.policy.consent_handler is not None and ctx.consent_token is None:
                    challenge = ConsentChallenge(
                        step_name=step.name,
                        code=outcome.error_code or "CONSENT_REQUIRED",
                        message=outcome.message,
                        expected_token=tok,
                        attempt=ctx.attempt,
                    )
                    approved = await _maybe_await(self.policy.consent_handler(challenge))
                    if approved:
                        ctx.consent_token = str(approved)
                        tel.recoveries += 1
                        ctx.recovery_reason = "consent_approved"
                        continue
                tel.status = "needs_human"
                tel.elapsed_ms = (time.perf_counter() - t0) * 1000.0
                return tel

            if disp == "inspect_before_retry":
                if await step.verify_after_uncertain():
                    tel.recoveries += 1
                    tel.status = "recovered"
                    tel.detail = "state_already_applied_on_inspect"
                    tel.elapsed_ms = (time.perf_counter() - t0) * 1000.0
                    return tel
                tel.status = "needs_human"
                tel.elapsed_ms = (time.perf_counter() - t0) * 1000.0
                return tel

            if disp == "reobserve_required" and reobserves < self.policy.max_reobserves:
                reobserves += 1
                ctx.reobserve_count = reobserves
                tel.recoveries += 1
                tel.bytes_observed += max(0, await step.reobserve())
                ctx.consent_token = None
                ctx.recovery_reason = f"reobserve:{outcome.error_code}"
                continue

            if disp == "fallback_visual" and escalations < self.policy.max_visual_escalations:
                escalations += 1
                tel.visual_escalations += 1
                tel.recoveries += 1
                if (
                    outcome.error_code == "ACTION_UNSUPPORTED"
                    and self.policy.allow_pointer_fallback_on_unsupported
                    and not ctx.use_pointer_fallback
                ):
                    ctx.use_pointer_fallback = True
                    ctx.recovery_reason = "pointer_fallback"
                else:
                    ctx.visual_stage = "v1_ocr" if ctx.visual_stage is None else "v2_som"
                    ctx.recovery_reason = f"visual_escalate:{ctx.visual_stage}"
                continue

            if disp == "safe_retry" and retries < self.policy.max_safe_retries:
                retries += 1
                tel.recoveries += 1
                ctx.recovery_reason = f"safe_retry:{retries}"
                if self.policy.retry_backoff_s > 0:
                    await asyncio.sleep(self.policy.retry_backoff_s * retries)
                continue

            tel.status = "failed"
            tel.elapsed_ms = (time.perf_counter() - t0) * 1000.0
            return tel

        tel.status = "failed"
        tel.detail = tel.detail or "recovery_budget_exhausted"
        tel.elapsed_ms = (time.perf_counter() - t0) * 1000.0
        return tel

    async def run_plan(self, steps: list[PlannedStep]) -> LoopRunReport:
        report = LoopRunReport(ok=True, status="completed")
        t0 = time.perf_counter()
        for step in steps:
            tel = await self.run_step(step)
            report.steps.append(tel)
            report.total_attempts += tel.attempts
            report.total_recoveries += tel.recoveries
            report.total_visual_escalations += tel.visual_escalations
            report.total_consent_barriers += tel.consent_barriers
            report.total_takeover_pauses += tel.takeover_pauses
            report.total_bytes_observed += tel.bytes_observed
            if tel.status in ("needs_human", "paused_takeover", "failed"):
                report.ok = False
                report.status = tel.status
                break
        report.total_elapsed_ms = (time.perf_counter() - t0) * 1000.0
        return report
