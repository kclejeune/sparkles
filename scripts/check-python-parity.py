"""Check Python binding exemptions against the native parity test without building it."""
import ast, sys, tomllib
from pathlib import Path
test = Path("crates/sparkles-py/tests/test_parity.py")
tree = ast.parse(test.read_text())
deferred = allowed_skips = None
for node in ast.walk(tree):
    if isinstance(node, ast.Assign) and any(getattr(t, "id", None) == "DEFERRED" for t in node.targets):
        deferred = set(ast.literal_eval(node.value))
    if isinstance(node, ast.Compare) and isinstance(node.left, ast.Name) and node.left.id == "key" \
            and isinstance(node.ops[0], ast.In) and isinstance(node.comparators[0], ast.Set):
        allowed_skips = set(ast.literal_eval(node.comparators[0]))
if deferred is None or allowed_skips is None:
    sys.exit(f"cannot find DEFERRED or the allowed skip: keys in {test}")
bindings = tomllib.loads(Path("crates/sparkles/bindings.toml").read_text())
planned = {k for k, e in bindings.items() if e.get("python", "").startswith("planned:")}
skips = {k for k, e in bindings.items() if e.get("python", "").startswith("skip:")}
bad = False
for k in sorted(planned - deferred):
    print(f"bindings.toml plans a Python binding for {k}, which DEFERRED does not list")
    bad = True
for k in sorted(skips - allowed_skips):
    print(f"bindings.toml skips the Python binding of {k}, which the parity test does not allow")
    bad = True
for k in sorted(deferred - planned):
    print(f"DEFERRED lists {k}, which bindings.toml no longer plans")
    bad = True
print(f"{len(planned)} planned, {len(deferred)} deferred, {len(skips)} skipped")
sys.exit(1 if bad else 0)
