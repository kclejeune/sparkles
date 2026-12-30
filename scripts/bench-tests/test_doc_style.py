"""Exercise the documentation style check (scripts/check-doc-style.py)."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import contextlib
import importlib.util
import io
import os
import subprocess
import tempfile
from pathlib import Path
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("doc_style", ROOT / "scripts/check-doc-style.py")
ds = importlib.util.module_from_spec(spec)
spec.loader.exec_module(ds)


def found(text, name="docs/page.md"):
    """The (line, rule) pairs of a page, without the messages."""
    return [(line, rule) for line, rule, _ in ds.check_text(name, text)]


def page(body):
    return "# Title\n\n" + body


class PageRules(unittest.TestCase):
    def test_a_plain_page_passes(self):
        self.assertEqual(found(page("Load a [file](a.md), see <https://example.org/a>.\n\n## Next\n")), [])

    def test_raw_html_is_found_on_its_line(self):
        for tag in ('<a id="x"></a>', "<br>", "<br/>", "</details>", '<img src="a.png"\n  alt="A">', "<name>"):
            with self.subTest(tag=tag):
                self.assertIn((3, "raw-html"), found(page(f"Text {tag}\n")))

    def test_learn_allows_only_bare_details_and_summary_tags(self):
        block = "<details>\n<summary>Reveal answer</summary>\n\nAn answer.\n\n</details>\n"
        for name in ("docs/learn/chapter.md", "docs/learn/use-cases/ops.md"):
            with self.subTest(name=name):
                self.assertEqual(found(page(block), name), [])
        for name in ("docs/page.md", "docs/features/a.md", "docs/learn-extra/a.md"):
            with self.subTest(rejected_name=name):
                self.assertEqual(
                    [(line, rule) for line, rule in found(page(block), name) if rule == "raw-html"],
                    [(3, "raw-html"), (4, "raw-html"), (4, "raw-html"), (8, "raw-html")],
                )
        for tag in ("<details open>", '<details class="x">', "<details >", "<details/>",
                    '<summary id="a">', "<DETAILS>", "</SUMMARY>", "<br>", '<div class="x">'):
            with self.subTest(rejected_tag=tag):
                self.assertIn((3, "raw-html"), found(page(f"Text {tag}\n"), "docs/learn/chapter.md"))

    def test_code_comments_and_escapes_are_not_html(self):
        for body in ("Use `<br>` here.\n", "``a ` <br>``\n", "<!-- <br> -->\n", r"A \<name> here." + "\n",
                     "```html\n<br>\n```\n", "~~~\n```\n<br>\n~~~\n", "- Item\n\n  ```html\n  <br>\n  ```\n",
                     "When a < b and c > d.\n", "A <b\n\nc> d.\n"):
            with self.subTest(body=body):
                self.assertEqual(found(page(body)), [])

    def test_a_fence_ends_only_at_a_matching_fence(self):
        self.assertEqual(found(page("````md\n```\n<br>\n```\n````\n\n<br>\n")), [(9, "raw-html")])

    def test_frontmatter_is_exempt_and_keeps_line_numbers(self):
        self.assertEqual(found("---\ndescription: A <br> tag\n---\n\n# Title\n\n<br>\n"), [(7, "raw-html")])

    def test_wording(self):
        for body in ("A seamless setup.\n", "It is worth\nnoting that it runs.\n", "In this guide, we load data.\n",
                     "Let's dive in.\n", "Not supported (yet).\n", "You can load it.\n", "Done. You can load it.\n",
                     "- You can load it.\n", "1. You can load it.\n", "> You can load it.\n",
                     "| A | B |\n|---|---|\n| x | You can load it |\n"):
            with self.subTest(body=body):
                self.assertEqual([rule for _, rule in found(page(body))], ["wording"])

    def test_wording_reports_the_line_of_the_phrase(self):
        self.assertEqual(found(page("One line.\n\nA world-class store.\n")), [(5, "wording")])

    def test_ordinary_technical_wording_passes(self):
        self.assertEqual(found(page("A reader that you can stop. The next generation of files is generally available.\n"
                                    "Run `seamless`, see [the page](seamless.md).\n")), [])

    def test_stock_phrases(self):
        for body in ("A robust store.\n", "It leverages an index.\n", "It harnesses the cache.\n",
                     "It is more efficient.\n", "This typically works.\n", "It is essentially a cache.\n",
                     "Note that it stops.\n", "This page covers loading.\n", "Then we can load it.\n",
                     "As shown above, it stops.\n", "Done. This is critical.\n", "In summary, it runs.\n",
                     "It is not just a store, but a\nplatform.\n", "No setup, no servers.\n",
                     "It shows where it helps and where it does not.\n"):
            with self.subTest(body=body):
                self.assertEqual([rule for _, rule in found(page(body))], ["wording"])

    def test_technical_uses_of_stock_words_pass(self):
        self.assertEqual(found(page("The harness the tests use is more efficient than the old one. It unlocks the file.\n"
                                    "It checks every row, not only the first. It ran with zero timeouts, zero errors.\n"
                                    "A clean shutdown closes the log. It records what ran and when it stopped.\n")), [])

    def test_dashes(self):
        for body in ("A store \u2014 a fast one.\n", "A store\u2014fast.\n", "A store \u2013 fast.\n", "A store -- fast.\n"):
            with self.subTest(body=body):
                self.assertEqual(found(page(body)), [(3, "em-dash")])
        self.assertEqual(found(page("Pages 1\u20132 of `a \u2014 b`.\n\n| A | B |\n|---|---|\n| \u2014 | \u2014 \u00a7 |\n")), [])

    def test_labels(self):
        for body in ("**Memory.** It grows.\n", "**Memory:** it grows.\n", "**Memory**: it grows.\n",
                     "- **Memory.** It grows.\n", "1. **Memory.** It grows.\n"):
            with self.subTest(body=body):
                self.assertEqual(found(page(body)), [(3, "label")])
        self.assertEqual(found(page("- **Memory:** it grows.\n- **Search** owns this.\n\n> **Experimental.** Keep a copy.\n")), [])

    def test_titles(self):
        for title in ("What it does", "Why branches exist", "How it works", "Is it safe?", "Choose a mode",
                      "Configure", "Load the data", "Test the query", "Install a server", "Browse the guides", "Use it with Jena"):
            with self.subTest(title=title):
                self.assertEqual(found(page(f"## {title}\n")), [(3, "title")])
        for title in ("Get started", "Why Sparkles", "Limits", "Use cases", "How-to guides", "Load balancing", "Install", "Test suites", "Preview limits", "Restore points", "Find results", "Write previews",
                      "Open standards", "Restoring a backup", "Query path", "Compare"):
            with self.subTest(title=title):
                self.assertEqual(found(page(f"## {title}\n")), [])

    def test_code_first(self):
        for body in ("`sparkles reason run` selects a profile.\n", "With `--profile el`, it classifies.\n",
                     "Use the `sparkles\nload` command.\n", "`compare` matches graphs.\n", "`--fix` edits files.\n"):
            with self.subTest(body=body):
                self.assertEqual(found(page(body)), [(3, "code-first")])
                self.assertEqual(found(page(body), "docs/reference/cli.md"), [])
        for body in ("The formatter keeps comments. Run `sparkles fmt`.\n", "`sparkles` is one binary.\n",
                     "- `sparkles load` adds data.\n", "The `index` holds terms.\n", "`?name` is a variable.\n",
                     "## `sparkles load`\n", "```sh\nsparkles load\n```\n"):
            with self.subTest(body=body):
                self.assertEqual(found(page(body)), [])

    def test_whole_commands_belong_in_a_fence(self):
        for code in ("sparkles reason run --loc db", "pnpm --dir website run build", "sparkles fmt --check --diff",
                     "--loc db --profile el", "sparkles\nload --create --loc db"):
            with self.subTest(code=code):
                self.assertEqual(found(page(f"Then a reader can run `{code}`.\n")), [(3, "code-inline")])
                self.assertEqual(found(page(f"- Run `{code}`.\n")), [(3, "code-inline")])
        for code in ("sparkles fmt", "sparkles fmt --check", "--profile el", "mise run py:build", "a - b - c - d"):
            with self.subTest(code=code):
                self.assertEqual(found(page(f"Then a reader can run `{code}`.\n")), [])

    def test_code_density(self):
        spans = lambda n: "".join(f"and `a{i}`\n" for i in range(n))
        self.assertEqual(found(page("It reads x\n" + spans(4))), [])
        self.assertEqual(found(page("It reads x\n" + spans(5))), [(8, "code-density")])
        self.assertEqual(found(page("It reads x\n" + spans(5)), "docs/USAGE.md"), [])
        self.assertEqual(found(page("- It reads x\n" + spans(5))), [(8, "code-density")])
        self.assertEqual(found(page("The first form takes `--a` and `--b`.\n\nThe second form takes `--c`.\n")), [])
        self.assertEqual(found(page("The first form takes `--a`, `--b` and `--c d`.\n")), [(3, "code-density")])
        self.assertEqual(found(page("It owns `a/b`, `c.md`, `d/*.md`, `e/`, `f.toml` and `g/h.ts`.\n")), [])

    def test_subtitles(self):
        front = "---\ndescription: {}\nsubtitle: {}\n---\n\n# Title\n\nText.\n"
        self.assertEqual(found(front.format("word " * 30, "word " * 12)), [])
        self.assertEqual(found(front.format("short", "word " * 13)), [(3, "subtitle")])
        for body in ("*A store for everyone*\n", "_A store for everyone._\n", "**A store\nfor everyone**\n"):
            with self.subTest(body=body):
                self.assertEqual(found("# Title\n\n" + body), [(3, "subtitle")])
                self.assertEqual(found("# Title\n" + body), [(2, "subtitle")])
        self.assertEqual(found(page("Text.\n\n*An aside.*\n")), [])
        self.assertEqual(found(page("*Term* starts a sentence, and so does *this*.\n")), [])
        self.assertEqual(found(page("## Storage: immutable indexes with overlays\n")), [(3, "subtitle")])
        self.assertEqual(found(page("## Tier 1: now\n")), [])

    def test_table_shapes(self):
        def table(header, *rows):
            lines = [header, ["---"] * len(header), *rows]
            return page("".join("| " + " | ".join(line) + " |\n" for line in lines))
        self.assertEqual(found(table(["Mode", "Why it fits"], ["a", "b"])), [(3, "table-shape")])
        self.assertEqual(found(table(["Mode", "Effect"], *[[f"m{i}", "word " * 16] for i in range(3)])), [(3, "table-shape")])
        self.assertEqual(found(table(["Area", "Owner"], *[[f"a{i}", f"o{i % 2}"] for i in range(6)])), [(3, "table-shape")])
        self.assertEqual(found(table(["Flag", "Default"], *[[f"f{i}", str(i)] for i in range(6)])), [])
        self.assertEqual(found(table(["A", "B", "C"], *[["a", "b", "word " * 16] for _ in range(6)])), [])

    def test_outline_and_contrast_apply_to_conforming_pages(self):
        sections = page("".join(f"## Part {i}\n\n" for i in range(6)))
        self.assertEqual(found(sections, "docs/features/a.md"), [(13, "outline")])
        self.assertEqual(found(sections, "docs/features/ui-tour.md"), [])
        self.assertEqual(found(sections, "docs/learn/use-cases/a.md"), [(13, "outline")])
        self.assertEqual(found(sections, "docs/learn/chapter.md"), [])
        many_sections = page("".join(f"## Part {i}\n\n" for i in range(13)))
        self.assertEqual(found(many_sections, "docs/features/ui-tour.md"), [(27, "outline")])
        self.assertEqual(found(many_sections, "docs/learn/chapter.md"), [(27, "outline")])
        self.assertEqual(found(sections, "docs/API.md"), [])
        self.assertEqual(found(page("## A\n\n### B\n\n## C\n\n### D\n\n### E\n"), "docs/features/a.md"), [(5, "outline")])
        self.assertEqual(found(page("## A\n\n### B\n\n## C\n\n### D\n\n### E\n"), "docs/learn/chapter.md"), [(5, "outline")])
        contrast = page("It reads a rather than b.\n" * 3)
        self.assertEqual(found(contrast, "docs/features/a.md"), [(1, "contrast")])
        self.assertEqual(found(contrast, "docs/API.md"), [])

    def test_table_cells_and_rows(self):
        def table(*cells):
            return page("| A | B | C |\n|---|---|---|\n| " + " | ".join(cells) + " |\n")
        word = "word "
        self.assertEqual(found(table(word * 35, "b", "c")), [])
        self.assertEqual(found(table(word * 36, "b", "c")), [(5, "table-cell")])
        self.assertEqual(found(table(word * 30, word * 30, word * 30)), [(5, "table-row")])
        self.assertEqual(found(table(word * 34 + r"a \| b", "b", "c")), [(5, "table-cell")])
        self.assertEqual(found(table(word * 20 + "`a | b` " + word * 20, "b", "c")), [(5, "table-cell")])

    def test_links_add_no_words_and_pipes_in_prose_are_not_tables(self):
        link = "[one](https://example.org/a/b/c) "
        self.assertEqual(found(page("| A |\n|---|\n| " + link * 35 + "|\n")), [])
        self.assertEqual(found(page("a | b " + "word " * 100 + "\n")), [])

    def test_private_notes(self):
        self.assertEqual(found(page("See docs/plans/x.md.\n")), [(3, "private-link")])
        self.assertEqual(found(page("See [x](plans/x.md#a).\n")), [(3, "private-link")])
        self.assertEqual(found(page("See [x][n].\n\n[n]: ../plans/x.md\n"), "docs/features/a.md"),
                         [(5, "private-link")])
        self.assertEqual(found(page("See [x](https://example.org/docs/a) and [y](plans.md).\n")), [])

    def test_local_paths(self):
        for body in ("See /home/ana/notes.md.\n", "[x](/Users/ana/a.md)\n", "`/home/ana/db`\n",
                     "[x](file:///srv/a.md)\n", "See file:///srv/a.md.\n"):
            with self.subTest(body=body):
                self.assertEqual([rule for _, rule in found(page(body))], ["local-path"])
        self.assertEqual(found(page("Use `/home/user/db`, `/home/<user>/db` or `file:///srv/a`.\n"
                                    "See https://example.org/home/ana/.\n")), [])

    def test_headings(self):
        self.assertEqual(found("Text.\n"), [(1, "no-title")])
        self.assertEqual(found("## Two\n"), [(1, "heading"), (1, "no-title")])
        self.assertEqual(found("# One\n\n### Three\n"), [(3, "heading")])
        self.assertEqual(found("# One\n\n## Two\n\n### Three\n\n## Two again\n"), [])
        self.assertEqual(found("# One\n\n# Two\n"), [(3, "heading")])
        self.assertEqual(found("# One\n\n```sh\n# comment\n#### deeper\n```\n"), [])

    def test_budgets(self):
        body = page("word " * 300)
        self.assertEqual(found(body, "docs/features/README.md"), [(1, "budget")])
        self.assertEqual(found(body, "docs/learn/README.md"), [])
        self.assertEqual(found(page("word " * 850), "docs/learn/README.md"), [(1, "budget")])
        self.assertEqual(found(body, "docs/features/load.md"), [])
        self.assertEqual(found(page("word " * 1200), "docs/features/load.md"), [(1, "budget")])
        self.assertEqual(found(page("word " * 1200), "docs/features/ui-tour.md"), [])
        self.assertEqual(found(page("word " * 2500), "docs/features/ui-tour.md"), [(1, "budget")])
        self.assertEqual(found(page("word " * 1200), "docs/learn/use-cases/ops.md"), [(1, "budget")])
        self.assertEqual(found(page("word " * 1200), "docs/learn/appendices/page.md"), [(1, "budget")])
        self.assertEqual(found(page("word " * 300), "docs/learn/appendices/page.md"), [])
        self.assertEqual(found(page("word " * 1200), "docs/learn/chapter.md"), [])
        self.assertEqual(found(page("word " * 4500), "docs/learn/chapter.md"), [(1, "budget")])
        self.assertEqual(found(page("word " * 1200), "docs/API.md"), [])
        self.assertEqual(found(page("```\n" + "word " * 400 + "\n```\n"), "docs/features/README.md"), [])

    def test_public_scope(self):
        for name in ("README.md", "docs/API.md", "docs/features/a.md", "docs/benchmarks/watdiv/RESULTS.md"):
            self.assertTrue(ds.is_public(name), name)
        for name in ("AGENTS.md", "docs/plans/a.md", "docs/specs/a.md", "docs/openapi.json", "docs/DEVELOPMENT.md",
                     "docs/benchmarks/watdiv/runs/a/summary.md", "docs/benchmarks/memory/records/a/summary.md"):
            self.assertFalse(ds.is_public(name), name)


class Repository(unittest.TestCase):
    def test_every_budgeted_page_exists_and_is_checked_by_default(self):
        pages = ds.pages_at(ROOT, ds.CONFORMING)
        for name in ds.BUDGETS:
            self.assertIn(name, pages)

    def test_the_conforming_pages_pass(self):
        for name in ds.pages_at(ROOT, ds.CONFORMING):
            with self.subTest(page=name):
                self.assertEqual(ds.check_text(name, (ROOT / name).read_text(encoding="utf-8")), [])


class Modes(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.git("init", "-q", "-b", "main")
        self.write("docs/old.md", "# Old\n\n<br>\n\nPlain.\n")
        self.write("docs/moved.md", "# Moved\n\n<br>\n\n" + "Stays the same.\n" * 20)
        self.commit()

    def git(self, *arguments):
        subprocess.run(["git", *arguments], cwd=self.root, check=True, capture_output=True)

    def commit(self):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "x")

    def write(self, name, text):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def run_check(self, *arguments):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = ds.main(list(arguments), self.root)
        return code, [line.rsplit(": ", 1)[0] for line in out.getvalue().splitlines() if line.count(": ") >= 2], err

    def test_changed_reports_only_the_lines_a_branch_edits(self):
        self.assertEqual(self.run_check("--changed", "main")[0], 0)
        self.write("docs/old.md", "# Old\n\n<br>\n\nPlain <hr>.\n")
        code, findings, _ = self.run_check("--changed", "main")
        self.assertEqual(code, 1)
        self.assertEqual([f.split(": ")[0] for f in findings], ["docs/old.md:5"])

    def test_changed_sees_commits_and_ignores_later_base_commits(self):
        self.git("checkout", "-q", "-b", "lane")
        self.write("docs/old.md", "# Old\n\n<br>\n\nPlain <hr>.\n")
        self.commit()
        self.git("checkout", "-q", "main")
        self.write("docs/moved.md", "# Moved\n")
        self.commit()
        self.git("checkout", "-q", "lane")
        _, findings, _ = self.run_check("--changed", "main")
        self.assertEqual([f.split(": ")[0] for f in findings], ["docs/old.md:5"])

    def test_changed_checks_all_of_an_untracked_page_and_skips_private_ones(self):
        self.write("docs/new page é.md", "# New\n\n<br>\n")
        self.write("docs/plans/note.md", "<br>\n")
        self.write("docs/specs/S.md", "<br>\n")
        _, findings, _ = self.run_check("--changed", "main")
        self.assertEqual([f.split(": ")[0] for f in findings], ["docs/new page é.md:3"])

    def test_changed_handles_renames_deletions_and_page_findings(self):
        self.git("mv", "docs/moved.md", "docs/renamed.md")
        self.assertEqual(self.run_check("--changed", "main")[0], 0)
        self.git("rm", "-q", "docs/old.md")
        self.assertEqual(self.run_check("--changed", "main")[0], 0)
        self.write("docs/renamed.md", (self.root / "docs/renamed.md").read_text().replace("# Moved", "## Moved"))
        _, findings, _ = self.run_check("--changed", "main")
        self.assertTrue(findings and any(": no-title" in f for f in findings), findings)

    def test_changed_ignores_old_heading_problems(self):
        old = "# Old\n\n### Skipped\n\n# Again\n\nPlain.\n"
        self.write("docs/skips.md", old)
        self.commit()
        self.git("checkout", "-q", "-b", "lane")
        self.write("docs/skips.md", old + "\nAn unrelated edit.\n")
        self.assertEqual(self.run_check("--changed", "main")[:2], (0, []))
        self.write("docs/skips.md", old + "\n### New skip\n")
        _, findings, _ = self.run_check("--changed", "main")
        self.assertEqual([f.split(": ")[:2] for f in findings], [["docs/skips.md:9", "heading"]])

    def test_an_added_line_that_looks_like_a_diff_header(self):
        self.write("docs/old.md", "# Old\n\n<br>\n\nPlain.\n++ b/docs/other.md\nThen <hr>.\n")
        _, findings, _ = self.run_check("--changed", "main")
        self.assertEqual([f.split(": ")[0] for f in findings], ["docs/old.md:7"])

    def test_paths_check_whole_pages_and_directories(self):
        _, findings, _ = self.run_check(str(self.root / "docs/old.md"))
        self.assertEqual([f.split(": ")[0] for f in findings], ["docs/old.md:3"])
        _, findings, _ = self.run_check(str(self.root / "docs"))
        self.assertEqual(len(findings), 2)

    def test_unusable_arguments_exit_2(self):
        for arguments in (["--changed", "missing-branch"], ["--changed", ""], [str(self.root / "docs/none.md")], [os.devnull]):
            with self.subTest(arguments=arguments):
                code, _, err = self.run_check(*arguments)
                self.assertEqual(code, 2)
                self.assertIn("check-doc-style:", err.getvalue())


if __name__ == "__main__":
    unittest.main()
