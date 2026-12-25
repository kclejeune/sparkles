---
description: Template for a reference page that specifies one command, endpoint or format.
---

# Reference page template

Copy the outline below. Title the page with the exact name of the command, endpoint or
format. Write plain technical prose and cover the whole surface.

```markdown
---
description: One sentence that names the interface and what it does.
---

# Exact name

Say what the interface does and when to use it. Link to the guide that teaches it.

## Example

Show one complete request or command with its output.

## Synopsis

Give the full syntax or the method and route.

## Options

Use one heading or bullet per option. State the type, default and effect, and any
interaction with other options. Use a table only when every entry fits a short cell.

## Results

Describe the output, then the exit statuses or response codes.

## Limits

State the bounds, unsupported input and errors that a caller must handle.
```

## Publication checklist

- Compare every option and default with the command help or the OpenAPI document.
- Keep the headings stable, since other pages and tools link to them.
- Leave tutorials and motivation beyond the first paragraph to the guides.
- Follow the [heading and prose rules](../style-guide.md#structure).
