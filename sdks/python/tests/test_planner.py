"""Unit tests for the model-agnostic AutonomousRunner & ErrorDisposition recovery rules."""

from __future__ import annotations

import asyncio
import sys
import unittest
from pathlib import Path

SDK_ROOT = Path(__file__).resolve().parents[1]
if str(SDK_ROOT) not in sys.path:
    sys.path.insert(0, str(SDK_ROOT))

from winpercept.planner import (
    AutonomousRunner,
    ConsentChallenge,
    RecoveryPolicy,
    StepContext,
    StepOutcome,
    extract_expected_consent_token,
)


class _StubStep:
    def __init__(
        self,
        name: str,
        outcomes: list[StepOutcome],
        *,
        reobserve_bytes: int = 120,
        verify_ok: bool = False,
    ) -> None:
        self.name = name
        self._outcomes = list(outcomes)
        self.reobserve_bytes = reobserve_bytes
        self.verify_ok = verify_ok
        self.reobserve_calls = 0
        self.contexts: list[StepContext] = []

    async def execute(self, ctx: StepContext) -> StepOutcome:
        self.contexts.append(
            StepContext(
                attempt=ctx.attempt,
                consent_token=ctx.consent_token,
                use_pointer_fallback=ctx.use_pointer_fallback,
                visual_stage=ctx.visual_stage,
                reobserve_count=ctx.reobserve_count,
                recovery_reason=ctx.recovery_reason,
            )
        )
        return self._outcomes.pop(0)

    async def reobserve(self) -> int:
        self.reobserve_calls += 1
        return self.reobserve_bytes

    async def verify_after_uncertain(self) -> bool:
        return self.verify_ok


class PlannerTests(unittest.TestCase):
    def test_extract_expected_consent_token(self) -> None:
        self.assertEqual(
            extract_expected_consent_token("expected_consent_token=scope:a:b"),
            "scope:a:b",
        )
        self.assertIsNone(extract_expected_consent_token("nothing here"))

    def test_reobserve_recovery_on_tombstoned_ref(self) -> None:
        step = _StubStep(
            "click_save",
            [
                StepOutcome(
                    status="refused",
                    error_code="REF_TOMBSTONED",
                    disposition="reobserve_required",
                    message="stale ref",
                    bytes_observed=100,
                ),
                StepOutcome(status="verified", message="ok", bytes_observed=40),
            ],
        )
        report = asyncio.run(AutonomousRunner().run_plan([step]))
        self.assertTrue(report.ok)
        self.assertEqual(report.steps[0].status, "recovered")
        self.assertEqual(step.reobserve_calls, 1)
        self.assertEqual(report.total_bytes_observed, 260)

    def test_visual_escalation_ladder(self) -> None:
        step = _StubStep(
            "click_canvas",
            [
                StepOutcome(
                    status="refused",
                    error_code="ACTION_UNSUPPORTED",
                    disposition="fallback_visual",
                    message="no invoke",
                ),
                StepOutcome(
                    status="refused",
                    error_code="CAPTURE_STALE",
                    disposition="fallback_visual",
                    message="stale",
                ),
                StepOutcome(status="verified", message="som hit"),
            ],
        )
        runner = AutonomousRunner(RecoveryPolicy(allow_pointer_fallback_on_unsupported=False))
        tel = asyncio.run(runner.run_step(step))
        self.assertEqual(tel.status, "recovered")
        self.assertEqual(tel.visual_escalations, 2)
        self.assertEqual(step.contexts[1].visual_stage, "v1_ocr")
        self.assertEqual(step.contexts[2].visual_stage, "v2_som")

    def test_consent_barrier_halts_without_handler_and_passes_with_handler(self) -> None:
        s1 = _StubStep(
            "delete_file",
            [
                StepOutcome(
                    status="refused",
                    error_code="CONSENT_REQUIRED",
                    disposition="need_user_approval",
                    details="expected_consent_token=tok_123",
                )
            ],
        )
        rep1 = asyncio.run(AutonomousRunner().run_plan([s1]))
        self.assertFalse(rep1.ok)
        self.assertEqual(rep1.status, "needs_human")
        self.assertEqual(rep1.total_consent_barriers, 1)

        seen: list[ConsentChallenge] = []

        def approve(ch: ConsentChallenge) -> str | None:
            seen.append(ch)
            return ch.expected_token

        s2 = _StubStep(
            "delete_file",
            [
                StepOutcome(
                    status="refused",
                    error_code="CONSENT_REQUIRED",
                    disposition="need_user_approval",
                    details="expected_consent_token=tok_abc",
                ),
                StepOutcome(status="verified", message="deleted"),
            ],
        )
        rep2 = asyncio.run(AutonomousRunner(RecoveryPolicy(consent_handler=approve)).run_plan([s2]))
        self.assertTrue(rep2.ok)
        self.assertEqual(seen[0].expected_token, "tok_abc")
        self.assertEqual(s2.contexts[1].consent_token, "tok_abc")

    def test_takeover_pauses_immediately_and_uncertain_never_blind_retries(self) -> None:
        s_to = _StubStep(
            "human_stop",
            [
                StepOutcome(
                    status="refused",
                    error_code="USER_TAKEOVER_ACTIVE",
                    disposition="user_takeover",
                    message="human moved mouse",
                )
            ],
        )
        rep_to = asyncio.run(AutonomousRunner().run_plan([s_to]))
        self.assertEqual(rep_to.status, "paused_takeover")
        self.assertEqual(rep_to.total_attempts, 1)

        s_unc = _StubStep(
            "pay",
            [
                StepOutcome(
                    status="refused",
                    error_code="UNKNOWN",
                    disposition="inspect_before_retry",
                    message="effect uncertain",
                )
            ],
            verify_ok=False,
        )
        rep_unc = asyncio.run(AutonomousRunner().run_plan([s_unc]))
        self.assertEqual(rep_unc.status, "needs_human")
        self.assertEqual(rep_unc.total_attempts, 1)


if __name__ == "__main__":
    unittest.main()
