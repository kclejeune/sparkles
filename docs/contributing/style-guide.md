---
description: House style, page types, templates and the automated check for Sparkles documentation.
---

# Documentation style guide

A reader arrives with a task or a question. Each page should say what it helps with, show
that it works, and then explain the details. This guide sets the rules that keep pages
consistent, and `scripts/check-doc-style.py` checks the ones a script can check.

## Choose a page type

Give each page one job and start from its template.

- A [tutorial](templates/tutorial.md) teaches a newcomer by building one result from an
  empty store. Every step runs, and every step shows its output.
- A [how-to guide](templates/how-to.md) helps a reader who knows the goal finish one task.
- A [concept page](templates/concept.md) explains how something works and why, without steps.
- A [reference page](templates/reference.md) states every option, default and limit of one
  command, endpoint or format.

Move material that belongs to another type to its own page and link to it.

## Start with the reason

Open every page with one or two sentences that name the problem and the outcome. Put
prerequisites next, then a working example, then options and limits. A reader who stops
after the first screen should know whether the page is the right one.

Define a term where it first appears. Explain why a mechanism matters before naming its
settings, file formats or algorithms.

## Disclose detail in layers

Each level links down to the next, and none repeats the one below it.

1. The README and site home say what Sparkles is for.
2. A section landing page routes the reader in at most 300 words.
3. A task or concept page covers one job, usually in 400 to 1,200 words.
4. Reference pages are complete.
5. Benchmark reports and design specs hold the evidence.

Put a chart or a short summary of a measurement before its tables, and link to the report
that gives the workload, host and limits.

## Prefer headings and lists to tables

Use headings when each item needs a sentence or more, and bullets when items are short and
parallel. Use a table only when a reader looks up a compact value by row and column, such
as a measurement, a status code or a default.

Keep a table cell to one or two short sentences, at most 35 words, and a whole row to 80.
A table whose main column is prose should become a list.

## Write plainly

- Use the imperative for steps in tutorials and how-to guides, such as "Load the file".
- Use plain technical prose in concept and reference pages, with Sparkles or the component
  as the subject. Do not write "you can".
- Write full sentences. Avoid fragments that end in a colon and chains of semicolons,
  parentheses or colons.
- State a fact and its limit together. Cut adjectives that promise quality, and give a
  measurement with a link instead.
- Cut sentences that announce the page, restate the previous paragraph or close with a
  summary.
- Describe the current behaviour. History belongs in the changelog and the spec outcomes.

[The comparison page](../COMPARISON.md) is the reference voice.

## Use portable Markdown

- Write one `# Title`, and do not skip heading levels.
- Use Markdown headings, links, images and tables. Raw HTML does not render everywhere.
- Name the language of every code fence. Keep prompts out of commands.
- Never link to private working notes.
- Keep a heading that other pages link to, or follow the
  [rules for moving a section](documentation-map.md#move-a-section).

## Check a page

Run the style check on the pages a change touches, then the link and path checks.

```sh
python3 scripts/check-doc-style.py --changed
python3 scripts/check-doc-style.py docs/guides/analyze.md
python3 scripts/check-doc-links.py
python3 scripts/check-doc-paths.py
```

`--changed` compares the working tree with `origin/main` and reports only the lines the
change adds or edits, together with heading and length problems on those pages. Name
another base after the flag. A path checks the whole page. Without arguments the script
checks the pages that already meet this guide, which is what `mise run lint:doc-paths` runs.
