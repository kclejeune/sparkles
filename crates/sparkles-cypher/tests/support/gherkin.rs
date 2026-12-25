//! The part of Gherkin that the TCK uses: backgrounds, scenarios, outlines with their
//! examples, doc strings and tables.

#[derive(Clone, Debug, Default)]
pub struct Step {
    pub text: String,
    pub doc: String,
    pub table: Vec<Vec<String>>,
}

#[derive(Clone, Debug, Default)]
pub struct Scenario {
    /// `Match1[3]`, or `Match1[3]#2` for the second example of an outline
    pub key: String,
    pub title: String,
    pub steps: Vec<Step>,
}

/// The cells of a table row, without their escapes.
fn cells(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cell = String::new();
    let mut chars = line.trim().chars().skip(1).peekable();
    while let Some(c) = chars.next() {
        match (c, chars.peek()) {
            ('\\', Some('|')) => {
                cell.push('|');
                chars.next();
            }
            ('\\', Some('\\')) => {
                cell.push('\\');
                chars.next();
            }
            ('\\', Some('n')) => {
                cell.push('\n');
                chars.next();
            }
            ('|', _) => out.push(std::mem::take(&mut cell).trim_matches(' ').to_string()),
            _ => cell.push(c),
        }
    }
    out
}

struct Outline {
    scenario: Scenario,
    outline: bool,
    examples: Vec<Vec<Vec<String>>>,
}

pub fn scenarios(feature: &str, text: &str) -> Vec<Scenario> {
    let mut background: Vec<Step> = Vec::new();
    let mut found: Vec<Outline> = Vec::new();
    let mut in_examples = false;
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with('@') {
            continue;
        }
        let title = t
            .strip_prefix("Scenario Outline:")
            .map(|r| (r, true))
            .or_else(|| t.strip_prefix("Scenario:").map(|r| (r, false)));
        if let Some((title, outline)) = title {
            let title = title.trim();
            let number = title
                .split_once(']')
                .map_or("[?", |(n, _)| n)
                .trim_start_matches('[');
            in_examples = false;
            found.push(Outline {
                scenario: Scenario {
                    key: format!("{feature}[{number}]"),
                    title: title.to_string(),
                    steps: background.clone(),
                },
                outline,
                examples: Vec::new(),
            });
            continue;
        }
        if t.starts_with("Examples:") {
            in_examples = true;
            found
                .last_mut()
                .expect("examples follow an outline")
                .examples
                .push(Vec::new());
            continue;
        }
        if t.starts_with('|') {
            let row = cells(t);
            if in_examples {
                let last = found.last_mut().and_then(|o| o.examples.last_mut());
                last.expect("a table of examples").push(row);
            } else {
                current(&mut found, &mut background).table.push(row);
            }
            continue;
        }
        if t == "\"\"\"" {
            let indent = line.len() - line.trim_start().len();
            let mut doc = Vec::new();
            for line in lines.by_ref() {
                if line.trim() == "\"\"\"" {
                    break;
                }
                let blank = line.len() - line.trim_start().len();
                doc.push(&line[blank.min(indent)..]);
            }
            current(&mut found, &mut background).doc = doc.join("\n");
            continue;
        }
        let step = ["Given ", "When ", "Then ", "And ", "But "]
            .iter()
            .find_map(|w| t.strip_prefix(w));
        if let Some(step) = step {
            let steps = match found.last_mut() {
                Some(o) => &mut o.scenario.steps,
                None => &mut background,
            };
            steps.push(Step {
                text: step.trim().to_string(),
                ..Default::default()
            });
        }
    }
    found.into_iter().flat_map(expand).collect()
}

fn current<'a>(found: &'a mut [Outline], background: &'a mut [Step]) -> &'a mut Step {
    match found.last_mut() {
        Some(o) => o.scenario.steps.last_mut(),
        None => background.last_mut(),
    }
    .expect("a step comes before its table or text")
}

/// The scenarios of an outline, one for each example.
fn expand(o: Outline) -> Vec<Scenario> {
    if !o.outline {
        return vec![o.scenario];
    }
    let mut out = Vec::new();
    for table in &o.examples {
        let Some((names, rows)) = table.split_first() else {
            continue;
        };
        for row in rows {
            let fill = |s: &str| {
                names
                    .iter()
                    .zip(row)
                    .fold(s.to_string(), |s, (n, v)| s.replace(&format!("<{n}>"), v))
            };
            out.push(Scenario {
                key: format!("{}#{}", o.scenario.key, out.len() + 1),
                title: o.scenario.title.clone(),
                steps: o
                    .scenario
                    .steps
                    .iter()
                    .map(|s| Step {
                        text: fill(&s.text),
                        doc: fill(&s.doc),
                        table: s
                            .table
                            .iter()
                            .map(|r| r.iter().map(|c| fill(c)).collect())
                            .collect(),
                    })
                    .collect(),
            });
        }
    }
    out
}
