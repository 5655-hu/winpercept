"""Unit tests for the zero-dep WinPercept verified Playbook Replay runner."""

from __future__ import annotations

import json
from pathlib import Path
import tempfile
import unittest

from winpercept import (
    ActionReceipt,
    BatchReceipt,
    BatchStepResult,
    ChannelResponse,
    ControlSelector,
    ObserveReceipt,
    Playbook,
    PlaybookRunner,
    PlaybookStep,
    QueryReceipt,
    RecoveryPolicy,
    Rect,
    WindowSummary,
    WpErrorData,
)


def _fake_obs(snap_id: str) -> ObserveReceipt:
    return ObserveReceipt(
        snapshot_id=snap_id,
        epoch=1,
        window=WindowSummary(
            hwnd=256,
            pid=1,
            process_name="app.exe",
            title="App",
            class_name="Win",
            dpi=96,
            awareness="PM_AWARE",
            rect=Rect(0, 0, 800, 600),
            is_foreground=True,
        ),
        raw_nodes=5,
        folded_nodes=5,
        nodes_emitted=5,
        nodes_truncated=0,
        bytes_used=120,
        max_bytes=4096,
        quality_score=0.9,
        escalate_ocr=False,
        timed_out=False,
        elapsed_ms=10.0,
        mode_used="full",
        diff_change_ratio=None,
        compact_text="ok",
    )


class _FakeClient:
    def __init__(self, refs_by_snap: dict[str, dict[str, list[str]]], batch_outcomes: list[BatchReceipt]) -> None:
        self.refs_by_snap = refs_by_snap
        self.batch_outcomes = list(batch_outcomes)
        self.observe_calls = 0
        self.batch_calls: list[dict] = []
        self.channel_calls: list[tuple[str, dict]] = []
        self.snap_idx = 0

    async def observe(self, target, mode="full"):
        _ = (target, mode)
        self.observe_calls += 1
        self.snap_idx += 1
        return _fake_obs(f"snap_{self.snap_idx}")

    async def query(self, snapshot_id=None, **kw):
        aid = kw.get("automation_id") or kw.get("name_contains") or kw.get("role") or ""
        refs = self.refs_by_snap.get(snapshot_id or "snap_1", {}).get(aid, [])
        return QueryReceipt(
            snapshot_id=snapshot_id or "snap_1",
            epoch=1,
            total_matches=len(refs),
            compact_text="",
            ref_ids=refs,
        )

    async def batch(self, steps, stop_on_error=True, idempotency_key=None, max_steps=None, skip_delta=False):
        self.batch_calls.append(
            {"steps": steps, "stop_on_error": stop_on_error, "max_steps": max_steps, "skip_delta": skip_delta}
        )
        return self.batch_outcomes.pop(0)

    async def channel_sys(self, op, consent_token=None, **kwargs):
        self.channel_calls.append((str(op), {"consent_token": consent_token, **kwargs}))
        return ChannelResponse(channel="sys", ok=True, summary="ok", data={}, elapsed_ms=1.0)


def _act_ok(ref_id: str) -> BatchStepResult:
    return BatchStepResult(
        step_kind="act",
        receipt=ActionReceipt(
            status="verified",
            ref_id=ref_id,
            epoch=1,
            channel="uia_invoke",
            detail="ok",
        ),
    )


def _act_err(ref_id: str, code: str, disp: str, msg: str, details: str | None = None) -> BatchStepResult:
    return BatchStepResult(
        step_kind="act",
        receipt=ActionReceipt(
            status="refused",
            ref_id=ref_id,
            epoch=1,
            channel="none",
            detail=msg,
            error=WpErrorData(code=code, disposition=disp, message=msg, details=details),
        ),
    )


class TestPlaybook(unittest.IsolatedAsyncioTestCase):
    def test_json_roundtrip_and_validation(self) -> None:
        pb = Playbook(
            name="demo",
            target={"title_contains": "Trap"},
            skip_delta=True,
            steps=[
                PlaybookStep(
                    kind="act",
                    name="inc",
                    selector=ControlSelector(automation_id="btnSafeIncrement", role="button"),
                    action="click",
                    expect="any_ui_change",
                ),
                PlaybookStep(kind="channel", name="ps", channel="sys", op="list_processes"),
            ],
        )
        self.assertEqual(pb.validate(), [])
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "task.json"
            pb.save(p)
            loaded = Playbook.load(p)
        self.assertEqual(loaded.to_dict(), pb.to_dict())

    async def test_auto_batches_contiguous_uia_steps_with_skip_delta(self) -> None:
        pb = Playbook(
            name="batch_demo",
            target=256,
            skip_delta=True,
            steps=[
                PlaybookStep(name="s1", selector=ControlSelector(automation_id="b1"), action="click"),
                PlaybookStep(name="s2", selector=ControlSelector(automation_id="b2"), action="click"),
                PlaybookStep(kind="channel", name="c1", channel="sys", op="list_processes"),
                PlaybookStep(name="s3", selector=ControlSelector(automation_id="b1"), action="click"),
            ],
        )
        client = _FakeClient(
            refs_by_snap={"snap_1": {"b1": ["e1"], "b2": ["e2"]}},
            batch_outcomes=[
                BatchReceipt(
                    status="verified",
                    total_steps=2,
                    completed_steps=2,
                    failed_step_index=None,
                    step_results=[_act_ok("e1"), _act_ok("e2")],
                ),
                BatchReceipt(
                    status="verified",
                    total_steps=1,
                    completed_steps=1,
                    failed_step_index=None,
                    step_results=[_act_ok("e1")],
                ),
            ],
        )
        rep = await PlaybookRunner(client).run(pb)
        self.assertTrue(rep.ok)
        self.assertEqual(rep.completed_steps, 4)
        self.assertEqual(rep.batch_calls, 2)
        self.assertTrue(client.batch_calls[0]["skip_delta"])
        self.assertEqual(len(client.batch_calls[0]["steps"]), 2)
        self.assertEqual(len(client.channel_calls), 1)

    async def test_mid_batch_tombstone_recovers_without_replaying_completed(self) -> None:
        pb = Playbook(
            name="recover_demo",
            target=256,
            steps=[
                PlaybookStep(name="s1", selector=ControlSelector(automation_id="b1"), action="click"),
                PlaybookStep(name="s2", selector=ControlSelector(automation_id="b2"), action="click"),
            ],
        )
        err = WpErrorData(code="REF_TOMBSTONED", disposition="reobserve_required", message="stale ref")
        client = _FakeClient(
            refs_by_snap={
                "snap_1": {"b1": ["e1"], "b2": ["e2"]},
                "snap_2": {"b1": ["e10"], "b2": ["e20"]},
            },
            batch_outcomes=[
                BatchReceipt(
                    status="refused",
                    total_steps=2,
                    completed_steps=1,
                    failed_step_index=1,
                    step_results=[_act_ok("e1"), _act_err("e2", "REF_TOMBSTONED", "reobserve_required", "stale ref")],
                    error=err,
                ),
                BatchReceipt(
                    status="verified",
                    total_steps=1,
                    completed_steps=1,
                    failed_step_index=None,
                    step_results=[_act_ok("e20")],
                ),
            ],
        )
        rep = await PlaybookRunner(client).run(pb)
        self.assertTrue(rep.ok)
        self.assertEqual(rep.completed_steps, 2)
        self.assertEqual(rep.reobserves, 1)
        self.assertEqual(client.observe_calls, 2)
        # Second batch must only replay step s2 with the fresh ref e20.
        self.assertEqual(len(client.batch_calls[1]["steps"]), 1)
        self.assertEqual(client.batch_calls[1]["steps"][0]["ref_id"], "e20")

    async def test_consent_and_takeover_fail_closed(self) -> None:
        pb = Playbook(
            name="guard_demo",
            target=256,
            steps=[PlaybookStep(name="del", selector=ControlSelector(automation_id="bDel"), action="click")],
        )
        c_err = WpErrorData(
            code="CONSENT_REQUIRED",
            disposition="need_user_approval",
            message="consent needed",
            details="expected_consent_token=tok123",
        )
        client_c = _FakeClient(
            refs_by_snap={"snap_1": {"bDel": ["e9"]}},
            batch_outcomes=[
                BatchReceipt(
                    status="refused",
                    total_steps=1,
                    completed_steps=0,
                    failed_step_index=0,
                    step_results=[_act_err("e9", "CONSENT_REQUIRED", "need_user_approval", "consent needed")],
                    error=c_err,
                )
            ],
        )
        rep_c = await PlaybookRunner(client_c, RecoveryPolicy()).run(pb)
        self.assertFalse(rep_c.ok)
        self.assertEqual(rep_c.status, "needs_human")
        self.assertEqual(rep_c.consent_barriers, 1)

        t_err = WpErrorData(
            code="USER_TAKEOVER_ACTIVE",
            disposition="user_takeover",
            message="takeover",
        )
        client_t = _FakeClient(
            refs_by_snap={"snap_1": {"bDel": ["e9"]}},
            batch_outcomes=[
                BatchReceipt(
                    status="refused",
                    total_steps=1,
                    completed_steps=0,
                    failed_step_index=0,
                    step_results=[_act_err("e9", "USER_TAKEOVER_ACTIVE", "user_takeover", "takeover")],
                    error=t_err,
                )
            ],
        )
        rep_t = await PlaybookRunner(client_t).run(pb)
        self.assertFalse(rep_t.ok)
        self.assertEqual(rep_t.status, "paused_takeover")
        self.assertEqual(rep_t.takeover_pauses, 1)


if __name__ == "__main__":
    unittest.main()
