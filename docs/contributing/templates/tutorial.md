---
description: Template for a tutorial that builds one result from an empty store.
---

# Tutorial template

Copy the outline below. Title the page after what the reader builds, such as "Tracing a
disputed attribution". Use the imperative for steps.

```markdown
---
description: One sentence that names the result.
---

# Result name

Say what problem the reader has and what will work by the last step. Mention the dataset
and how long the tutorial takes.

## Prerequisites

- List the build, tools and files the steps need.
- Say which directory the commands run in.

## Steps

### Data load

Say in plain English what this step does and why it comes first. Give one command.

    sparkles load --create --store ./db data.ttl

Show the output, and point at the line that matters.

### First question

Continue with one action per section. Explain a new term when the step uses it.

### Effect of a change

Include one step where an edit changes an earlier answer.

## Next steps

Link to the how-to guide or concept that follows from this result.
```

## Publication checklist

- Show only commands that a reader would run for this result.
- Run every command in order from an empty directory and compare the output.
- Keep choices out of the steps. Link to a how-to guide for alternatives.
- Remove any step that does not change what the reader sees.
- Follow the [heading and prose rules](../style-guide.md#structure).
