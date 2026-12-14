"""Query-time policy documents use the same member names as the HTTP API."""

from typing import Any, Literal, TypedDict

_Profile = Literal["auto"] | Literal["rdfs", "rdfs-simple", "owl-rl", "owl-ql", "rules"]


class InferenceBudget(TypedDict, total=False):
    maxDerived: int
    maxMillis: int
    maxUnion: int


class InferencePolicy(TypedDict, total=False):
    """A dataset setting. The profile selector is independent of the query mode."""

    default: Literal["false", "materialized", "demand", "auto"]
    profile: _Profile
    requestedProfile: _Profile
    inputs: dict[str, Any]
    rules: str
    budget: InferenceBudget
    stale: Literal["derive", "allow"]
    queryReasoningFormat: int


class InferenceOverrides(TypedDict, total=False):
    """Omitted fields inherit the current setting, including on historical reads."""

    mode: Literal["off", "materialized", "demand", "auto"]
    profile: Literal["auto", "rdfs", "rdfs-simple", "owl-rl", "owl-ql"]
    maxDerived: int


class EffectiveInference(TypedDict):
    mode: Literal["off", "materialized", "demand", "auto"]
    profile: str | None
    maxDerived: int | None
    maxMillis: int | None
    maxUnion: int | None
    stale: Literal["allow", "derive"] | None
    rdfsOnRead: bool
    materialized: bool
