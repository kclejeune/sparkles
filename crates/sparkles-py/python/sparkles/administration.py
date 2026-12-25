"""Typed views of the dictionaries returned by the native administration handles."""

from __future__ import annotations

from typing import Any, Literal, TypedDict

from ._inference import EffectiveInference


class PlanNode(TypedDict):
    operator: str
    description: str
    columns: list[str]
    estimatedRows: float
    estimatedCost: float
    actualRows: int
    timeMs: float
    children: list[PlanNode]


class Explanation(TypedDict):
    plan: str
    summary: PlanNode
    inference: EffectiveInference


class _PlanMetadata(TypedDict, total=False):
    id: str
    planFormat: int


class CursorPlan(_PlanMetadata):
    operator: PlanNode
    materializes: bool
    fullInputBeforeOutput: bool
    growingState: bool
    complete: bool
    reason: str | None
    children: list[CursorPlan]


class _OptionalStats(TypedDict, total=False):
    grantedBytes: int
    describeTruncated: bool


class CursorStats(_OptionalStats):
    status: Literal["open", "complete", "stopped", "failed"]
    emittedRows: int
    rowsProduced: int
    memPeakBytes: int
    timing: dict[str, float]
    error: str | None


class SchemaTotals(TypedDict):
    triples: int
    classes: int
    predicates: int
    anonymousTypeTargets: int
    anonymousClassExpressions: int


class SchemaPage(TypedDict):
    items: list[dict[str, Any]]
    total: int
    next: str | None


class SchemaReport(TypedDict):
    schemaFormat: int
    dataset: str
    snapshot: dict[str, Any]
    selection: dict[str, Any]
    totals: SchemaTotals
    ontology: list[dict[str, Any]]
    hierarchy: dict[str, Any]
    classes: SchemaPage
    predicates: SchemaPage


class QuotaStatus(TypedDict):
    maxBytes: int | None
    defaultMaxBytes: int | None
    usedBytes: int
    source: str


class AggregateErrorsStatus(TypedDict):
    mode: Literal["jena", "sparkles", "spec"]
    modes: list[str]
    source: Literal["default", "dataset"]


class DescribeStatus(TypedDict):
    mode: str
    modes: list[str]
    source: Literal["default", "dataset"]
    labels: bool
    reifiers: bool
    maxTriples: int | None
    maxDepth: int | None


class CompactionSettings(TypedDict, total=False):
    enabled: bool
    minDeltaQuads: int
    deltaRatio: float
    maxDeltaQuads: int
    maxDeltaMb: int
    maxWalMb: int
    idleSeconds: int
    maxAgeSeconds: int
    minIntervalSeconds: int
    partial: str


class ChangeLogSettings(TypedDict, total=False):
    enabled: bool
    keepCommits: int
    keepAgeMs: int
    maxBytes: int


class ChangeLogStatus(TypedDict):
    enabled: bool
    first: int | None
    last: int | None
    segments: int
    bytes: int
    pending: int
    settings: ChangeLogSettings
    maxBytes: int


class RetentionSettings(TypedDict):
    retention: dict[str, int | None]
    schedules: list[dict[str, Any]]
    catalog: dict[str, int | None]


class HistoryStatus(TypedDict):
    dataset: str
    datasetId: str
    head: int
    oldestReconstructable: int | None
    reconstructable: list[dict[str, int]]
    reconstructableFromLog: list[dict[str, int]] | None
    bytes: int
    retention: dict[str, int | str | None]
    snapshots: int
    schedules: list[dict[str, Any]]
    changeLog: ChangeLogStatus | None
    generations: list[dict[str, Any]]
    catalog: dict[str, Any]
    cache: dict[str, int]
