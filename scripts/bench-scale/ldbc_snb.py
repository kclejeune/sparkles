#!/usr/bin/env python3
"""Refetchable LDBC SNB RDF Interactive & BI benchmark harness (Sparkles vs QLever).

Fetches official LDBC SNB pre-generated `composite-merged-fk` archives from Cloudflare R2
(`datasets.ldbcouncil.org`, SF 1 / 10 / 100 / 300), streams CSV tables directly into canonical
LDBC SNB RDF N-Triples (`sn:` / `snvoc:` / `foaf:`) compressed with zstd, fetches official
LDBC SNB Interactive SPARQL queries (`ldbc/ldbc_snb_interactive_v1_impls`), and pairs them
with 10 LDBC SNB BI analytical SPARQL queries.
"""

from __future__ import annotations

import argparse
import contextlib
import csv
import gzip
import io
import json
import re
import shutil
import subprocess
import sys
import tarfile
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import bench_scale_common as common  # noqa: E402
import data_params  # noqa: E402, from scripts/, which bench_scale_common puts on the path

LDBC_R2_BASE = "https://datasets.ldbcouncil.org/bi-pre-audit"
LDBC_PARAMS_URL = "https://datasets.ldbcouncil.org/snb-bi/ldbc-snb-bi-parameters-sf1-to-sf30000.zip"
LDBC_MD5SUMS_URL = f"{LDBC_R2_BASE}/bi-composite-merged-fk-md5sums.tar.zst"
LDBC_INTERACTIVE_RAW = "https://raw.githubusercontent.com/ldbc/ldbc_snb_interactive_v1_impls/main/graphdb/queries"

SF_URLS = {
    "1": f"{LDBC_R2_BASE}/bi-sf1-composite-merged-fk.tar.zst",
    "10": f"{LDBC_R2_BASE}/bi-sf10-composite-merged-fk.tar.zst",
    "100": f"{LDBC_R2_BASE}/bi-sf100-composite-merged-fk.tar.zst",
    "300": f"{LDBC_R2_BASE}/bi-sf300-composite-merged-fk.tar.zst",
}
SF_EST_GIB = {"1": 3.5, "10": 38.0, "100": 320.0, "300": 950.0}

INTERACTIVE_QUERY_FILES = [
    *(f"interactive-complex-{i}.rq" for i in range(1, 15)),
    *(f"interactive-short-{i}.rq" for i in range(1, 8)),
]

SN = "http://www.ldbc.eu/ldbc_socialnet/1.0/data/"
SNVOC = "http://www.ldbc.eu/ldbc_socialnet/1.0/vocabulary/"
RDF = "http://www.w3.org/1999/02/22-rdf-syntax-ns#"
FOAF = "http://xmlns.com/foaf/0.1/"
XSD = "http://www.w3.org/2001/XMLSchema#"

PREFIXES = f"""PREFIX rdf: <{RDF}>
PREFIX xsd: <{XSD}>
PREFIX foaf: <{FOAF}>
PREFIX sn: <{SN}>
PREFIX snvoc: <{SNVOC}>
"""

# 10 analytical LDBC SNB BI queries over canonical sn:/snvoc: RDF graph (standard SPARQL 1.1)
BI_QUERIES: dict[str, str] = {
    "bi-q01-posting-summary": PREFIXES + """
SELECT ?year ?isComment ?lengthCategory (COUNT(?msg) AS ?messageCount) (AVG(?len) AS ?avgLen) (SUM(?len) AS ?sumLen)
WHERE {
  ?msg snvoc:creationDate ?date ;
       snvoc:length ?len .
  FILTER(?date < "%date%"^^xsd:dateTime)
  BIND(YEAR(?date) AS ?year)
  BIND(EXISTS { ?msg a snvoc:Comment } AS ?isComment)
  BIND(IF(?len < 40, 0, IF(?len < 80, 1, IF(?len < 160, 2, 3))) AS ?lengthCategory)
}
GROUP BY ?year ?isComment ?lengthCategory
ORDER BY DESC(?year) ASC(?isComment) ASC(?lengthCategory)
""",
    "bi-q02-tag-evolution": PREFIXES + """
SELECT ?tagName (COUNT(DISTINCT ?msg) AS ?messageCount)
WHERE {
  ?msg snvoc:hasTag ?tag ;
       snvoc:creationDate ?date .
  ?tag foaf:name ?tagName .
  FILTER(?date >= "%dateStart%"^^xsd:dateTime && ?date < "%dateEnd%"^^xsd:dateTime)
}
GROUP BY ?tagName
ORDER BY DESC(?messageCount) ASC(?tagName)
LIMIT 100
""",
    "bi-q03-popular-topics-country": PREFIXES + """
SELECT ?forum (COUNT(DISTINCT ?msg) AS ?messageCount)
WHERE {
  ?forum a snvoc:Forum ;
         snvoc:hasModerator ?mod ;
         snvoc:containerOf ?post .
  ?mod snvoc:isLocatedIn/snvoc:isPartOf ?country .
  ?country foaf:name "%country%" .
  ?msg snvoc:replyOf* ?post .
  ?msg snvoc:hasTag/rdf:type ?tagClass .
  ?tagClass foaf:name "%tagClass%" .
}
GROUP BY ?forum
ORDER BY DESC(?messageCount) ASC(?forum)
LIMIT 20
""",
    "bi-q04-top-message-creators": PREFIXES + """
SELECT ?person ?firstName ?lastName (COUNT(DISTINCT ?msg) AS ?messageCount)
WHERE {
  ?person a snvoc:Person ;
          snvoc:firstName ?firstName ;
          snvoc:lastName ?lastName .
  ?msg snvoc:hasCreator ?person .
}
GROUP BY ?person ?firstName ?lastName
ORDER BY DESC(?messageCount) ASC(?person)
LIMIT 100
""",
    "bi-q05-most-active-posters": PREFIXES + """
SELECT ?person (COUNT(DISTINCT ?msg) AS ?messageCount) (COUNT(DISTINCT ?like) AS ?likeCount)
WHERE {
  ?tag foaf:name "%tag%" .
  ?msg snvoc:hasTag ?tag ;
       snvoc:hasCreator ?person .
  OPTIONAL { ?liker snvoc:likes ?like . ?like snvoc:hasPost|snvoc:hasComment ?msg . }
}
GROUP BY ?person
ORDER BY DESC(?messageCount) DESC(?likeCount) ASC(?person)
LIMIT 100
""",
    "bi-q06-authoritative-users": PREFIXES + """
SELECT ?person (COUNT(DISTINCT ?liker) AS ?likerCount)
WHERE {
  ?tag foaf:name "%tag%" .
  ?msg snvoc:hasTag ?tag ;
       snvoc:hasCreator ?person .
  ?liker snvoc:likes ?like .
  ?like snvoc:hasPost|snvoc:hasComment ?msg .
}
GROUP BY ?person
ORDER BY DESC(?likerCount) ASC(?person)
LIMIT 100
""",
    "bi-q07-related-topics": PREFIXES + """
SELECT ?relatedTagName (COUNT(DISTINCT ?comment) AS ?count)
WHERE {
  ?tag foaf:name "%tag%" .
  ?msg snvoc:hasTag ?tag .
  ?comment snvoc:replyOf ?msg ;
           snvoc:hasTag ?relatedTag .
  ?relatedTag foaf:name ?relatedTagName .
  FILTER NOT EXISTS { ?comment snvoc:hasTag ?tag }
}
GROUP BY ?relatedTagName
ORDER BY DESC(?count) ASC(?relatedTagName)
LIMIT 100
""",
    "bi-q08-central-person-tag": PREFIXES + """
SELECT ?person (COUNT(DISTINCT ?friend) AS ?friendsCount) (COUNT(DISTINCT ?msg) AS ?msgCount)
WHERE {
  ?tag foaf:name "%tag%" .
  { ?person snvoc:hasInterest ?tag }
  UNION
  { ?msg snvoc:hasCreator ?person ; snvoc:hasTag ?tag }
  OPTIONAL { ?person snvoc:directKnows ?friend . ?friend snvoc:hasInterest ?tag . }
}
GROUP BY ?person
ORDER BY DESC(?friendsCount) DESC(?msgCount) ASC(?person)
LIMIT 100
""",
    "bi-q09-top-thread-initiators": PREFIXES + """
SELECT ?person ?firstName ?lastName (COUNT(DISTINCT ?post) AS ?threadCount) (COUNT(DISTINCT ?reply) AS ?replyCount)
WHERE {
  ?post a snvoc:Post ;
        snvoc:hasCreator ?person ;
        snvoc:creationDate ?date .
  ?person snvoc:firstName ?firstName ;
          snvoc:lastName ?lastName .
  FILTER(?date >= "%dateStart%"^^xsd:dateTime && ?date <= "%dateEnd%"^^xsd:dateTime)
  OPTIONAL { ?reply snvoc:replyOf+ ?post . }
}
GROUP BY ?person ?firstName ?lastName
ORDER BY DESC(?replyCount) DESC(?threadCount) ASC(?person)
LIMIT 100
""",
    "bi-q10-experts-social-circle": PREFIXES + """
SELECT ?expert ?tagName (COUNT(DISTINCT ?msg) AS ?msgCount)
WHERE {
  VALUES ?src { sn:pers%personId% }
  ?src (snvoc:directKnows/snvoc:directKnows|snvoc:directKnows/snvoc:directKnows/snvoc:directKnows) ?expert .
  FILTER(?expert != ?src)
  ?expert snvoc:isLocatedIn/snvoc:isPartOf ?country .
  ?country foaf:name "%country%" .
  ?msg snvoc:hasCreator ?expert ;
       snvoc:hasTag ?tag .
  ?tag foaf:name ?tagName .
}
GROUP BY ?expert ?tagName
ORDER BY DESC(?msgCount) ASC(?tagName) ASC(?expert)
LIMIT 100
""",
}


def all_urls() -> list[str]:
    return [
        *SF_URLS.values(),
        LDBC_MD5SUMS_URL,
        LDBC_PARAMS_URL,
        f"{LDBC_INTERACTIVE_RAW}/interactive-complex-1.rq",
        f"{LDBC_INTERACTIVE_RAW}/interactive-short-1.rq",
    ]


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="ldbc_snb.py",
        description="LDBC SNB RDF Interactive & BI benchmark harness (Sparkles vs QLever + reference hooks).",
    )
    common.add_common_args(p, suite="ldbc-snb", default_scale="sf10")
    p.add_argument(
        "--sf",
        default=None,
        choices=("1", "10", "100", "300"),
        help="LDBC SNB scale factor (alias for --scale sf<N>: 1, 10, 100, 300)",
    )
    p.add_argument(
        "--workload",
        default="both",
        choices=("interactive", "bi", "both"),
        help="query mix to run: interactive (21 queries), bi (10 queries), or both (31 queries; default: both)",
    )
    p.add_argument(
        "--max-rows-per-table",
        type=int,
        default=0,
        help="optional cap on CSV rows converted per table, over all of its part files, for quick smoke tests (0 = full table)",
    )
    return p


def normalize_sf(args: argparse.Namespace) -> str:
    if args.sf:
        return args.sf
    s = args.scale.lower().removeprefix("sf")
    if s == "smoke":
        return "1"
    if s not in SF_URLS:
        common.die(f"unsupported LDBC SNB scale {args.scale!r} (expected: sf1/smoke, sf10, sf100, sf300)", 2)
    return s


def _nt_lit(val: str, dt: str | None = None) -> str:
    esc = val.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n").replace("\r", "\\r")
    if dt:
        return f'"{esc}"^^<{dt}>'
    return f'"{esc}"'


def _uri(ns: str, local: str) -> str:
    return f"<{ns}{local}>"


DEFAULT_PARAMS: dict[str, str] = {
    "personId": "933",
    "person1Id": "933",
    "person2Id": "1099511627775",
    "firstName": "Yang",
    "country": "India",
    "countryName": "India",
    "countryXName": "India",
    "countryYName": "China",
    "tag": "Hamid_Karzai",
    "tagName": "Hamid_Karzai",
    "tagClass": "Person",
    "tagClassName": "Person",
    "date": "2012-01-01T00:00:00Z",
    "maxDate": "2012-01-01T00:00:00Z",
    "minDate": "2011-01-01T00:00:00Z",
    "startDate": "2011-01-01T00:00:00Z",
    "endDate": "2012-06-01T00:00:00Z",
    "dateStart": "2011-01-01T00:00:00Z",
    "dateEnd": "2012-06-01T00:00:00Z",
    "durationDays": "30",
    "month": "5",
    "workFromYear": "2010",
    "messageId": "1",
}


def _is_csv_member(name: str) -> bool:
    return name.endswith(".csv") or name.endswith(".csv.gz")


def _table_name_for_member(name: str) -> str:
    parts = name.split("/")
    if len(parts) >= 2:
        return parts[-2]
    base = name[:-7] if name.endswith(".csv.gz") else name[:-4]
    return Path(base).name


def _normalize_csv_headers(fieldnames: list[str] | None) -> list[str] | None:
    if fieldnames is None:
        return None
    return [f.strip().lstrip("\ufeff").lower() for f in fieldnames]


class _NonSeekableBinaryReader(io.BufferedIOBase):
    """Wrap a streaming binary file object (such as tarfile.ExFileObject in r|* mode) so
    io.TextIOWrapper does not crash calling seekable() on tarfile._Stream in Python 3.14."""

    def __init__(self, raw: object) -> None:
        self._raw = raw

    def readable(self) -> bool:
        return True

    def seekable(self) -> bool:
        return False

    def read(self, size: int | None = -1) -> bytes:
        return self._raw.read(-1 if size is None else size)  # type: ignore[union-attr]

    def read1(self, size: int = -1) -> bytes:
        if hasattr(self._raw, "read1"):
            return self._raw.read1(size)  # type: ignore[union-attr]
        return self._raw.read(size)  # type: ignore[union-attr]


def _iter_ldbc_csv_rows(fobj: object, *, compressed: bool):
    raw_stream = gzip.GzipFile(fileobj=fobj, mode="rb") if compressed else _NonSeekableBinaryReader(fobj)  # type: ignore[arg-type]
    text_stream = io.TextIOWrapper(raw_stream, encoding="utf-8", errors="replace")  # type: ignore[arg-type]
    try:
        reader = csv.DictReader(text_stream, delimiter="|")
        if reader.fieldnames is not None:
            reader.fieldnames = _normalize_csv_headers(reader.fieldnames)
        yield from reader
    finally:
        text_stream.detach()
        if compressed:
            raw_stream.close()  # type: ignore[union-attr]


def conversion_difference(out_nt_zst: Path, params_out: Path, max_rows: int) -> str | None:
    """Why the converted file cannot serve a run with this cap, or None when it can."""
    for path in (out_nt_zst, params_out):
        if not path.exists():
            return f"{path.name} is missing"
    return data_params.difference(conversion_manifest(out_nt_zst), conversion_params(max_rows))


def conversion_manifest(out_nt_zst: Path) -> Path:
    return out_nt_zst.with_name(out_nt_zst.name + ".params.json")


def conversion_params(max_rows: int) -> dict[str, int]:
    return {"max_rows_per_table": max(max_rows, 0)}


def convert_ldbc_tar_zst_to_nt(tar_zst: Path, out_nt_zst: Path, params_out: Path, max_rows: int, dry_run: bool) -> Path:
    """Convert the archive's CSV tables, at most max_rows rows of each when it is above 0.

    A table's rows count across all of its part files, in archive order, and the sample
    query parameters come from its first rows. The caller holds the work directory's lock."""
    if not dry_run and out_nt_zst.exists():
        reason = conversion_difference(out_nt_zst, params_out, max_rows)
        if reason is None:
            common.log(f"reusing converted LDBC SNB RDF {out_nt_zst.name}")
            return out_nt_zst
        common.log(f"converting {out_nt_zst.name} again: {reason}")
    if dry_run:
        common.log(f"[dry-run] stream-convert LDBC CSV tables inside {tar_zst.name} -> {out_nt_zst}")
        return out_nt_zst

    zstd = shutil.which("zstd") or "zstd"
    out_nt_zst.parent.mkdir(parents=True, exist_ok=True)
    part = out_nt_zst.with_suffix(".zst.part")
    dec = subprocess.Popen([zstd, "-dc", str(tar_zst)], stdout=subprocess.PIPE)
    enc = subprocess.Popen([zstd, "-q", "-T0", "-f", "-o", str(part)], stdin=subprocess.PIPE)
    assert dec.stdout is not None and enc.stdin is not None

    sample_meta: dict[str, str] = dict(DEFAULT_PARAMS)
    seen_countries: list[str] = []
    seen_knows_pair = False
    table_rows: dict[str, int] = {}
    triples = 0

    def emit(s: str, p: str, o: str) -> None:
        nonlocal triples
        enc.stdin.write(f"{s} {p} {o} .\n".encode("utf-8"))
        triples += 1

    complete = False
    try:
        with tarfile.open(fileobj=dec.stdout, mode="r|*") as tf:
            for member in tf:
                if not member.isfile() or not _is_csv_member(member.name):
                    continue
                table = _table_name_for_member(member.name)
                if 0 < max_rows <= table_rows.get(table, 0):
                    continue
                fobj = tf.extractfile(member)
                if fobj is None:
                    continue
                for row in _iter_ldbc_csv_rows(fobj, compressed=member.name.endswith(".csv.gz")):
                    row_n = table_rows.get(table, 0) + 1
                    if max_rows > 0 and row_n > max_rows:
                        break
                    table_rows[table] = row_n
                    if table == "Person":
                        pid = row.get("id", "")
                        if not pid:
                            continue
                        if row_n == 1:
                            sample_meta["personId"] = pid
                            if not seen_knows_pair:
                                sample_meta["person1Id"] = pid
                            if row.get("firstname"):
                                sample_meta["firstName"] = row["firstname"]
                        elif row_n == 2 and not seen_knows_pair:
                            sample_meta["person2Id"] = pid
                        s = _uri(SN, f"pers{pid}")
                        emit(s, _uri(RDF, "type"), _uri(SNVOC, "Person"))
                        for col, pred, dt in (
                            ("firstname", "firstName", None),
                            ("lastname", "lastName", None),
                            ("gender", "gender", None),
                            ("birthday", "birthday", XSD + "date"),
                            ("creationdate", "creationDate", XSD + "dateTime"),
                            ("locationip", "locationIP", None),
                            ("browserused", "browserUsed", None),
                        ):
                            if row.get(col):
                                emit(s, _uri(SNVOC, pred), _nt_lit(row[col], dt))
                        if row.get("locationcityid"):
                            emit(s, _uri(SNVOC, "isLocatedIn"), _uri(SN, f"place{row['locationcityid']}"))
                        for lang in (row.get("language") or row.get("languages") or "").split(";"):
                            if lang:
                                emit(s, _uri(SNVOC, "speaks"), _nt_lit(lang))
                        for em in (row.get("email") or row.get("emails") or "").split(";"):
                            if em:
                                emit(s, _uri(SNVOC, "email"), _nt_lit(em))
                    elif table in ("Post", "Comment"):
                        mid = row.get("id", "")
                        if not mid:
                            continue
                        if row_n == 1:
                            sample_meta["messageId"] = mid
                        s = _uri(SN, f"msg{mid}")
                        emit(s, _uri(RDF, "type"), _uri(SNVOC, table))
                        if row.get("creationdate"):
                            emit(s, _uri(SNVOC, "creationDate"), _nt_lit(row["creationdate"], XSD + "dateTime"))
                        if row.get("length"):
                            emit(s, _uri(SNVOC, "length"), _nt_lit(row["length"], XSD + "integer"))
                        if row.get("content"):
                            emit(s, _uri(SNVOC, "content"), _nt_lit(row["content"]))
                        if row.get("creatorpersonid"):
                            emit(s, _uri(SNVOC, "hasCreator"), _uri(SN, f"pers{row['creatorpersonid']}"))
                        if row.get("locationcountryid"):
                            emit(s, _uri(SNVOC, "isLocatedIn"), _uri(SN, f"place{row['locationcountryid']}"))
                        if table == "Post" and row.get("containerforumid"):
                            emit(_uri(SN, f"forum{row['containerforumid']}"), _uri(SNVOC, "containerOf"), s)
                        if table == "Comment":
                            parent = row.get("parentpostid") or row.get("parentcommentid")
                            if parent:
                                emit(s, _uri(SNVOC, "replyOf"), _uri(SN, f"msg{parent}"))
                    elif table == "Forum":
                        fid = row.get("id", "")
                        if not fid:
                            continue
                        s = _uri(SN, f"forum{fid}")
                        emit(s, _uri(RDF, "type"), _uri(SNVOC, "Forum"))
                        if row.get("title"):
                            emit(s, _uri(SNVOC, "title"), _nt_lit(row["title"]))
                        if row.get("creationdate"):
                            emit(s, _uri(SNVOC, "creationDate"), _nt_lit(row["creationdate"], XSD + "dateTime"))
                        if row.get("moderatorpersonid"):
                            emit(s, _uri(SNVOC, "hasModerator"), _uri(SN, f"pers{row['moderatorpersonid']}"))
                    elif table == "Place":
                        plid = row.get("id", "")
                        if not plid:
                            continue
                        s = _uri(SN, f"place{plid}")
                        if row.get("type"):
                            emit(s, _uri(RDF, "type"), _uri(SNVOC, row["type"].capitalize()))
                            if row["type"].lower() == "country" and row.get("name"):
                                cname = row["name"]
                                if cname not in seen_countries:
                                    seen_countries.append(cname)
                                    if len(seen_countries) == 1:
                                        sample_meta["country"] = cname
                                        sample_meta["countryName"] = cname
                                        sample_meta["countryXName"] = cname
                                    elif len(seen_countries) == 2:
                                        sample_meta["countryYName"] = cname
                        if row.get("name"):
                            emit(s, _uri(FOAF, "name"), _nt_lit(row["name"]))
                        if row.get("partofplaceid"):
                            emit(s, _uri(SNVOC, "isPartOf"), _uri(SN, f"place{row['partofplaceid']}"))
                    elif table == "Tag":
                        tid = row.get("id", "")
                        if not tid:
                            continue
                        s = _uri(SN, f"tag{tid}")
                        emit(s, _uri(RDF, "type"), _uri(SNVOC, "Tag"))
                        if row.get("name"):
                            emit(s, _uri(FOAF, "name"), _nt_lit(row["name"]))
                            if row_n == 1:
                                sample_meta["tag"] = row["name"]
                                sample_meta["tagName"] = row["name"]
                        if row.get("typetagclassid"):
                            emit(s, _uri(RDF, "type"), _uri(SN, f"tagclass{row['typetagclassid']}"))
                    elif table == "TagClass":
                        tcid = row.get("id", "")
                        if not tcid:
                            continue
                        s = _uri(SN, f"tagclass{tcid}")
                        emit(s, _uri(RDF, "type"), _uri(SNVOC, "TagClass"))
                        if row.get("name"):
                            emit(s, _uri(FOAF, "name"), _nt_lit(row["name"]))
                            if row_n == 1:
                                sample_meta["tagClass"] = row["name"]
                                sample_meta["tagClassName"] = row["name"]
                        if row.get("subclassoftagclassid"):
                            emit(s, _uri(SNVOC, "isSubclassOf"), _uri(SN, f"tagclass{row['subclassoftagclassid']}"))
                    elif table == "Person_knows_Person":
                        p1, p2 = row.get("person1id", ""), row.get("person2id", "")
                        if p1 and p2:
                            if not seen_knows_pair:
                                sample_meta["person1Id"] = p1
                                sample_meta["person2Id"] = p2
                                seen_knows_pair = True
                            u1, u2 = _uri(SN, f"pers{p1}"), _uri(SN, f"pers{p2}")
                            emit(u1, _uri(SNVOC, "directKnows"), u2)
                            emit(u2, _uri(SNVOC, "directKnows"), u1)
                    elif table == "Person_hasInterest_Tag":
                        p1, t1 = row.get("personid", ""), row.get("tagid", "")
                        if p1 and t1:
                            emit(_uri(SN, f"pers{p1}"), _uri(SNVOC, "hasInterest"), _uri(SN, f"tag{t1}"))
                    elif table in ("Post_hasTag_Tag", "Comment_hasTag_Tag"):
                        m1 = row.get("postid") or row.get("commentid") or ""
                        t1 = row.get("tagid", "")
                        if m1 and t1:
                            emit(_uri(SN, f"msg{m1}"), _uri(SNVOC, "hasTag"), _uri(SN, f"tag{t1}"))
                    elif table in ("Person_likes_Post", "Person_likes_Comment"):
                        p1 = row.get("personid", "")
                        m1 = row.get("postid") or row.get("commentid") or ""
                        if p1 and m1:
                            like_node = f"_:like_{p1}_{m1}"
                            emit(_uri(SN, f"pers{p1}"), _uri(SNVOC, "likes"), like_node)
                            pred = "hasPost" if "Post" in table else "hasComment"
                            emit(like_node, _uri(SNVOC, pred), _uri(SN, f"msg{m1}"))
        # tarfile stops at the end-of-archive marker, and takes a stream that is cut at a
        # member boundary for a whole archive. The decoder reads its input to the end only
        # when its output is read to the end, and then its exit status tells the two apart.
        while dec.stdout.read(1 << 20):
            pass
        enc.stdin.close()
        complete = True
    finally:
        dec.stdout.close()
        with contextlib.suppress(BrokenPipeError):
            enc.stdin.close()
        dec_rc, enc_rc = dec.wait(), enc.wait()
        if not complete or dec_rc != 0 or enc_rc != 0:
            part.unlink(missing_ok=True)
    if dec_rc != 0 or enc_rc != 0:
        common.die(f"zstd failed while converting LDBC SNB data (decoder exit {dec_rc}, encoder exit {enc_rc})")

    manifest = conversion_manifest(out_nt_zst)
    manifest.unlink(missing_ok=True)
    part.replace(out_nt_zst)
    params_out.write_text(json.dumps(sample_meta, indent=2) + "\n")
    digest = common.sha256_file(out_nt_zst)
    common.record_checksums(out_nt_zst.parents[1], {str(out_nt_zst.relative_to(out_nt_zst.parents[1])): digest})
    data_params.write(manifest, conversion_params(max_rows))
    common.log(f"converted LDBC SNB -> {out_nt_zst.name}: {triples:,} triples, sha256={digest[:16]}...")
    return out_nt_zst


GRAPHDB_SKIP_QUERIES = {"interactive-complex-13", "interactive-complex-14"}


def _find_graphdb_service_block(rq: str) -> tuple[int, int, str] | None:
    """Find the first `SERVICE <http://www.ontotext.com/path#search> { ... }` block with balanced braces."""
    m = re.search(r"SERVICE\s*<http://www\.ontotext\.com/path#search>\s*\{", rq, flags=re.I)
    if not m:
        return None
    open_brace = m.end() - 1
    i = open_brace
    n = len(rq)
    depth = 0
    while i < n:
        ch = rq[i]
        if ch == "#":
            nl = rq.find("\n", i)
            i = n if nl == -1 else nl + 1
            continue
        if ch == "<":
            end_iri = rq.find(">", i + 1)
            if end_iri != -1 and "\n" not in rq[i:end_iri]:
                i = end_iri + 1
                continue
        if ch in ('"', "'"):
            triple = rq[i : i + 3] == ch * 3
            delim = ch * 3 if triple else ch
            i += len(delim)
            while i < n:
                if rq[i] == "\\":
                    i += 2
                    continue
                if rq.startswith(delim, i):
                    i += len(delim)
                    break
                i += 1
            continue
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return m.start(), i + 1, rq[open_brace + 1 : i]
        i += 1
    return None


def _rewrite_graphdb_extensions(rq: str, qname: str = "") -> str | None:
    """Rewrite bounded GraphDB path:search (IC1/IC11) to standard SPARQL 1.1; strip unused path: prefixes (IC5/IC10)."""
    if "http://www.ontotext.com/path#" not in rq:
        return rq
    if qname in GRAPHDB_SKIP_QUERIES or re.search(r"\bpath:(resultBinding|pathIndex)\b", rq):
        return None
    rq = re.sub(r"PREFIX\s+path:\s*<http://www\.ontotext\.com/path#>\s*\n?", "", rq, flags=re.I)

    while True:
        found = _find_graphdb_service_block(rq)
        if found is None:
            break
        start, end, inner = found
        m_max = re.search(r"path:maxPathLength\s+(\d+)", inner)
        if re.search(r"\bpath:shortestPath\b", inner) and not m_max and qname != "interactive-complex-1":
            return None
        max_hops = int(m_max.group(1)) if m_max else 3
        if max_hops < 1 or max_hops > 3:
            return None
        m_src = re.search(r"path:sourceNode\s+(\?[A-Za-z0-9_]+|sn:[A-Za-z0-9_%]+|<[^>]+>)", inner)
        m_dst = re.search(r"path:destinationNode\s+(\?[A-Za-z0-9_]+)", inner)
        m_dist = re.search(r"path:distance(?:Binding)?\s+(\?[A-Za-z0-9_]+)", inner)
        src = m_src.group(1) if m_src else "?src"
        dst = m_dst.group(1) if m_dst else "?dst"
        hop_paths = ["/".join(["snvoc:directKnows"] * h) for h in range(1, max_hops + 1)]
        if m_dist:
            dist = m_dist.group(1)
            group_vars = f"{src} {dst}" if src.startswith("?") else dst
            select_vars = (
                f"{src} {dst} (MIN(?_ldbc_d) AS {dist})" if src.startswith("?") else f"{dst} (MIN(?_ldbc_d) AS {dist})"
            )
            branches = [
                f"{{ {src} {hp} {dst} . BIND({h} AS ?_ldbc_d) }}"
                for h, hp in enumerate(hop_paths, start=1)
            ]
            union_body = "\n    UNION ".join(branches)
            replacement = (
                f"{{ SELECT {select_vars} WHERE {{\n"
                f"    {union_body}\n"
                f"    FILTER({dst} != {src})\n"
                f"  }} GROUP BY {group_vars} }}"
            )
        else:
            select_vars = f"{src} {dst}" if src.startswith("?") else dst
            branches = [f"{{ {src} {hp} {dst} . }}" for hp in hop_paths]
            union_body = "\n    UNION ".join(branches)
            replacement = (
                f"{{ SELECT DISTINCT {select_vars} WHERE {{\n"
                f"    {union_body}\n"
                f"    FILTER({dst} != {src})\n"
                f"  }} }}"
            )
        rq = rq[:start] + replacement + rq[end:]

    if "http://www.ontotext.com/path#" in rq or re.search(r"\bpath:[A-Za-z_]", rq):
        return None
    return rq


def substitute_params(text: str, params: dict[str, str], qname: str = "") -> str:
    """Substitute LDBC %param% placeholders without falling back to timestamps on unknown keys."""
    merged = dict(DEFAULT_PARAMS)
    if "personId" in params and "person1Id" not in params:
        merged["person1Id"] = str(params["personId"])
    if "country" in params:
        merged.setdefault("countryName", str(params["country"]))
        merged.setdefault("countryXName", str(params["country"]))
    if "tag" in params and "tagName" not in params:
        merged["tagName"] = str(params["tag"])
    if "tagClass" in params and "tagClassName" not in params:
        merged["tagClassName"] = str(params["tagClass"])
    merged.update({k: str(v) for k, v in params.items()})
    for k, v in merged.items():
        text = text.replace(f"%{k}%", v)
    leftover = sorted(set(re.findall(r"%[A-Za-z0-9_]+%", text)))
    if leftover:
        raise ValueError(f"unsubstituted LDBC parameter(s) in {qname or 'query'}: {', '.join(leftover)}")
    return text


def materialize_queries(workdir: Path, workload: str, params_path: Path, dry_run: bool) -> list[tuple[str, Path]]:
    qraw_dir = workdir / "download" / "queries"
    qout_dir = workdir / "queries"
    params = json.loads(params_path.read_text()) if params_path.exists() else dict(DEFAULT_PARAMS)
    queries: list[tuple[str, Path]] = []
    checksums: dict[str, str] = {}

    if workload in ("interactive", "both"):
        for fname in INTERACTIVE_QUERY_FILES:
            qname = fname.removesuffix(".rq")
            if qname in GRAPHDB_SKIP_QUERIES:
                common.log(f"skipping {qname}: uses GraphDB-proprietary path:search extension not expressible in standard SPARQL 1.1")
                continue
            url = f"{LDBC_INTERACTIVE_RAW}/{fname}"
            out_path = qout_dir / fname
            if dry_run:
                queries.append((qname, out_path))
                continue
            raw_path = qraw_dir / fname
            digest = common.download_file(url, raw_path, dry_run=False)
            checksums[str(raw_path.relative_to(workdir))] = digest
            rewritten = _rewrite_graphdb_extensions(raw_path.read_text(), qname=qname)
            if rewritten is None:
                common.log(f"skipping {qname}: uses unsupported GraphDB path:search extension")
                continue
            qout_dir.mkdir(parents=True, exist_ok=True)
            body = substitute_params(rewritten, params, qname=qname)
            out_path.write_text(body)
            queries.append((qname, out_path))

    if workload in ("bi", "both"):
        for qname, tmpl in BI_QUERIES.items():
            out_path = qout_dir / f"{qname}.rq"
            if not dry_run:
                qout_dir.mkdir(parents=True, exist_ok=True)
                out_path.write_text(substitute_params(tmpl, params, qname=qname).lstrip())
            queries.append((qname, out_path))

    if dry_run:
        common.log(f"[dry-run] LDBC queries ({workload}): {len(queries)} templates ready")
    elif checksums:
        common.record_checksums(workdir, checksums)
    return queries


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    sf = normalize_sf(args)
    workdir = common.resolve_workdir("ldbc-snb", f"sf{sf}", args.workdir)

    if args.dry_run:
        common.log(f"[dry-run] LDBC SNB RDF sf={sf} workload={args.workload} (est_peak_disk≈{SF_EST_GIB[sf]} GiB)")
        common.log(f"[dry-run] archive_url={SF_URLS[sf]}")
        common.log(f"[dry-run] params_url={LDBC_PARAMS_URL}")
        common.log(f"[dry-run] interactive_templates={LDBC_INTERACTIVE_RAW}/ (21 queries) + 10 BI SPARQL queries")
        return run_action(args, sf, workdir)
    if not workdir.exists():
        # Neither action creates the directory to lock it. A fetch can create it from here
        # on, so clean must not look at it again, while verify only reads.
        if args.action == "clean":
            common.log(f"clean: {workdir} does not exist")
            return 0
        if args.action == "verify":
            return run_action(args, sf, workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    try:
        # held over the download, the conversion and the run, which all share the directory
        with data_params.locked(workdir):
            return run_action(args, sf, workdir)
    except data_params.Busy as error:
        common.die(f"{workdir}: {error}")


def run_action(args: argparse.Namespace, sf: str, workdir: Path) -> int:
    scale_label = f"sf{sf}"
    archive_url = SF_URLS[sf]
    tar_path = workdir / "download" / f"bi-sf{sf}-composite-merged-fk.tar.zst"
    params_zip = workdir / "download" / "ldbc-snb-bi-parameters-sf1-to-sf30000.zip"
    nt_path = workdir / "data" / f"ldbc-sf{sf}.nt.zst"
    sample_params = workdir / "data" / f"ldbc-sf{sf}.sample-params.json"
    cap = conversion_params(args.max_rows_per_table)["max_rows_per_table"]

    if args.action == "clean":
        common.clean_workdir(workdir, scope=args.clean_scope, purge_results=args.purge_results, dry_run=args.dry_run)
        return 0
    if args.action == "verify":
        common.verify_workdir(workdir, dry_run=args.dry_run)
        return 0

    if args.action in ("fetch", "all"):
        d1 = common.download_file(archive_url, tar_path, dry_run=args.dry_run)
        d2 = common.download_file(LDBC_PARAMS_URL, params_zip, dry_run=args.dry_run)
        if not args.dry_run:
            common.record_checksums(
                workdir,
                {
                    str(tar_path.relative_to(workdir)): d1,
                    str(params_zip.relative_to(workdir)): d2,
                },
            )
            if zipfile.is_zipfile(params_zip):
                with zipfile.ZipFile(params_zip) as zf:
                    zf.extractall(workdir / "download" / "parameters")
        convert_ldbc_tar_zst_to_nt(tar_path, nt_path, sample_params, args.max_rows_per_table, dry_run=args.dry_run)
        materialize_queries(workdir, args.workload, sample_params, dry_run=args.dry_run)

    if args.action in ("run", "all"):
        if not args.dry_run:
            reason = conversion_difference(nt_path, sample_params, cap)
            if reason:
                common.die(f"{nt_path} does not hold the data of this run: {reason}; run `fetch` with the same options")
        queries = materialize_queries(workdir, args.workload, sample_params, dry_run=args.dry_run)
        spec = common.SuiteRunSpec(
            suite="ldbc-snb",
            scale=scale_label,
            dataset_name="ldbc_snb",
            data_files=[nt_path],
            data_format="nt",
            data_license="Apache-2.0 / LDBC SNB",
            data_params=f"sf={sf} workload={args.workload}" + (f" max_rows_per_table={cap}" if cap else ""),
            queries=queries,
            qlever_settings={"num-triples-per-batch": 5_000_000},
            license_notes=["LDBC SNB datasets & implementations: Apache-2.0 (LDBC / Graph Data Council)"],
        )
        common.run_benchmark_suite(spec, args, workdir)
        common.finalize_workdir(
            workdir,
            verify=(args.action == "all"),
            clean_after=args.clean_after,
            dry_run=args.dry_run,
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
