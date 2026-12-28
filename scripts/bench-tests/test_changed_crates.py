"""Exercise the changed-crates selection of `scripts/ci.sh --changed` on a fixed workspace."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import importlib.util
import os
import subprocess
import tempfile
from pathlib import Path
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("changed_crates", ROOT / "scripts/changed-crates.py")
cc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cc)

# name: (directory, workspace dependencies)
PACKAGES = {
    "sparkles-core": ("crates/sparkles-core", set()),
    "sparkles-runtime": ("crates/sparkles-runtime", set()),
    "sparkles-openapi": ("crates/sparkles-openapi", set()),
    "sparkles-fmt": ("crates/sparkles-fmt", set()),
    "sparkles-shacl": ("crates/sparkles-shacl", {"sparkles-core"}),
    "sparkles-client": ("crates/sparkles-client", set()),
    "sparkles": ("crates/sparkles", {"sparkles-core", "sparkles-client"}),
    "sparkles-server": ("crates/sparkles-server", {"sparkles", "sparkles-fmt"}),
    "sparkles-fmt-wasm": ("crates/sparkles-fmt-wasm", {"sparkles-fmt"}),
}

LOCK = """version = 4

[[package]]
name = "sparkles-core"
version = "0.1.0"
dependencies = ["memchr"]

[[package]]
name = "sparkles-fmt"
version = "0.1.0"
dependencies = ["itoa", "serde 1.0.1"]

[[package]]
name = "memchr"
version = "2.7.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aa"

[[package]]
name = "itoa"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "bb"

[[package]]
name = "serde"
version = "1.0.1"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "cc"
dependencies = ["itoa"]
"""

MISE = """[tools]
rust = "1.0"

[tasks.test]
depends = ["ui:build"]
run = "mbx nextest run"

[tasks.lint]
run = "mbx clippy"

[tasks."ui:build"]
run = "pnpm build"

[tasks."py:test"]
run = "pytest"

[tasks."bench:x"]
run = "scripts/bench.sh"
"""


class RenamedFiles(unittest.TestCase):
    def test_a_moved_file_reports_both_paths(self):
        with tempfile.TemporaryDirectory() as d:
            run = lambda *a: subprocess.run(["git", "-C", d, *a], check=True, capture_output=True, text=True)
            run("init", "-q", "-b", "main")
            run("config", "user.email", "t@example.invalid")
            run("config", "user.name", "t")
            run("config", "commit.gpgsign", "false")
            os.makedirs(os.path.join(d, "crates/sparkles-core/tests"))
            with open(os.path.join(d, "crates/sparkles-core/tests/f.rdfp"), "w") as f:
                f.write("fixture\n" * 20)
            run("add", ".")
            run("commit", "-q", "-m", "base")
            os.makedirs(os.path.join(d, "docs"))
            run("mv", "crates/sparkles-core/tests/f.rdfp", "docs/f.rdfp")
            run("commit", "-q", "-m", "move")
            cwd = os.getcwd()
            os.chdir(d)
            try:
                files = cc.changed_files("HEAD~1")
            finally:
                os.chdir(cwd)
            self.assertEqual(files, ["crates/sparkles-core/tests/f.rdfp", "docs/f.rdfp"])


class ChangedCrates(unittest.TestCase):
    def choose(self, *files, texts=None):
        texts = texts or {}
        with mock.patch.object(cc, "workspace", return_value=PACKAGES), mock.patch.object(
            cc, "changed_files", return_value=sorted(files)
        ):
            return cc.choose("base", read=lambda path: texts[path])[0]

    def test_a_crate_and_its_reverse_dependencies(self):
        self.assertEqual(
            self.choose("crates/sparkles-fmt/src/lib.rs"),
            ["sparkles-fmt", "sparkles-fmt-wasm", "sparkles-server"],
        )

    def test_dependencies_are_followed_transitively(self):
        self.assertEqual(
            self.choose("crates/sparkles-client/tests/x.rs"),
            ["sparkles", "sparkles-client", "sparkles-server"],
        )

    def test_shared_roots_select_everything(self):
        for f in ["Cargo.toml", ".config/nextest.toml", "testsuite/a/b.ttl", "rust-toolchain.toml"]:
            self.assertEqual(self.choose("crates/sparkles-fmt/src/lib.rs", f), "all", f)

    def test_sparkles_core_selects_its_dependents(self):
        self.assertEqual(
            self.choose("crates/sparkles-core/src/sparql/ctx.rs"),
            ["sparkles", "sparkles-core", "sparkles-server", "sparkles-shacl"],
        )

    def test_a_lock_change_selects_the_members_that_reach_it(self):
        bumped = LOCK.replace('checksum = "bb"', 'checksum = "bd"').replace('version = "1.0.0"', 'version = "1.0.2"')
        self.assertEqual(
            self.choose("Cargo.lock", texts={"Cargo.lock": (LOCK, bumped)}),
            ["sparkles-fmt", "sparkles-fmt-wasm", "sparkles-server"],
        )
        added = LOCK.replace('dependencies = ["memchr"]', 'dependencies = ["memchr", "itoa"]')
        self.assertEqual(
            self.choose("Cargo.lock", texts={"Cargo.lock": (LOCK, added)}),
            ["sparkles", "sparkles-core", "sparkles-server", "sparkles-shacl"],
        )
        self.assertEqual(self.choose("Cargo.lock", texts={"Cargo.lock": (LOCK, LOCK)}), "none")

    def test_a_lock_that_cannot_be_compared_selects_everything(self):
        for new in ["not toml [", LOCK.replace("version = 4", "version = 3"), None,
                    LOCK.replace('dependencies = ["memchr"]', 'dependencies = ["missing"]')]:
            self.assertEqual(self.choose("Cargo.lock", texts={"Cargo.lock": (LOCK, new)}), "all", new)

    def test_mise_changes_outside_the_rust_tasks_select_no_package(self):
        changed = MISE.replace('run = "pytest"', 'run = "pytest -x"').replace("bench.sh", "bench.sh --q")
        self.assertEqual(self.choose("mise.toml", texts={"mise.toml": (MISE, changed)}), "none")

    def test_mise_changes_to_the_rust_tasks_or_their_tools_select_everything(self):
        for changed in [MISE.replace("nextest run", "nextest run -x"), MISE.replace("pnpm build", "pnpm b"),
                        MISE.replace('rust = "1.0"', 'rust = "1.1"'), MISE + "\n[env]\nX = '1'\n", "bad ["]:
            self.assertEqual(self.choose("mise.toml", texts={"mise.toml": (MISE, changed)}), "all", changed)

    def test_unknown_files_select_everything(self):
        self.assertEqual(self.choose("examples/new.rs"), "all")

    def test_files_no_rust_test_reads(self):
        self.assertEqual(self.choose("docs/ROADMAP.md", "scripts/bench.sh", "js/client/x.ts"), "none")
        self.assertEqual(self.choose("website/src/lib/docs-source.ts", "website/package.json"), "none")

    def test_files_read_from_outside_the_crates(self):
        self.assertEqual(
            self.choose("docs/openapi.json"),
            ["sparkles", "sparkles-client", "sparkles-openapi", "sparkles-server"],
        )
        self.assertEqual(
            self.choose("ui/src/lib/provider-presets.json"),
            ["sparkles-fmt-wasm", "sparkles-runtime", "sparkles-server"],
        )
        self.assertEqual(self.choose("ui/src/lib/x.svelte"), ["sparkles-fmt-wasm", "sparkles-server"])

    def test_cli_and_server_inputs(self):
        packages = {
            "sparkles-cli": ("crates/sparkles-cli", set()),
            "sparkles-server": ("crates/sparkles-server", {"sparkles-cli"}),
        }
        with mock.patch.object(cc, "workspace", return_value=packages):
            for path in ("crates/sparkles-cli/src/lib.rs", "scripts/api-compat.py"):
                self.assertEqual(cc.choose("base", files=[path])[0], sorted(packages))
            for path in ("crates/sparkles-server/build.rs", "ui/build/index.html"):
                self.assertEqual(cc.choose("base", files=[path])[0], ["sparkles-server"])

    def test_binding_sources_that_the_parity_test_reads(self):
        self.assertEqual(self.choose("js/engine/src/index.ts"), ["sparkles", "sparkles-server"])
        self.assertEqual(self.choose("jvm/sparkles-jena/src/main/kotlin/A.kt"), ["sparkles", "sparkles-server"])
        self.assertEqual(self.choose("js/client/src/x.ts"), "none")

    def test_literal_paths_into_another_crate_count_as_dependencies(self):
        packages = dict(PACKAGES, **{"sparkles-shex": ("crates/sparkles-shex", {"sparkles-shacl"})})
        with mock.patch.object(cc, "workspace", return_value=packages), mock.patch.object(
            cc, "changed_files", return_value=["crates/sparkles-shacl/tests/draft_fixture/mod.rs"]
        ):
            self.assertIn("sparkles-shex", cc.choose("base")[0])
        self.assertIn("sparkles-shacl", cc.cross_reads(str(ROOT / "crates/sparkles-shex")))
        self.assertIn("sparkles-fmt", cc.cross_reads(str(ROOT / "crates/sparkles-server")))
        self.assertIn("sparkles-budget", cc.cross_reads(str(ROOT / "crates/sparkles-embed")))

    def test_fixture_readers_only_follow_their_inputs(self):
        packages = {
            "sparkles-runtime": ("crates/sparkles-runtime", set()),
            "sparkles-http": ("crates/sparkles-http", {"sparkles-runtime"}),
            "sparkles-mcp": ("crates/sparkles-mcp", {"sparkles-http"}),
            "sparkles-assist": ("crates/sparkles-assist", {"sparkles-mcp"}),
            "sparkles-server": ("crates/sparkles-server", {"sparkles-assist", "sparkles-core"}),
            "sparkles-core": ("crates/sparkles-core", {"sparkles-tls", "sparkles-text"}),
            "sparkles-fmt-wasm": ("crates/sparkles-fmt-wasm", {"sparkles-fmt"}),
        }
        for name in ("sparkles-tls", "sparkles-text", "sparkles-fmt"):
            packages[name] = ("crates/" + name, cc.cross_reads(str(ROOT / "crates" / name)))

        def selected(*files):
            with mock.patch.object(cc, "workspace", return_value=packages):
                return set(cc.choose("base", files=files)[0])

        runtime = {"sparkles-runtime", "sparkles-http", "sparkles-mcp", "sparkles-assist", "sparkles-server"}
        tls = "crates/sparkles-runtime/src/tls/testdata/"
        self.assertEqual(selected("crates/sparkles-runtime/src/lib.rs"), runtime)
        self.assertEqual(selected(tls + "ca.pem.bak"), runtime)
        # Both paths of a rename count, even when the old fixture no longer exists.
        self.assertEqual(selected(tls + "ca.pem", tls + "old.pem"), runtime | {"sparkles-tls", "sparkles-core"})

        core = {"sparkles-core", "sparkles-server"}
        tests = "crates/sparkles-core/tests/"
        self.assertEqual(selected(tests + "data/lucene-analyzers-old/input"), core)
        self.assertEqual(selected(tests + "data/lucene-analyzers/sub/input"), core | {"sparkles-text"})
        self.assertEqual(selected(tests + "w3c-known-failures.txt.bak"), core)
        self.assertEqual(selected(tests + "w3c-known-failures.txt"), core | {"sparkles-fmt", "sparkles-fmt-wasm"})

    def test_another_read_in_the_fixture_reader_still_counts(self):
        with tempfile.TemporaryDirectory() as root:
            crate = Path(root) / "sparkles-tls"
            (crate / "tests").mkdir(parents=True)
            (crate / "tests/trust.rs").write_text(
                'const CA: &str = "../sparkles-runtime/src/tls/testdata/ca.pem";\n'
                '#[path = "../../sparkles-runtime/src/helper.rs"] mod helper;\n'
            )
            self.assertEqual(cc.cross_reads(str(crate)), {"sparkles-runtime"})

    def test_binding_workspaces_outside_the_main_workspace(self):
        self.assertEqual(self.choose("crates/sparkles-py/src/lib.rs"), "none")

    def test_cargo_args(self):
        for value, want in [(None, "--workspace"), ("all", "--workspace"), ("", "none"),
                            ("none", "none"), ("a b", "-p a -p b")]:
            env = dict(os.environ)
            env.pop("SPARKLES_CHANGED_PACKAGES", None)
            if value is not None:
                env["SPARKLES_CHANGED_PACKAGES"] = value
            with mock.patch.dict(os.environ, env, clear=True):
                self.assertEqual(cc.cargo_args(), want, value)

    def test_dev_build_and_nextest_use_the_same_selection(self):
        for selection, args in [("all", ["--workspace"]), ("none", []), (["a", "b"], ["-p", "a", "-p", "b"])]:
            with self.subTest(selection=selection), mock.patch.object(cc, "choose", return_value=(selection, "reason")), \
                    mock.patch.object(cc, "TEST_LIBS", {"a", "b"}), mock.patch.object(cc, "LIBS", {"a"}), \
                    mock.patch.object(cc.subprocess, "run") as run, \
                    mock.patch.dict(os.environ, {"SPARKLES_TEST_EXCLUDE_GROUP": "host-timing"}), \
                    mock.patch.object(cc.sys, "platform", "linux"):
                cc.dev_check("base")
                if not args:
                    run.assert_not_called()
                    continue
                # Like sparkles-server, b has library unit tests but no doctests.
                docs = args if selection == "all" else ["-p", "a"]
                self.assertEqual([call.args[0] for call in run.call_args_list], [
                    ["mbx", "check", *args, "--all-targets"],
                    ["mbx", "test", *args, "--no-run", "--lib"],
                    ["mbx", "nextest", "run", *args, "-E", "!group(host-timing)", "--no-fail-fast"],
                    ["mbx", "test", *docs, "--doc"],
                ])

    def test_nextest_arguments_build_the_workspace(self):
        env = {k: v for k, v in os.environ.items() if k != "SPARKLES_TEST_EXCLUDE_GROUP"}
        env["SPARKLES_CHANGED_PACKAGES"] = "a b"
        with mock.patch.dict(os.environ, env, clear=True):
            self.assertEqual(cc.cargo_args("nextest"), "--workspace -E package(a)|package(b)")

    def test_doc_arguments_keep_library_packages(self):
        with mock.patch.dict(os.environ, {"SPARKLES_CHANGED_PACKAGES": "sparkles-server sparkles"}), \
                mock.patch.object(cc, "workspace", return_value=PACKAGES), \
                mock.patch.object(cc, "LIBS", {"sparkles"}):
            self.assertEqual(cc.cargo_args("doc"), "-p sparkles")
        with mock.patch.dict(os.environ, {"SPARKLES_CHANGED_PACKAGES": "sparkles-server"}), \
                mock.patch.object(cc, "workspace", return_value=PACKAGES), \
                mock.patch.object(cc, "LIBS", set()):
            self.assertEqual(cc.cargo_args("doc"), "none")


if __name__ == "__main__":
    unittest.main()
