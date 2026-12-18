"""Thin async Named-Pipe Python SDK for WinPercept."""

from .client import WinPerceptClient, WinPerceptConnectionError, default_pipe_name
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
    SessionStatus,
    VisualMark,
    WaitForReceipt,
    WindowSummary,
    WinPerceptError,
    WpErrorData,
)

__version__ = "1.1.1"

__all__ = [
    "__version__",
    "WinPerceptClient",
    "WinPerceptConnectionError",
    "WinPerceptError",
    "default_pipe_name",
    "Rect",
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
