"""Wire checks shared by the two HTTP adapters."""

from __future__ import annotations

import json
from dataclasses import dataclass
from http.client import HTTPResponse
from typing import Any
from uuid import UUID

from ._errors import SparklesError

PREVIEW = "application/vnd.sparkles.update-preview+json"
RESULTS = "application/sparql-results+json"
GRAPH = "application/n-quads"
JSON = "application/json"
RECEIPT = "application/x-sparkles+json"
PREVIEW_STATUS = {
    "commit": 200,
    "no-change": 200,
    "precondition-failed": 412,
    "rejected": 422,
    "storage-refused": 507,
}


class HttpError(SparklesError):
    def __init__(self, message: str, status: int | None = None) -> None:
        super().__init__(message)
        self.status = status


class UnknownWriteOutcome(HttpError):
    """Reconcile the dataset head before making another write."""

    write_outcome = "unknown"


@dataclass(frozen=True)
class Receipt:
    dataset: str
    dataset_id: str
    branch: str
    committed: bool
    commit: int
    inserted: int | None
    deleted: int | None
    count: int | None
    document: dict[str, Any]


@dataclass(frozen=True)
class GraphChange:
    graph: str | None
    inserted: int
    deleted: int


@dataclass(frozen=True)
class Preview:
    dataset: str
    dataset_id: str
    branch: str
    head: int
    commit: int
    would_commit: bool
    outcome: str
    graphs: tuple[GraphChange, ...]
    document: dict[str, Any]


def require(condition: bool, field: str) -> None:
    if not condition:
        raise ValueError(f"invalid or contradictory {field}")


def unsigned(value: Any) -> int:
    require(type(value) is int and 0 <= value < 2**64, "unsigned integer")
    return value


def header(response: HTTPResponse, key: str) -> str | None:
    values = response.headers.get_all(key, [])
    require(len(values) <= 1, key)
    return values[0] if values else None


def media_type(response: HTTPResponse) -> str:
    value = header(response, "Content-Type") or ""
    require("," not in value, "Content-Type")
    return value.split(";")[0].strip().lower()


def _unique(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        require(key not in result, "duplicate JSON member")
        result[key] = value
    return result


def _invalid_number(value: str) -> None:
    raise ValueError(value)


def document(response: HTTPResponse, limit: int = 16 << 20) -> dict[str, Any]:
    # read(n) alone can return a syntactically complete prefix of a truncated body.
    require(
        header(response, "Content-Encoding") in (None, "identity"), "Content-Encoding"
    )
    length = header(response, "Content-Length")
    transfer = header(response, "Transfer-Encoding")
    if transfer is not None:
        require(transfer.lower() == "chunked" and length is None, "framing")
    if length is not None:
        require(length.isdecimal() and int(length) <= limit, "Content-Length")
    data = response.read(limit + 1)
    require(len(data) <= limit, "response size")
    require(length is None or len(data) == int(length), "incomplete response")
    body = json.loads(
        data.decode("utf-8"), object_pairs_hook=_unique, parse_constant=_invalid_number
    )
    require(isinstance(body, dict), "JSON response")
    return body


def _identity(
    response: HTTPResponse, body: dict[str, Any], dataset: str, branch: str
) -> str:
    owner = body["datasetId"]
    require(isinstance(owner, str) and str(UUID(owner)) == owner.lower(), "datasetId")
    require(body["dataset"] in (dataset, f"{dataset}@{branch}"), "dataset")
    require(header(response, "Sparkles-Dataset-Id") == owner, "dataset header")
    named = header(response, "Sparkles-Branch")
    require(named is None or named == branch, "branch header")
    require(body.get("branch", branch) == branch, "branch")
    require(
        named == branch
        or body.get("branch") == branch
        or body["dataset"] == f"{dataset}@{branch}",
        "missing branch",
    )
    branch_id = header(response, "Sparkles-Branch-Id")
    if branch != "main" or "branchId" in body or branch_id is not None:
        identifier = body.get("branchId", branch_id)
        require(
            isinstance(identifier, str) and str(UUID(identifier)) == identifier.lower(),
            "branchId",
        )
        require(branch_id is None or branch_id == identifier, "branch id header")
        require((identifier == owner) == (branch == "main"), "branch incarnation")
    return owner


def _commit(body: dict[str, Any]) -> int:
    commit = body["commit"]
    seq = unsigned(commit["seq"])
    require(commit["ref"] == f"commit:{seq}", "commit reference")
    parent = commit["parent"]
    require(
        (seq == 0 and parent is None) or (seq > 0 and unsigned(parent) == seq - 1),
        "parent",
    )
    require(
        isinstance(commit["kind"], str)
        and isinstance(commit["generation"], str)
        and type(commit["bulk"]) is bool,
        "commit metadata",
    )
    for record in (body, commit):
        for key in (
            "inserted",
            "deleted",
            "quads",
            "count",
            "inputCount",
            "tripleCount",
            "quadCount",
        ):
            if key in record and record[key] is not None:
                unsigned(record[key])
    return seq


def receipt(
    response: HTTPResponse, body: dict[str, Any], dataset: str, branch: str
) -> Receipt:
    require(response.status in (200, 201), "write status")
    owner = _identity(response, body, dataset, branch)
    seq = _commit(body)
    require(header(response, "Sparkles-Commit") == str(seq), "commit header")
    require(
        header(response, "Sparkles-Dry-Run") is None
        and header(response, "Sparkles-Dry-Run-Outcome") is None,
        "dry run header",
    )
    require(
        not body.keys()
        & {
            "dryRun",
            "outcome",
            "wouldCommit",
            "error",
            "errors",
            "code",
            "receipt",
            "preview",
        },
        "write response",
    )
    committed = body["committed"]
    require(type(committed) is bool and (not committed or seq > 0), "committed")
    require(body.get("retryable", False) is False, "retryable success")
    require(
        body.get("writeOutcome", "committed" if committed else "not-committed")
        == ("committed" if committed else "not-committed"),
        "write outcome",
    )
    require(header(response, "Sparkles-Head") in (None, str(seq)), "head header")
    require(header(response, "Location") is None, "redirect on success")
    for key in ("inserted", "deleted"):
        if key in body:
            unsigned(body[key])
    if "head" in body:
        require(unsigned(body["head"]) == seq, "head")
    if not committed:
        require(
            not any(
                body.get(key)
                for key in ("inserted", "deleted", "count", "quadCount", "tripleCount")
            ),
            "no-change counts",
        )
    # A no-op names the previous commit. Its counts belong to that earlier write.
    counts = body["commit"] if committed else {}
    return Receipt(
        dataset,
        owner,
        branch,
        committed,
        seq,
        body.get("inserted", counts.get("inserted")),
        body.get("deleted", counts.get("deleted")),
        body.get("count"),
        body,
    )


def preview(
    response: HTTPResponse, body: dict[str, Any], dataset: str, branch: str
) -> Preview:
    owner = _identity(response, body, dataset, branch)
    seq = _commit(body)
    head = unsigned(body["head"])
    outcome = body["outcome"]
    would = body["wouldCommit"]
    require(header(response, "Sparkles-Commit") == str(head), "preview head")
    require(
        header(response, "Sparkles-Dry-Run") == "true"
        and body["dryRun"] is True
        and body["committed"] is False
        and type(would) is bool,
        "preview markers",
    )
    require(
        header(response, "Sparkles-Dry-Run-Outcome") == outcome
        and PREVIEW_STATUS.get(outcome) == response.status,
        "preview outcome",
    )
    require(header(response, "Sparkles-Head") in (None, str(head)), "head header")
    require(seq == head + int(would), "preview commit")
    # A refusal can describe a candidate that would have changed the dataset.
    storage = body["storage"]["status"]
    require(storage in ("fits", "refused"), "storage status")
    if response.status == 200:
        require(would == (outcome == "commit") and storage == "fits", "preview outcome")
        require(
            not body.keys() & {"error", "errors", "code", "retryable"}
            and body.get("validation", {}).get("status") != "rejected"
            and body.get("precondition", {}).get("status") != "failed",
            "successful preview",
        )
    if outcome == "storage-refused":
        require(storage == "refused", "storage refusal")
    require("writeOutcome" not in body and "receipt" not in body, "preview receipt")
    require(isinstance(body["graphs"], list), "graphs")
    graphs = []
    for change in body["graphs"]:
        name = change["graph"]
        require(name is None or isinstance(name, str), "graph name")
        graphs.append(
            GraphChange(name, unsigned(change["inserted"]), unsigned(change["deleted"]))
        )
    return Preview(
        dataset, owner, branch, head, seq, would, outcome, tuple(graphs), body
    )


def refusal(
    response: HTTPResponse, body: dict[str, Any], dataset: str, branch: str
) -> bool:
    """Only complete, explicitly retryable refusals can authorize replay."""
    return (
        response.status in (429, 503)
        and media_type(response) in (JSON, "application/problem+json")
        and (header(response, "Content-Length") is not None or response.chunked)
        and body.get("dataset", dataset) in (dataset, f"{dataset}@{branch}")
        and body.get("branch", branch) == branch
        and header(response, "Sparkles-Branch") in (None, branch)
        and body.get("writeOutcome") == "not-committed"
        and body.get("retryable") is True
        and body.get("committed", False) is False
        and not body.keys()
        & {
            "datasetId",
            "branchId",
            "preview",
            "commit",
            "receipt",
            "dryRun",
            "wouldCommit",
            "outcome",
            "inserted",
            "deleted",
            "count",
        }
        and isinstance(body.get("code", ""), str)
        and body.get("code") not in ("cancelled", "timeout", "query-timeout")
        and all(
            header(response, key) is None
            for key in (
                "Sparkles-Dataset-Id",
                "Sparkles-Branch-Id",
                "Sparkles-Commit",
                "Sparkles-Dry-Run",
                "Sparkles-Dry-Run-Outcome",
                "Location",
            )
        )
    )
