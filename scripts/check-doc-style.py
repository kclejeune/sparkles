#!/usr/bin/env python3
"""Check public documentation against docs/contributing/style-guide.md.

Usage:
  check-doc-style.py                     check the pages that already meet the guide
  check-doc-style.py PATH...             check whole pages, or the pages under a directory
  check-doc-style.py --changed [BASE]    check what the working tree changes since BASE
  check-doc-style.py --all               check every public page

Rules:
  raw-html      an HTML tag outside code (except bare <details>/<summary> in docs/learn/)
  wording       marketing words, hedges, intensifiers, sentences that announce or close a
                section, stock contrasts and "You can"
  em-dash       a dash that stands in for a period, comma or colon
  label         a bold label that opens a paragraph, or a list term that ends in a period
  code-first    a paragraph that opens with a command or flag before it says what happens
  code-inline   a whole command in prose, with two flags or more than three words
  code-density  a paragraph or list item with more than four code spans or two flags
  title         a heading that is a question, an instruction or a "what it does" fragment
  subtitle      a subtitle above 12 words, a styled tagline under a heading, or a heading
                whose text after a colon has four or more words
  table-cell    a table cell above 35 words
  table-row     a table row above 80 words
  table-shape   a table that is a list in disguise, or a column that argues for each row
  private-link  a link to, or a mention of, the private notes in docs/plans/
  local-path    a home directory of one machine, or a file:// address outside code
  no-title      a page without an H1
  heading       a repeated H1, or a skipped level
  outline       six or more H2 sections, or a single H3 under an H2
  contrast      more than one "rather than" or ", not" in 100 lines, above two on a page
  budget        a page above its word budget

Fenced code, inline code, HTML comments and frontmatter are exempt from every rule except
private-link, local-path and the code rules, which read inline code. Reference pages and benchmark
reports are exempt from the code rules, and file paths do not count towards the density. The word counts leave out link targets.

--changed compares the working tree, untracked files included, with the merge base of HEAD
and BASE (origin/main by default). It reports the findings on added or edited lines, so an
older page can be edited before all of it meets the guide. No-title, outline, contrast and
budget findings belong to the page and are always reported for a changed page. The outline
and contrast rules apply only to the pages that already meet the guide.

The check finds patterns. A reviewer still judges evidence, repetition and page order.

Exits 1 and lists `file:line: rule: message` for each finding, or 2 when it cannot run.
"""

import argparse
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
from urllib.parse import unquote, urlsplit

ROOT = Path(__file__).resolve().parent.parent

# Pages that meet the guide in full. A page joins the list when it is rewritten, and a
# directory covers the pages added to it later.
CONFORMING = (
    "docs/README.md",
    "docs/BENCHMARKS.md",
    "docs/CAPABILITIES.md",
    "docs/COMPARISON.md",
    "docs/FEATURES.md",
    "docs/contributing",
    "docs/deploy",
    "docs/features",
    "docs/get-started",
    "docs/learn",
    "docs/reference/README.md",
)

# Working notes, specs, engineering records and raw runs are not product documentation.
NOT_PUBLIC = (
    "docs/plans/",
    "docs/specs/",
    "docs/AUDIT.md",
    "docs/DEVELOPMENT.md",
    "docs/PERFORMANCE-EXPERIMENTS.md",
    "docs/REMOTE-EXECUTORS.md",
    "docs/ROADMAP-DETAILS.md",
)

LANDING_WORDS = 300
LEARN_OVERVIEW_WORDS = 850
TASK_WORDS = 1200
GALLERY_WORDS = 2500
CHAPTER_WORDS = 4500
GALLERY_PAGES = {"docs/features/ui-tour.md"}
BUDGETS = {
    "docs/README.md": LANDING_WORDS,
    "docs/get-started/README.md": LANDING_WORDS,
    "docs/learn/use-cases/README.md": LANDING_WORDS,
    "docs/features/README.md": LANDING_WORDS,
    "docs/features/ui-tour.md": GALLERY_WORDS,
    "docs/learn/README.md": LEARN_OVERVIEW_WORDS,
    "docs/deploy/README.md": LANDING_WORDS,
    "docs/reference/README.md": LANDING_WORDS,
}
# Directories that hold task and concept pages (top-level docs/learn/ chapters take CHAPTER_WORDS).
TASK_DIRS = ("docs/get-started/", "docs/features/", "docs/learn/", "docs/deploy/")

CELL_WORDS = 35
ROW_WORDS = 80
# The mean length of a second column that makes a two-column table a list of terms.
LABEL_WORDS = 15

# Pages that list commands and flags in full.
CODE_HEAVY = ("docs/reference/", "docs/API.md", "docs/USAGE.md", "docs/ENVIRONMENT.md",
              "docs/BENCHMARKING.md", "docs/benchmarks/")
SPANS = 4
FLAGS = 2
COMMAND_WORDS = 3

SUBTITLE_WORDS = 12

PRIVATE = "docs/plans/"
PAGE_RULES = {"no-title", "outline", "contrast", "budget"}
MAX_SECTIONS = 5
GALLERY_MAX_SECTIONS = 12
CHAPTER_MAX_SECTIONS = 12
# /home/user and /home/<user> are placeholders. A file:// address in code can be an example.
HOME_PATH = re.compile(r"(?<![\w.])/(?:home|Users)/(?!(?:user|you|me|username|USER)\b)[\w.-]+")
FILE_URL = re.compile(r"\bfile://", re.IGNORECASE)

# The start of a sentence, list item, cell or quotation. A paragraph starts after two spaces,
# since a line break reads as one space.
START = r"(?:^|(?<=[.!?>|*+-] )|(?<=  ))"
# Each phrase adds no information in technical prose. A word that often has a plain technical
# sense, such as "clean" or "flexible", is left to the reviewer.
WORDING = [
    (re.compile(pattern, re.IGNORECASE), advice)
    for pattern, advice in (
        (r"\b(?:blazing(?:ly)?(?:[ -]fast)?|lightning[ -]fast|cutting[ -]edge|state[ -]of[ -]the[ -]art"
         r"|world[ -]class|best[ -]in[ -]class|next-generation|game[ -]chang(?:er|ing)|industry[ -](?:leading|standard)"
         r"|battle[ -]tested|production-ready|enterprise-grade|revolutionary|seamless(?:ly)?|effortless(?:ly)?"
         r"|comprehensive|robust|powerful|elegant|scalable"
         r"|natural (?:extension|fit|choice))\b",
         "marketing word, state the fact or a measurement"),
        (r"\b(?:supercharge[sd]?|unleash(?:es|ed)?|delv(?:e[sd]?|ing)|div(?:e|es|ing) (?:deep(?:er)? )?into|empower(?:s|ed|ing)?"
         r"|leverag(?:e[sd]?|ing)|harness(?:es|ing) (?:the|its|your)"
         r"|unlock(?:s|ed|ing)? (?:new|the (?:power|value|potential)|insights?|value))\b",
         "stock verb, name the action"),
        (r"\bmore (?:efficient|performant|powerful)\b(?! than\b)", "comparison without a baseline"),
        (r"\b(?:generally(?! available)|typically|broadly speaking|effectively|in practice)\b",
         "hedge, state the condition"),
        (r"\b(?:essentially|fundamentally|truly|literally|ultimately|really|actually)\b", "intensifier, cut it"),
        (r"\b(?:it is|it's|it’s) (?:worth (?:noting|mentioning)|important to (?:note|remember|understand))\b",
         "filler opener, state the point"),
        (START + r"(?:please )?(?:note that|keep in mind|remember that)\b", "filler opener, state the point"),
        (r"\b(?:in this (?:guide|tutorial|section|article|page|document)|on this page),? (?:we|you)\b",
         "announces the page, start with the reason"),
        (r"\bthis (?:section|page|guide|tutorial|article|document) (?:covers|describes|discusses|explains|explores"
         r"|introduces|outlines|shows|walks)\b", "announces the page, start with the subject"),
        (r"\b(?:let's|let’s|we'll|we’ll|we will|we can|now we)\b", "tutorial voice, state the step or the fact"),
        (r"\b(?:look no further|whether you're a|whether you’re a|whether you are a|in today's|in today’s)\b",
         "filler opener, state the point"),
        (r"\b(?:as (?:shown|seen|described) above|the (?:result|difference|point) is:|the result:"
         r"|here(?:'s|’s| is) why)", "stage direction, state the content"),
        (START + r"this (?:is (?:critical|essential|key|crucial|important)|matters)\b", "name the consequence"),
        (START + r"(?:in conclusion|in summary|to sum up|overall,|at the end of the day)", "stock ending, cut it"),
        (r"\bhappy (?:hacking|coding|querying)\b", "stock ending, cut it"),
        (r"\b(?:not (?:just|only|merely)|isn['’]t (?:just|only))\b[^.;:|]{1,80}(?:\bbut\b|\bit['’]s\b)|\bmore than just\b",
         "contrast with a claim nobody made, state what it is"),
        (START + r"(?:no|zero) [\w-]+(?: [\w-]+)?, (?:and )?(?:no|zero) [\w-]+", "stacked negation, state what is present"),
        (r"\b(what|when|where) [^.,;:|]{1,50} and \1 (?:it |they |not\b)[^.,;:|]{0,30}",
         "symmetric contrast, make the claim and give the exception"),
        (r"\(yet\)", "state the current limit"),
        (START + r"(?-i:You can)\b", "make Sparkles or the component the subject"),
    )
]

SUBTITLE = re.compile(r"subtitle:\s*(.*)")
# A paragraph that is all italic or all bold.
TAGLINE = re.compile(r"\s*(\*{1,3}|_{1,3})(?![\s*_])[^*_]+\1\s*")

SPAN = re.compile(r"(?<![`\\])(`+)(?!`)((?:(?!\n[ \t]*\n).)*?)(?<!`)\1(?!`)", re.DOTALL)
FLAG = re.compile(r"(?:^|\s)--?[A-Za-z]")
# A program with arguments, or a flag. The name `sparkles` alone is the product.
COMMAND = re.compile(r"(?:sparkles|mise|mbx|cargo|docker|helm|kubectl|nix|curl|pnpm|python3?) |--?[A-Za-z]")
# Subcommands that name an action when they open a paragraph without an article.
SUBCOMMAND = re.compile(
    r"(?:algo|backup|check|clone|compact|compare|convert|csv|diff|dump|fmt|graphrag|index|infer|lint|load|log|lsp|map|memory"
    r"|patch|qparse|query|reason|reason run|repo|run|serve|shacl|shex|snapshot|stats|update|uparse|validation)$")
PATH = re.compile(r"[\w.*{},-]*/[\w./*{},-]*|[\w.-]+\.[a-z]{1,5}")
# Up to three words, such as "With" or "Pass the", can come before the opening command.
LEAD = re.compile(r" |(?:[A-Za-z]+,? ){1,3}")
BLOCK_START = re.compile(r"\s*(?:#|\||[-*+] |\d+[.)] |>)")

DASH = re.compile(r"—|(?<=\s)(?:–|--)(?=\s)")
LABEL = re.compile(r"^(?:\*\*[^*\n]+(?:[:.]\*\*|\*\*:)|[ \t]*(?:[-*+]|\d+[.)])[ \t]+\*\*[^*\n]+\.\*\*)(?=\s)", re.MULTILINE)
CONTRAST = re.compile(r"\brather than\b|, not\b", re.IGNORECASE)

# The names of the site's sections and standard intro labels, which readers know as labels.
SECTION_NAMES = {"get started", "learn", "compare", "deploy", "why sparkles"}
QUESTION = re.compile(r"(?:what|why|how(?!-)|when|where|who|which|whether|is|are|does|can|should)\b|.*\?$", re.IGNORECASE)
# The second list holds verbs that are also nouns, so an article or preposition decides.
INSTRUCTION = re.compile(
    r"(?:add|avoid|begin|choose|configure|convert|decide|enable|explain|get|give"
    r"|keep|learn|make|migrate|prefer|protect|remove|see|understand)\b"
    r"|(?:adapt|ask|break|browse|build|call|change|check|compare|connect|create|deploy|do|find|follow|format|install|load"
    r"|move|name|open|pick|preview|query|rank|read|restore|retire|review|run|schedule|search|set|start|state|test|tour"
    r"|trace|update|use|work|write) (?:a|an|each|every|for|from|it|one|plain\w*|the|up|with|your)\b",
    re.IGNORECASE)
ARGUMENT_COLUMN = re.compile(r"why\b|rationale$|justification$", re.IGNORECASE)

FENCE = re.compile(r"^(?:[ \t]|>)*(?:[-*+] +|\d+[.)] +)?(`{3,}|~{3,})(.*)$")
# A tag can wrap over lines but not over a blank one.
TAG = re.compile(r"</?[A-Za-z][A-Za-z0-9-]*(?:(?=\s)(?:(?!\n[ \t]*\n)[^<>])*)?/?>")
# Bare disclosure tags permitted in docs/learn/ for collapsible "Check your intuition" answers.
LEARN_HTML_TAGS = frozenset({"<details>", "</details>", "<summary>", "</summary>"})
LINK_TARGET = re.compile(r"\]\(\s*(?:<([^<>\n]*)>|([^\s()]*(?:\([^\s()]*\)[^\s()]*)*))[^()\n]*\)")
DEFINITION = re.compile(r"^ {0,3}\[[^\]]+\]:\s*<?([^\s>]+)>?.*$", re.MULTILINE)
SEPARATOR = re.compile(r"^\s*\|?\s*:?-+:?\s*(?:\|\s*:?-+:?\s*)*\|?\s*$")
WORD = re.compile(r"[^\W_]")


class Unusable(Exception):
    """The check cannot run as asked."""


def blank(text):
    """TEXT with every character but line breaks replaced by a space."""
    return re.sub(r"[^\n]", " ", text)


def mask_blocks(text):
    """Blank the frontmatter and the fenced code, keeping every line number."""
    out = []
    lines = text.splitlines(keepends=True)
    start = 0
    if lines and lines[0].rstrip() == "---":
        for i, line in enumerate(lines[1:], 1):
            if line.rstrip() == "---":
                out = [blank(kept) for kept in lines[: i + 1]]
                start = i + 1
                break
    fence = None
    for line in lines[start:]:
        match = FENCE.match(line.rstrip("\n"))
        if fence:
            out.append(blank(line))
            if (match and match.group(1)[0] == fence[0] and len(match.group(1)) >= len(fence)
                    and not match.group(2).strip()):
                fence = None
        elif match and not (match.group(1)[0] == "`" and "`" in match.group(2)):
            fence = match.group(1)
            out.append(blank(line))
        else:
            out.append(line)
    return "".join(out)


def replace_code(text, fill):
    """Replace inline code spans, which end at a run of as many backticks and stay in one block."""
    return SPAN.sub(lambda m: fill(m.group(0)), text)


def mask_comments(text):
    return re.sub(r"<!--.*?-->", lambda m: blank(m.group(0)), text, flags=re.DOTALL)


def without_targets(text):
    """TEXT without link and image destinations, so that a URL adds no words."""
    text = DEFINITION.sub(lambda m: blank(m.group(0)), text)
    return LINK_TARGET.sub(lambda m: "]" + " " * (len(m.group(0)) - 1), text)


def words(text):
    return sum(1 for token in text.split() if WORD.search(token))


def cells(line):
    """The cells of a table row. An escaped pipe and a pipe in code stay in their cell."""
    line = line.strip().replace(r"\|", "  ")
    line = replace_code(line, lambda code: code.replace("|", " "))
    return [cell.strip() for cell in line.removeprefix("|").removesuffix("|").split("|")]


def tables(lines):
    """Each table in LINES as a list of (line number, cells), the header first."""
    i = 1
    while i < len(lines):
        if "|" in lines[i] and SEPARATOR.match(lines[i]) and "|" in lines[i - 1]:
            rows = [(i, cells(lines[i - 1]))]
            i += 1
            while i < len(lines) and "|" in lines[i]:
                rows.append((i + 1, cells(lines[i])))
                i += 1
            yield rows
        i += 1


def table_shape(rows):
    """Why a table should be prose or a list, or None."""
    header, body = rows[0][1], [row for _, row in rows[1:]]
    for cell in header:
        if ARGUMENT_COLUMN.match(cell):
            return f'the column "{cell}" argues for each row, explain it in prose'
    if len(header) != 2 or any(len(row) != 2 for row in body):
        return None
    if len(body) >= 3 and sum(words(row[1]) for row in body) > LABEL_WORDS * len(body):
        return "short labels beside long prose, use a list of terms"
    if len(body) >= 6 and min(len({row[i] for row in body}) for i in (0, 1)) <= 3:
        return "one column repeats a few values, group the rows in a list"
    return None


def private_target(name, target):
    """Whether TARGET, a link on the page NAME, points into docs/plans."""
    url = urlsplit(target)
    if url.scheme or url.netloc or not url.path or url.path.startswith("/"):
        return False
    path = os.path.normpath(str(PurePosixPath(name).parent / unquote(url.path)))
    return path == "docs/plans" or path.startswith(PRIVATE)


def is_learn_chapter(name):
    """Whether NAME is a top-level textbook chapter under docs/learn/."""
    return (name.startswith("docs/learn/") and name != "docs/learn/README.md"
            and "/" not in name.removeprefix("docs/learn/"))


def budget(name):
    if name in BUDGETS:
        return BUDGETS[name]
    if is_learn_chapter(name):
        return CHAPTER_WORDS
    return TASK_WORDS if name.startswith(TASK_DIRS) else None


def blocks(text):
    """The (offset, text) of each paragraph, list item, heading and table row in TEXT."""
    start, offset, held = 0, 0, ""
    for line in text.splitlines(keepends=True):
        if not line.strip() or BLOCK_START.match(line) or held.lstrip().startswith("#"):
            if held.strip():
                yield start, held
            start, held = offset, ""
        held += line
        offset += len(line)
    if held.strip():
        yield start, held


def check_code(prose):
    """The (offset, rule, message) of paragraphs that lead with, or are packed with, code."""
    for start, block in blocks(prose):
        first = block.lstrip()
        if first.startswith(("#", "|")):
            continue
        spans = list(SPAN.finditer(block))
        if spans and not BLOCK_START.match(block):
            before = " ".join(block[:spans[0].start()].split())
            code = " ".join(spans[0].group(2).split())
            if (LEAD.fullmatch(before + " ") and COMMAND.match(code)) or (not before and SUBCOMMAND.match(code)):
                yield (start + spans[0].start(), "code-first",
                       f"opens with {' '.join(spans[0].group(0).split())}, say what happens and why first")
        for span in spans:
            code = " ".join(span.group(2).split())
            if COMMAND.match(code) and (len(FLAG.findall(code)) > 1
                                        or (code[0] != "-" and len(code.split()) > COMMAND_WORDS)):
                yield start + span.start(), "code-inline", f"`{code[:60]}` is a whole command, use a fenced block"
        counted = [span for span in spans if not PATH.fullmatch(span.group(2).strip())]
        flags = [span for span in spans if FLAG.search(span.group(2))]
        if len(counted) > SPANS:
            yield (start + counted[SPANS].start(), "code-density",
                   f"{len(counted)} code spans, above {SPANS}, move the inventory to a reference page")
        elif len(flags) > FLAGS:
            yield (start + flags[FLAGS].start(), "code-density",
                   f"{len(flags)} flags, above {FLAGS}, move the inventory to a reference page")


def check_subtitles(text, readable):
    """The (line, message) of subtitles that are long or decorative."""
    lines = text.splitlines()
    if lines and lines[0].rstrip() == "---":
        for number, line in enumerate(lines[1:], 2):
            if line.rstrip() == "---":
                break
            if (match := SUBTITLE.match(line)) and words(match[1]) > SUBTITLE_WORDS:
                yield number, f"{words(match[1])} words, above {SUBTITLE_WORDS}, shorten it or leave it out"
    heading = False
    for start, block in blocks(readable):
        first = block.strip()
        number = readable.count("\n", 0, start + len(block) - len(block.lstrip())) + 1
        if heading and TAGLINE.fullmatch(block):
            yield number, "a tagline under a heading, start with the first sentence"
        heading = first.startswith("#")
        if heading and words(first.partition(": ")[2]) >= 4:
            yield number, "a heading with a subtitle, keep the part that names the subject"


def conforming(name):
    return any(name == page or name.startswith(page + "/") for page in CONFORMING)


def check_outline(headings, max_sections=MAX_SECTIONS):
    """Findings on the section tree, given each heading's (line, depth)."""
    sections = [line for line, depth in headings if depth == 2]
    if len(sections) > max_sections:
        yield sections[max_sections], f"{len(sections)} H2 sections, group them under at most {max_sections}"
    children = []
    for line, depth in [*headings, (0, 2)]:
        if depth == 3:
            children.append(line)
        elif depth < 3:
            if len(children) == 1:
                yield children[0], "a single H3 in its section, merge it or add a sibling"
            children = []


def check_text(name, text):
    """The findings on one page as sorted (line, rule, message) tuples."""
    findings = set()
    prose = mask_comments(mask_blocks(text))
    bare = replace_code(prose, blank)
    line_of = lambda offset: text.count("\n", 0, offset) + 1

    for match in TAG.finditer(bare):
        if match.start() == 0 or bare[match.start() - 1] != "\\":
            tag = match.group(0)
            if name.startswith("docs/learn/") and tag in LEARN_HTML_TAGS:
                continue
            findings.add((line_of(match.start()), "raw-html",
                          f"{' '.join(tag.split())[:60]}, use Markdown or code"))

    readable = without_targets(bare)
    for pattern, advice in WORDING:
        # A phrase can wrap, so each line break reads as a space. A blank line leaves two
        # spaces, which mark the start of a paragraph.
        for match in pattern.finditer(readable.replace("\n", " ")):
            findings.add((line_of(match.start()), "wording", f'"{match.group(0)}": {advice}'))
    for match in DASH.finditer(readable):
        start = readable.rfind("\n", 0, match.start()) + 1
        before = readable[start:match.start()].rstrip()
        after = readable[match.end():].split("\n", 1)[0].lstrip()
        # A table cell with a dash and no words has no value.
        if not (before.endswith("|") and "|" in after and not WORD.search(after.split("|", 1)[0])):
            findings.add((line_of(match.start()), "em-dash", "use a period, comma or colon"))
    for match in LABEL.finditer(readable):
        findings.add((line_of(match.start()), "label",
                      f"{' '.join(match.group(0).split())} should be a heading, or a list term that ends in a colon"))
    for rows in tables(without_targets(prose).splitlines()):
        if shape := table_shape(rows):
            findings.add((rows[0][0], "table-shape", shape))
        for number, row in rows:
            counts = [words(cell) for cell in row]
            for count in counts:
                if count > CELL_WORDS:
                    findings.add((number, "table-cell", f"{count} words in a cell, above {CELL_WORDS}"))
            if sum(counts) > ROW_WORDS:
                findings.add((number, "table-row", f"{sum(counts)} words in a row, above {ROW_WORDS}"))

    if not name.startswith(CODE_HEAVY):
        for offset, rule, message in check_code(prose):
            findings.add((line_of(offset), rule, message))

    for number, message in check_subtitles(text, readable):
        findings.add((number, "subtitle", message))

    for number, line in enumerate(text.splitlines(), 1):
        if PRIVATE in line:
            findings.add((number, "private-link", "mentions the private notes"))
        if match := HOME_PATH.search(line):
            findings.add((number, "local-path", f"{match.group(0)} exists on one machine, use a relative path"))
    for match in FILE_URL.finditer(bare):
        findings.add((line_of(match.start()), "local-path", "a file:// address, use a relative link"))
    targets = [(m.start(), m.group(1) or m.group(2) or "") for m in LINK_TARGET.finditer(bare)]
    targets += [(m.start(), m.group(1)) for m in DEFINITION.finditer(bare)]
    for offset, target in targets:
        if private_target(name, target):
            findings.add((line_of(offset), "private-link", "links to the private notes"))

    level = 0
    headings = []
    seen_title = False
    for number, line in enumerate(readable.splitlines(), 1):
        match = re.match(r"^ {0,3}(#{1,6})(?:\s+(.*?))?[\s#]*$", line)
        if not match:
            continue
        depth = len(match.group(1))
        headings.append((number, depth))
        title = (match.group(2) or "").replace("[", "").replace("]", "")
        if title.lower() not in SECTION_NAMES and (QUESTION.match(title) or INSTRUCTION.match(title)):
            findings.add((number, "title", f'"{title}", use a noun phrase'))
        if depth == 1:
            if seen_title:
                findings.add((number, "heading", "a second H1"))
            seen_title = True
        elif not level:
            findings.add((number, "heading", f"the page starts at H{depth}"))
        elif depth > level + 1:
            findings.add((number, "heading", f"H{depth} follows H{level}"))
        level = depth
    if not seen_title:
        findings.add((1, "no-title", "no H1"))

    if conforming(name):
        if is_learn_chapter(name):
            section_limit = CHAPTER_MAX_SECTIONS
        elif name in GALLERY_PAGES:
            section_limit = GALLERY_MAX_SECTIONS
        else:
            section_limit = MAX_SECTIONS
        for number, message in check_outline(headings, max_sections=section_limit):
            findings.add((number, "outline", message))
        contrasts = len(CONTRAST.findall(readable.replace("\n", " ")))
        allowed = max(2, len(text.splitlines()) // 100)
        if contrasts > allowed:
            findings.add((1, "contrast", f'{contrasts} uses of "rather than" and ", not", above {allowed}'))

    limit = budget(name)
    count = words(without_targets(prose))
    if limit and count > limit:
        findings.add((1, "budget", f"{count} words, above {limit}"))
    return sorted(findings)


def is_public(name):
    if name == "README.md":
        return True
    return (name.startswith("docs/") and name.endswith(".md") and not name.startswith(NOT_PUBLIC)
            and not (name.startswith("docs/benchmarks/") and ("/runs/" in name or "/records/" in name)))


def markdown_under(root, directory):
    """The pages under DIRECTORY, without entering the private notes or raw runs."""
    found = []
    for parent, dirs, files in os.walk(root / directory):
        relative = Path(parent).relative_to(root).as_posix()
        dirs[:] = sorted(d for d in dirs if f"{relative}/{d}" not in ("docs/plans", "docs/specs") and d not in ("runs", "records"))
        found += [f"{relative}/{f}" for f in sorted(files) if f.endswith(".md")]
    return found


def pages_at(root, names):
    """Expand NAMES, relative to ROOT, into pages. A missing name is an error."""
    pages = []
    for name in names:
        if (root / name).is_dir():
            pages += markdown_under(root, name)
        elif (root / name).is_file():
            pages.append(name)
        else:
            raise Unusable(f"{name} does not exist")
    return list(dict.fromkeys(pages))


def named_pages(root, arguments):
    """Command-line paths, which are relative to the working directory, as pages."""
    names = []
    for argument in arguments:
        path = Path(argument).resolve()
        if not path.is_relative_to(root):
            raise Unusable(f"{argument} is outside the repository")
        names.append(path.relative_to(root).as_posix())
    return pages_at(root, names)


def git(root, *arguments):
    result = subprocess.run(["git", "-c", "core.quotePath=false", *arguments], cwd=root,
                            capture_output=True, text=True, encoding="utf-8")
    if result.returncode:
        raise Unusable(f"git {arguments[0]} failed: {result.stderr.strip()}")
    return result.stdout


def changed_lines(root, base):
    """The added or edited line numbers of each changed public page, or None for a new file."""
    start = git(root, "merge-base", base, "HEAD").strip()
    diff = git(root, "diff", "--unified=0", "--no-color", "--no-ext-diff", "--no-textconv",
               "--find-renames", "--src-prefix=a/", "--dst-prefix=b/", start, "--", "README.md", "docs")
    changed = {}
    name = None
    remaining = 0
    for line in diff.splitlines():
        if remaining and line.startswith("+"):
            remaining -= 1  # an added line can itself look like a file header
        elif line.startswith("diff --git "):
            name = None
        elif line.startswith("+++ b/"):
            name = line[len("+++ b/"):].rstrip("\t")
            if is_public(name):
                changed[name] = set()
            else:
                name = None
        elif match := re.match(r"@@ -\S+ \+(\d+)(?:,(\d+))? @@", line):
            first, remaining = int(match[1]), int(match[2] or 1)
            if name:
                changed[name].update(range(first, first + remaining))
    for new in git(root, "ls-files", "-z", "--others", "--exclude-standard", "--", "README.md", "docs").split("\0"):
        if new and is_public(new):
            changed[new] = None
    return changed


def report(root, pages, lines=None):
    """Print the findings on PAGES, limited to LINES where given, and return their number."""
    total = 0
    for name in pages:
        kept = lines[name] if lines else None
        for number, rule, message in check_text(name, (root / name).read_text(encoding="utf-8")):
            if kept is None or rule in PAGE_RULES or number in kept:
                print(f"{name}:{number}: {rule}: {message}")
                total += 1
    return total


def main(argv=None, root=ROOT):
    parser = argparse.ArgumentParser(description="Check public documentation against the style guide.")
    parser.add_argument("paths", nargs="*", metavar="PATH", help="a page, or a directory of pages")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--changed", nargs="?", const="origin/main", metavar="BASE",
                      help="check the lines changed since BASE (default: origin/main)")
    mode.add_argument("--all", action="store_true", help="check every public page")
    arguments = parser.parse_args(argv)
    if arguments.paths and (arguments.changed is not None or arguments.all):
        parser.error("give paths, --changed or --all, not two of them")
    lines = None
    try:
        if arguments.changed is not None:
            if not arguments.changed.strip():
                raise Unusable("--changed needs a base, such as origin/main")
            lines = changed_lines(root, arguments.changed)
            pages = sorted(lines)
        elif arguments.all:
            pages = [name for name in pages_at(root, ["README.md", "docs"]) if is_public(name)]
        elif arguments.paths:
            pages = named_pages(root, arguments.paths)
        else:
            pages = pages_at(root, CONFORMING)
        total = report(root, pages, lines)
    except Unusable as error:
        print(f"check-doc-style: {error}", file=sys.stderr)
        return 2
    if total:
        print(f"{total} style findings, see docs/contributing/style-guide.md", file=sys.stderr)
        return 1
    print(f"Checked the style of {len(pages)} documentation pages.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
