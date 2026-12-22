"""Thin async Named-Pipe Python SDK for WinPercept."""

from .client import WinPerceptClient, WinPerceptConnectionError, default_pipe_name
from .planner import (
    AutonomousRunner,
    ConsentChallenge,
    LoopRunReport,
    RecoveryPolicy,
    StepContext,
    StepOutcome,
    StepTelemetry,
    extract_expected_consent_token,
)
from .types import (
    ActionReceipt,
    BatchReceipt,
    BatchStepResult,
    ChannelResponse,
    EffectWitness,
    InspectVisualReceipt,
    ObserveReceipt,
    QueryReceipt,
    Rect,
    RelativePoint,
    SessionStatus,
    VisualMark,
    WaitForReceipt,
    WindowSummary,
    WinPerceptError,
    WpErrorData,
)

__version__ = "2.0.0b1"

__all__ = [
    "__version__",
    "WinPerceptClient",
    "WinPerceptConnectionError",
    "WinPerceptError",
    "default_pipe_name",
    "Rect",
    "RelativePoint",
    "WindowSummary",
    "ObserveReceipt",
    "QueryReceipt",
    "EffectWitness",
    "WpErrorData",
    "ActionReceipt",
    "WaitForReceipt",
    "BatchStepResult",
    "BatchReceipt",
    "VisualMark",
    "InspectVisualReceipt",
    "ChannelResponse",
    "SessionStatus",
]
