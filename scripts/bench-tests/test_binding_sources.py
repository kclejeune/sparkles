"""Check the binding input groups in mise.toml against the path dependencies in Cargo metadata."""
import git_isolation  # noqa: F401, first, so no fixture sees the host Git settings
import json
import os
import re
import shutil
import subprocess
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
BINDINGS = {"sparkles-py": "py", "sparkles-ffi": "ffi", "sparkles-node": "node-addon"}
# The desktop application is also its own workspace over the same crates.
PROFILED = {**{b: f"crates/{b}" for b in BINDINGS}, "sparkles-desktop": "desktop/src-tauri"}
NARROW = {
    "py:lint": "py", "py:test": "py", "jvm:lint": "ffi", "jvm:rust-test": "ffi", "jvm:test": "ffi",
    "node:lint": "node-addon", "node:test:engine": "node-addon",
}
# Directories besides src that a library reads at compile time (include_str! and the like).
COMPILED_DIRS = ["resources", "rules", "vocab", "diagnostics"]


def metadata(*args):
    cargo = shutil.which("mbx") or shutil.which("cargo")
    if cargo is None:
        raise unittest.SkipTest("needs mbx or cargo")
    out = subprocess.run(
        [cargo, "metadata", "--format-version", "1", "--no-deps", "--offline", *args],
        cwd=ROOT, check=True, capture_output=True, text=True,
    ).stdout
    return json.loads(out)


class BindingSources(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.mise = tomllib.loads((ROOT / "mise.toml").read_text())
        cls.groups = cls.mise["task_config"]["input_groups"]
        packages = {}
        for m in [metadata()] + [metadata("--manifest-path", f"{d}/Cargo.toml") for d in PROFILED.values()]:
            for p in m["packages"]:
                rel = os.path.relpath(os.path.dirname(p["manifest_path"]), ROOT)
                packages[p["name"]] = (rel, [(d["name"], d.get("kind")) for d in p["dependencies"] if d.get("path")])
        cls.packages = packages

    def closure(self, binding):
        seen, todo = set(), [n for n, _ in self.packages[binding][1]]
        while todo:
            name = todo.pop()
            if name in seen:
                continue
            seen.add(name)
            todo += [n for n, kind in self.packages[name][1] if kind in (None, "build")]
        return seen

    def test_binding_deps_cover_every_crate_a_binding_compiles(self):
        group = set(self.groups["binding-deps"])
        for binding in BINDINGS:
            for name in sorted(self.closure(binding)):
                rel = self.packages[name][0]
                for want in [f"{rel}/*.toml", f"{rel}/src/**"]:
                    self.assertIn(want, group, f"{binding} compiles {name}")
                if (ROOT / rel / "build.rs").exists():
                    self.assertIn(f"{rel}/build.rs", group, f"{binding} compiles {name}")
                for d in COMPILED_DIRS:
                    if (ROOT / rel / d).is_dir():
                        self.assertIn(f"{rel}/{d}/**", group, f"{binding} compiles {name}")
        # The root manifest holds the workspace dependencies and package fields that the
        # crates inherit.
        for f in ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "vendor/**"]:
            self.assertIn(f, group)

    def test_each_binding_group_covers_its_own_crate(self):
        for binding, name in BINDINGS.items():
            group = set(self.groups[name])
            rel = f"crates/{binding}"
            self.assertIn(f"{rel}/*.toml", group)
            self.assertIn(f"{rel}/Cargo.lock", group)
            self.assertIn(f"{rel}/src/**", group)
            for d in ["tests", "examples", "python"] + COMPILED_DIRS:
                if (ROOT / rel / d).is_dir():
                    self.assertIn(f"{rel}/{d}/**", group, binding)
            if (ROOT / rel / "build.rs").exists():
                self.assertIn(f"{rel}/build.rs", group, binding)

    def test_separate_workspace_profiles_match_the_root(self):
        root = tomllib.loads((ROOT / "Cargo.toml").read_text())["profile"]
        for binding, path in PROFILED.items():
            directory = ROOT / path
            profiles = tomllib.loads((directory / "Cargo.toml").read_text())["profile"]
            lock = tomllib.loads((directory / "Cargo.lock").read_text())
            # The lock omits optional path dependencies the binding never enables.
            local = self.closure(binding) & {p["name"] for p in lock["package"] if "source" not in p}
            self.assertEqual(profiles["test"]["debug"], root["test"]["debug"])
            self.assertEqual(profiles["dev"]["package"]["*"], root["dev"]["package"]["*"], binding)
            for key in ["opt-level", "debug", "debug-assertions", "overflow-checks"]:
                self.assertEqual(profiles["dev"][key], root["dev"][key], binding)
            for name in sorted(local):
                with self.subTest(binding=binding, package=name):
                    # Named overrides take precedence over the wildcard, even in tests.
                    expected = root["dev"] | root["dev"]["package"].get(name, {})
                    dev = profiles["dev"]["package"][name]
                    self.assertEqual(dev["opt-level"], expected["opt-level"])
                    self.assertEqual(dev["debug"], expected["debug"])
                    self.assertEqual(profiles["test"]["package"][name]["debug"], root["test"]["debug"])

    def test_each_build_report_lists_every_cargo_feature(self):
        for binding in BINDINGS:
            manifest = tomllib.loads((ROOT / f"crates/{binding}/Cargo.toml").read_text())
            source = "".join(p.read_text() for p in (ROOT / f"crates/{binding}/src").rglob("*.rs"))
            lists = re.findall(r"cargo_features!\[(.*?)\]", source, re.S)
            self.assertEqual(len(lists), 1, binding)
            named = re.findall(r'"([^"]+)"', lists[0])
            self.assertEqual(sorted(named), sorted(manifest["features"]), binding)

    def test_the_narrow_tasks_use_both_groups(self):
        tasks = self.mise["tasks"]
        for task, own in NARROW.items():
            sources = tasks[task]["sources"]
            self.assertIn("@group:binding-deps", sources, task)
            self.assertIn(f"@group:{own}", sources, task)
            self.assertNotIn("@group:rust", sources, task)
        # node:test:client starts a debug server, so it keeps every Rust input
        self.assertIn("@group:rust", tasks["node:test:client"]["sources"])


if __name__ == "__main__":
    unittest.main()
