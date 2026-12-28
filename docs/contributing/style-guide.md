---
description: Page types, structure, prose rules, evidence, templates and the automated check for Sparkles documentation.
---

# Documentation style guide

A reader arrives with a task or a question, and leaves when a page hides its point. These
rules keep the point first and the pages consistent. `scripts/check-doc-style.py` enforces
the patterns that a script can find, and a reviewer judges the rest.

## Page design

### Page types

Give each page one job and start from its template.

- A [tutorial](templates/tutorial.md) teaches a newcomer by building one result from an
  empty store. Every step runs, and every step shows its output.
- A [how-to guide](templates/how-to.md) helps a reader who knows the goal finish one task.
- A [concept page](templates/concept.md) explains how something works and why, without steps.
- A [reference page](templates/reference.md) states every option, default and limit of one
  command, endpoint or format.

Move material that belongs to another type to its own page and link to it.

### Openings

Open with one or two sentences that name the problem and the outcome. Put prerequisites
next, then a working example, then options and limits. A reader who stops after the first
screen should know whether the page is the right one.

Define a term where it first appears. Explain why a mechanism matters before naming its
settings, file formats or algorithms.

### Levels of detail

Each topic has one home at one level. A level links down to the next and does not repeat it.

1. The README and site home say what Sparkles is for and why it matters.
2. A section landing page routes the reader in at most 300 words, without options,
   defaults or code (with an 850-word exception for the Learn book overview).
3. A task or concept page covers one job, usually in 400 to 1,200 words. It gives the common
   case and its main limit.
4. A reference page is complete and has no walkthrough. It links up to the guide.
5. Benchmark reports and design specs hold the evidence.

When two sections state the same fact, keep it where the reader acts on it and link from
the other.

## Structure

### Headings

- Use a noun phrase that names the subject, such as "Resource limits" or "Backup restore".
  A gerund works for a procedure, such as "Restoring a backup".
- Rewrite questions, instructions and fragments. "Why branches exist", "Choose a mode" and
  "What it does not do" become "Purpose of branches", "Mode selection" and "Limits".
- Split a section whose heading resists a noun phrase, since it has more than one subject.
- Group six or more H2 sections under two to four broader ones. An H3 needs a sibling.
- Keep a heading that other pages link to, or follow the
  [steps for moving or retiring a page](documentation-map.md#moving-or-retiring-pages). Section names on the site, such
  as "Get started", stay as they are.

### Subtitles

A page or section has no subtitle by default, and its first sentence does the work of one.
Add a subtitle only when a short, specific description helps a reader choose the page, and
keep it within 12 words. Leave out taglines and slogans, italic or bold lines under a
heading, and a second title after a colon.

The site shows a line under the title only when the frontmatter sets `subtitle`. The
`description` field is required and stays out of the page, since search results and link
previews use it.

### Lists

Use bullets for short parallel items and numbers for steps. A list of terms has the form
`- **Term:** definition`, with a lowercase start and a period at the end. Bold text has no
other regular use. A bold label at the start of a paragraph should be a heading.

Trim the longest item in a list to the length of its neighbours.

### Tables

Use a table when readers compare several items on the same dimensions, or look up a compact
value by row and column. Keep a cell to one or two short sentences, at most 35 words, and a
row to 80.

- Turn a table of short labels beside long prose into a list of terms.
- Group the rows in a list when one column repeats a few values.
- Leave out columns that argue for each row, such as "Why it fits". Explain the choice in
  prose beside the table.

## Prose

### Voice

- Use the imperative for steps in tutorials and how-to guides, such as "Load the file".
- Use plain technical prose in concept and reference pages, with Sparkles or the component
  as the subject. Do not write "you can", and do not use "we" for the reader and the author.
- Write full sentences. Describe the current behaviour, since history belongs in the
  changelog and the spec outcomes.
- Name a thing for what it holds or does. Avoid coined metaphors that a reader must decode.

[The comparison page](../COMPARISON.md) is the reference voice.

### Phrases to rewrite

- **Dashes:** use a period, comma or colon. Avoid chains of colons, semicolons or
  parentheses as well.
- **Marketing words:** `seamless`, `robust`, `powerful`, `comprehensive` and similar words
  praise without evidence. Give the fact or a measurement.
- **Stock verbs:** `leverage`, `unlock`, `empower` and `dive into` hide the action. Name it.
- **Hedges and intensifiers:** `typically`, `in practice`, `essentially` and `actually`
  blur a claim. State the condition, or state the claim alone.
- **Announcements:** cut `This page covers`, `Note that`, `As shown above` and closing
  summaries. Start with the content and stop when it ends.
- **Claims of importance:** `This is critical` needs a consequence, such as what fails.
- **Stock contrasts:** `not just X, but Y`, `no X, no Y` and `where it helps and where it
  does not` add rhythm. Say what is true, then give the exception.
- **Repeated contrasts:** keep "rather than" and ", not" for an alternative that someone
  would choose. Use about one per 100 lines.

A few habits need a reviewer. Cut objections that nobody raised, reasons that restate the
decision, and openers that count the items to come. Words such as `clean`, `modern` and
`flexible` may stay when they carry a technical meaning.

### Commands in prose

Explain in plain English what a feature does and why it matters, then show a command as the
example. A paragraph never opens with a command or a flag. This opening makes the reader
decode the syntax before learning the purpose.

```markdown
`sparkles graph reason run --store db` selects a materialization profile automatically. With
`--profile el` or `--profile dl`, `run` classifies an ontology from a file.
```

This version starts with the purpose and leaves the choices to the reference.

````markdown
Materialization stores inferred facts, so later queries read them like any other data.
Sparkles picks a reasoning profile that suits the ontology.

```sh
sparkles graph reason run --store db
```

The reasoning reference lists the other profiles.
````

- Put a command in a fenced block of its own. Inline code suits a short name, such as
  `sparkles tools fmt` or `--strict`, and never a whole command with its arguments.
- Keep lists of flags and subcommands in the reference. A paragraph or list item outside it
  holds at most four code spans and two flags.
- Show only commands that a reader would run for the task at hand, with plausible file names
  and data. Leave out a command that exists to demonstrate an option.

### Portable Markdown

- Write one `# Title`, and do not skip heading levels.
- Use Markdown headings, links, images and tables. Raw HTML does not render everywhere.
- Name the language of every code fence. Keep prompts out of commands.
- Never link to private working notes, or to a path that exists on one machine.

## Evidence and visuals

### Claims and examples

- Pair a comparison with its baseline, unit, workload and host. Give both values before the
  ratio, and link to the report.
- Say what a measurement does not show. A benchmark result is not a production result.
- Separate what was observed from what was inferred, and name what is unknown.
- Show real commands and real output, trimmed to the lines that matter. Label output that is
  shortened, altered or made up.

### Diagrams and screenshots

- Draw a diagram when readers would otherwise have to rebuild a path, sequence, state change
  or layout from prose. Use a `mermaid` fence and include only the parts the text uses.
- Raise the question before the visual, and follow it with the consequence. Do not retell
  the picture.
- Write a caption or alternative text that states the point.
- Put a chart before its tables. Label units, and do not rely on colour alone.
- Use a screenshot when the place in the interface matters. Use text for settings and
  commands.

## Review

### Review passes

1. **Purpose:** the first screen names the reader's task and outcome.
2. **Evidence:** each claim has a source, a measurement or a stated limit.
3. **Structure:** each section has one subject and one home.
4. **Prose:** each explanation starts in plain English, and the phrases above are gone.
5. **Compression:** paragraphs that reach the same conclusion are merged. Citations, limits
   and open questions stay.

### Automated check

Run the style check on the pages a change touches, then the link and path checks.

```sh
python3 scripts/check-doc-style.py --changed
python3 scripts/check-doc-style.py docs/features/paths-and-graph-algorithms.md
python3 scripts/check-doc-links.py
python3 scripts/check-doc-paths.py
```

The first command compares the working tree with `origin/main`. It reports only the lines
the change adds or edits, together with problems that belong to a whole page. Another base
can follow the flag. A path checks the whole page. Without arguments the script checks the pages
that already meet this guide, which is what `mise run lint:doc-paths` runs. Inline code is
exempt from the wording rules, so a page can still name a word.
