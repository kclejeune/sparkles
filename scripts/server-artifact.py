#!/usr/bin/env python3
"""Assemble and verify unpublished server candidates; never publish."""
import argparse
import copy
import gzip
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import struct
import subprocess
import tarfile
import tempfile
import tomllib
import zipfile
import zlib

ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-unknown-linux-gnu"
DOC = "share/doc/sparkles"
REQUIRED = {
    "bin/sparkles", "share/man/man1/sparkles.1",
    "share/man/man1/sparkles-serve.1",
    "share/bash-completion/completions/sparkles",
    "share/zsh/site-functions/_sparkles",
    "share/fish/vendor_completions.d/sparkles.fish",
    *[f"{DOC}/{name}" for name in (
        "openapi.json", "LICENSE", "THIRD_PARTY_LICENSES.md",
        "THIRD_PARTY_LICENSES-UI.md", "build-record.json",
    )],
}
IMAGES = json.loads((ROOT / "scripts/server-artifact-images.json").read_text())


MACOS = "aarch64-apple-darwin"
WINDOWS = "x86_64-pc-windows-msvc"
BUILDERS = {
    TARGET: IMAGES["builder"],
    "aarch64-unknown-linux-gnu": IMAGES["builders"]["aarch64-unknown-linux-gnu"],
    "x86_64-unknown-linux-musl": IMAGES["builders"]["musl"],
    "aarch64-unknown-linux-musl": IMAGES["builders"]["musl"],
    MACOS: os.environ.get("SPARKLES_MACOS_BUILDER", "macos-15"),
    WINDOWS: os.environ.get("SPARKLES_WINDOWS_BUILDER", "windows-2025"),
}


def executable(target):
    return "bin/sparkles.exe" if target == WINDOWS else "bin/sparkles"


def extension(target):
    return ".zip" if target == WINDOWS else ".tar.gz"


def audit_binary(binary, target):
    """Read the machine type from the file, including when collecting on Linux."""
    arch, *_, abi = target.split("-")
    if abi in ("gnu", "musl"):
        return audit_elf(binary, arch, abi)
    with Path(binary).open("rb") as stream:
        if target == WINDOWS:
            require(stream.read(2) == b"MZ", "missing Windows executable header")
            stream.seek(60)
            stream.seek(int.from_bytes(stream.read(4), "little"))
            require(stream.read(6) == b"PE\0\0\x64\x86", "expected x64 PE executable")
        else:
            cpu = {"x86_64": 0x01000007, "aarch64": 0x0100000C}[arch]
            require(stream.read(8) == struct.pack("<II", 0xFEEDFACF, cpu),
                    f"expected {arch} Mach-O executable")
    return None, None


def run(args, **kwargs):
    try:
        return subprocess.run([str(x) for x in args], check=True, capture_output=True,
                              timeout=90, **kwargs).stdout
    except OSError as error:
        # Windows CreateProcess errors can omit the name of the missing program.
        raise OSError(f"cannot launch {args[0]}: {error}") from error


def sha256(path):
    with Path(path).open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def first_json_difference(left, right, pointer=""):
    """Return the first differing JSON pointer without printing document values."""
    if isinstance(left, dict) and isinstance(right, dict):
        for key in sorted(left.keys() | right.keys()):
            path = pointer + "/" + key.replace("~", "~0").replace("/", "~1")
            if key not in left or key not in right:
                return path
            difference = first_json_difference(left[key], right[key], path)
            if difference is not None:
                return difference
        return None
    if isinstance(left, list) and isinstance(right, list):
        for index, (a, b) in enumerate(zip(left, right)):
            difference = first_json_difference(a, b, pointer + "/" + str(index))
            if difference is not None:
                return difference
        return pointer if len(left) != len(right) else None
    if isinstance(left, bool) != isinstance(right, bool) or left != right:
        return pointer or "/"
    return None


def check_openapi(generated, source, version):
    """Compare the full runtime contract with the checked-in version placeholder."""
    runtime = json.loads(generated)
    checked_in = json.loads(source)
    for document, expected, label in ((runtime, version, "runtime"),
                                      (checked_in, "0.0.0", "source")):
        info = document.get("info") if isinstance(document, dict) else None
        require(isinstance(info, dict) and isinstance(info.get("version"), str) and
                info["version"] == expected,
                f"generated OpenAPI differs from source at /info/version ({label} version)")
    comparison = copy.deepcopy(runtime)
    comparison["info"]["version"] = "0.0.0"
    difference = first_json_difference(comparison, checked_in)
    require(difference is None, f"generated OpenAPI differs from source at {difference}")


def parse_elf(header, program, dynamic, versions, arch="x86_64", kind="gnu"):
    """Reject newer glibc, non-system libraries and build-host loader paths."""
    machine, loader = {
        "x86_64": ("Advanced Micro Devices X86-64", "/lib64/ld-linux-x86-64.so.2"),
        "aarch64": ("AArch64", "/lib/ld-linux-aarch64.so.1"),
    }[arch]
    require("ELF64" in header and machine in header, f"candidate must be ELF64 {arch}")
    interpreter = re.findall(r"Requesting program interpreter: ([^\]]+)", program)
    require(not re.search(r"\((?:RPATH|RUNPATH)\)", dynamic), "runtime search path is forbidden")
    if kind == "musl":
        require("INTERP" not in program and not interpreter and "(NEEDED)" not in dynamic
                and "GLIBC_" not in versions, "musl server must be static")
        return {"arch": arch, "static": True}
    if kind in ("jvm", "node"):
        require("DYN" in header and not interpreter and "INTERP" not in program,
                "binding native must be a shared library")
    else:
        require(interpreter == [loader], "unexpected GNU interpreter")
    needed = re.findall(r"\(NEEDED\).*?\[([^\]]+)\]", dynamic)
    allowed = {"libgcc_s.so.1", "libm.so.6", "libc.so.6", "libpthread.so.0",
               "libdl.so.2", "librt.so.1", Path(loader).name}
    require(needed and set(needed) <= allowed, f"non-baseline runtime dependencies: {needed}")
    glibc = sorted(set(re.findall(r"\bGLIBC_([A-Za-z0-9_.]+)", versions)))
    require(glibc, "missing GLIBC requirements")
    require(all(re.fullmatch(r"[0-9]+(?:\.[0-9]+)+", v) and
                tuple(map(int, v.split("."))) <= (2, 28) for v in glibc),
            f"requires GLIBC outside 2.28 baseline: {glibc}")
    require("/nix/store/" not in header + program + dynamic + versions, "Nix dependency")
    return {"interpreter": interpreter[0] if interpreter else None, "needed": sorted(needed), "glibc": glibc}


def audit_elf(binary, arch="x86_64", kind="gnu"):
    arguments = ("-h", "-l", "-d", "--version-info")
    reports = [run(["readelf", "--wide", flag, binary], text=True) for flag in arguments]
    return parse_elf(*reports, arch=arch, kind=kind), dict(zip(("header", "program", "dynamic", "versions"), reports))


def ui_inputs(source):
    ui = source / "ui/build"
    index = (ui / "index.html").read_text()
    require("The UI has not been built" not in index, "placeholder UI is forbidden")
    require((ui / "_app/version.json").is_file(), "missing production UI marker")
    scripts = sorted(ui.rglob("*.js"))
    wasm = sorted(ui.rglob("*.wasm"))
    require(scripts and wasm, "production JavaScript and formatter Wasm are required")
    require((ui / "licenses.txt").read_bytes() ==
            (source / "THIRD_PARTY_LICENSES-UI.md").read_bytes(), "stale UI notices")
    files = sorted(p for p in ui.rglob("*") if p.is_file())
    require(all(not p.is_symlink() and p.stat().st_size for p in files),
            "empty or linked UI asset")
    hashes = {p.relative_to(ui).as_posix(): sha256(p) for p in files}
    return {"files": hashes,
            "script": scripts[0].relative_to(ui).as_posix(),
            "wasm": wasm[0].relative_to(ui).as_posix()}


def check_debuglink(section, debug):
    end = section.find(b"\0")
    require(end > 0, "invalid GNU debug link")
    name = section[:end].decode("utf-8")
    require(name == Path(debug).name, "GNU debug link names another file")
    offset = (end + 4) & ~3
    require(len(section) == offset + 4, "invalid GNU debug link CRC size")
    expected = struct.unpack("<I", section[offset:])[0]
    require(zlib.crc32(Path(debug).read_bytes()) == expected, "GNU debug link CRC mismatch")


def section_summary(headers):
    """Return section names and flags from wide readelf headers."""
    result = {}
    for line in headers.splitlines():
        match = re.match(r"^\s*\[\s*\d+\]\s+(.*)$", line)
        if not match:
            continue
        fields = match.group(1).split()
        if len(fields) < 9 or not fields[0].startswith("."):
            continue
        result[fields[0]] = fields[6] if len(fields) >= 10 else ""
    return result


def split_debug(installed, debug, diagnostics, before):
    """Separate debug data, preserving raw section reports outside temporary staging."""
    diagnostics = Path(diagnostics)
    diagnostics.mkdir(parents=True, exist_ok=False)
    (diagnostics / "sections-before.txt").write_text(before)
    print("server-artifact: section headers before stripping:\n" + before, flush=True)

    def tool(args, *, text=False):
        try:
            return run(args, text=text)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as error:
            stderr = error.stderr or b""
            if isinstance(stderr, bytes):
                stderr = stderr.decode("utf-8", errors="replace")
            (diagnostics / "tool-error.txt").write_text(stderr)
            print(f"server-artifact: {args[0]} {args[1]} failed; stderr:\n{stderr}", flush=True)
            raise

    tool(["objcopy", "--only-keep-debug", installed, debug])
    tool(["objcopy", "--strip-debug", "--remove-section=.debug_gdb_scripts", installed])
    tool(["objcopy", f"--add-gnu-debuglink={debug}", installed])
    after = tool(["readelf", "--wide", "--section-headers", installed], text=True)
    (diagnostics / "sections-after.txt").write_text(after)
    print("server-artifact: section headers after stripping:\n" + after, flush=True)
    sections = section_summary(after)
    require(".symtab" in sections, "stripping removed the symbol table")
    remaining = {name: flags for name, flags in sections.items() if name.startswith(".debug_")}
    require(not re.search(r"\]\s+\.debug_", after),
            f"stripping retained debug sections: {remaining or 'unparsed readelf section'}")
    debug_headers = tool(["readelf", "--wide", "--section-headers", debug], text=True)
    (diagnostics / "debug-sections.txt").write_text(debug_headers)
    require(".debug_line" in section_summary(debug_headers), "debug companion lost line information")
    link = diagnostics / "debuglink"
    tool(["objcopy", f"--dump-section=.gnu_debuglink={link}", installed])
    check_debuglink(link.read_bytes(), debug)


def copy_dsym(source, bundle):
    """Copy a dSYM bundle and give its one symbol file the installed binary's name.

    Cargo links the binary under a name with a hash, such as sparkles-0123456789abcdef, and
    dsymutil names the symbol file after it. A debugger matches the two by UUID, or by name
    when the bundle lies beside the binary.
    """
    shutil.copytree(source, bundle)
    symbols = list((bundle / "Contents/Resources/DWARF").iterdir())
    require(len(symbols) == 1, f"expected one symbol file in the dSYM: {[p.name for p in symbols]}")
    return symbols[0].rename(symbols[0].with_name(bundle.stem))


def archive(tree, destination, epoch):
    with destination.open("wb") as stream, gzip.GzipFile(
        fileobj=stream, mode="wb", filename="", mtime=epoch
    ) as compressed, tarfile.open(fileobj=compressed, mode="w") as output:
        for path in [tree, *sorted(tree.rglob("*"))]:
            require(not path.is_symlink(), "archive input contains a link")
            info = output.gettarinfo(str(path), path.relative_to(tree.parent).as_posix())
            info.uid = info.gid = 0
            info.uname = info.gname = ""
            info.mtime = epoch
            info.mode = 0o755 if path.is_dir() or path == tree / "bin/sparkles" else 0o644
            if path.is_file():
                with path.open("rb") as content:
                    output.addfile(info, content)
            else:
                output.addfile(info)


def checksum_entries(path):
    entries = {}
    for line in Path(path).read_text().splitlines():
        match = re.fullmatch(r"([a-f0-9]{64})  ([A-Za-z0-9][A-Za-z0-9._-]*)", line)
        require(match is not None, "malformed checksum line")
        digest, name = match.groups()
        require(name not in entries, "duplicate checksum name")
        entries[name] = digest
    require(entries, "empty checksums")
    return entries


def members(source):
    """Normalize zip and tar metadata. Never let an archive choose an extraction API."""
    if isinstance(source, zipfile.ZipFile):
        for item in source.infolist():
            mode = item.external_attr >> 16
            require(stat.S_IFMT(mode) in (0, stat.S_IFREG) and not item.is_dir(),
                    "archive links or special files are forbidden")
            yield item.filename, item.file_size, mode, False, item
    else:
        for item in source:
            require(item.isfile() or item.isdir(), "archive links or special files are forbidden")
            yield item.name, item.size, item.mode, item.isdir(), item


def verify(archive_path, checksums, destination, version, target=TARGET):
    require(target in BUILDERS, "unsupported candidate target")
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.-]+)?", version),
            "invalid package version")
    expected_root = f"sparkles-{version}-{target}"
    require(Path(archive_path).name == expected_root + extension(target), "unexpected archive name")
    entries = checksum_entries(checksums)
    require(entries.get(Path(archive_path).name) == sha256(archive_path), "archive checksum mismatch")
    destination = Path(destination)
    require(not destination.exists(), "extraction destination already exists")
    windows = target == WINDOWS
    with (zipfile.ZipFile(archive_path) if windows else tarfile.open(archive_path, "r:gz")) as source:
        files = {}
        names = set()
        total = 0
        for name, size, mode, directory, member in members(source):
            require(len(names) < 10000, "archive exceeds candidate member limit")
            path = PurePosixPath(name)
            require(not path.is_absolute() and ".." not in path.parts and
                    path.parts and path.parts[0] == expected_root and
                    name == path.as_posix() and "\\" not in name and ":" not in name and
                    all(not part.endswith((" ", ".")) for part in path.parts), "unsafe archive path")
            key = name.casefold() if windows else name
            require(key not in names, "duplicate archive member")
            require(not mode & 0o7000, "unsafe archive permissions")
            names.add(key)
            total += size
            require(total <= 4 * 1024**3, "archive exceeds candidate size limit")
            if not directory:
                files[name] = size, mode, member
        binary = executable(target)
        for name in (REQUIRED - {"bin/sparkles"}) | {binary}:
            require(files.get(f"{expected_root}/{name}", (0,))[0] > 0,
                    "required member must be a nonempty file")
        require(windows or files[f"{expected_root}/{binary}"][1] & 0o111,
                "installed binary is not executable")
        destination.mkdir(parents=True)
        try:
            for name, (_, mode, member) in files.items():
                output = destination / name
                output.parent.mkdir(parents=True, exist_ok=True)
                with (source.open(member) if windows else source.extractfile(member)) as content, \
                        output.open("xb") as stream:
                    shutil.copyfileobj(content, stream)
                output.chmod(0o644 if windows else mode & 0o777)
            root = destination / expected_root
            record = json.loads((root / DOC / "build-record.json").read_text())
            require(isinstance(record, dict) and record.get("schema_version") == 1,
                    "unknown build record schema")
            require(record.get("version") == version and record.get("target") == target,
                    "build record identity mismatch")
            require(record.get("candidate") is True and record.get("attested") is False,
                    "unsupported provenance claim")
            require(record.get("binary_sha256") == sha256(root / binary),
                    "build record binary hash mismatch")
            document = json.loads((root / DOC / "openapi.json").read_text())
            require(isinstance(document, dict) and document.get("openapi") == "3.1.0",
                    "invalid OpenAPI document")
            return root, record
        except BaseException:
            shutil.rmtree(destination)
            raise


UI_TOOLS = ("node", "pnpm", "wasm-bindgen")


def clean_source(source):
    status = run(["git", "-C", source, "status", "--porcelain", "--untracked-files=normal"], text=True)
    require(not status.strip(), f"candidate source must be committed and clean\n{status}")


def check_ui(source, expected=None, tools=None):
    clean_source(source)
    digest = hashlib.sha256(json.dumps(ui_inputs(source)["files"], sort_keys=True).encode()).hexdigest()
    if expected is not None:
        require(digest == expected, "production UI digest mismatch")
    if expected is None or tools is not None:
        versions = {tool: run([tool, "--version"], text=True).splitlines()[0] for tool in UI_TOOLS}
        if expected is None:
            print(f"digest={digest}")
            print("tools=" + json.dumps(versions, sort_keys=True))
        else:
            require(versions == json.loads(tools), "UI tool versions differ from the producer")


def pack(binary, source, destination, builder, target=TARGET):
    source, binary, destination = Path(source).resolve(), Path(binary).resolve(), Path(destination).resolve()
    require(target in BUILDERS and builder == BUILDERS[target], "unrecognized builder image")
    require(not destination.exists(), "output directory already exists")
    require(not destination.is_relative_to((source / "target").resolve()),
            "artifact output must be outside the managed compiler target")
    if target == WINDOWS:
        for path in (binary, binary.with_suffix(".pdb")):
            require(path.is_file() and path.stat().st_size, f"missing Windows build output: {path}")
    clean_source(source)
    version = tomllib.loads((source / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    commit = run(["git", "-C", source, "rev-parse", "HEAD"], text=True).strip()
    epoch = int(run(["git", "-C", source, "show", "-s", "--format=%ct", "HEAD"], text=True))
    require(run([binary, "--version"], text=True).strip() == f"sparkles {version}", "binary version mismatch")
    ui = ui_inputs(source)
    elf, reports = audit_binary(binary, target)
    tools = ["rustc", "mbx"]
    if target == TARGET:
        tools.extend(UI_TOOLS)
    if elf:
        tools.append("objcopy")
        sections = run(["readelf", "--wide", "--section-headers", binary], text=True)
        require(re.search(r"\]\s+\.debug_line\s", sections), "release line-table debug information is required")
    record = {"schema_version": 1, "candidate": True, "attested": False, "version": version, "target": target,
              "commit": commit, "profile_requested": "release", "default_features_requested": True,
              "effective_features_reported": False, "builder": builder, "elf": elf,
              "cargo_lock_sha256": sha256(source / "Cargo.lock"), "ui": ui,
              "tools": {tool: run([tool, "--version"], text=True).splitlines()[0]
                        for tool in tools}}
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".server-artifact-", dir=destination.parent) as work:
        work = Path(work)
        out = work / "out"
        out.mkdir()
        name = f"sparkles-{version}-{target}"
        tree = work / name
        (tree / "bin").mkdir(parents=True)
        installed = tree / executable(target)
        shutil.copy2(binary, installed)
        doc = tree / DOC
        doc.mkdir(parents=True)
        for notice in ("LICENSE", "THIRD_PARTY_LICENSES.md", "THIRD_PARTY_LICENSES-UI.md"):
            require((source / notice).stat().st_size > 0, f"empty notice: {notice}")
            shutil.copyfile(source / notice, doc / notice)
        generated = run([installed, "tools", "openapi"])
        check_openapi(generated, (source / "docs/openapi.json").read_bytes(), version)
        (doc / "openapi.json").write_bytes(generated)
        run([installed, "tools", "man", "--dir", tree / "share/man/man1"])
        for shell, relative in (
            ("bash", "share/bash-completion/completions/sparkles"),
            ("zsh", "share/zsh/site-functions/_sparkles"),
            ("fish", "share/fish/vendor_completions.d/sparkles.fish"),
        ):
            path = tree / relative
            path.parent.mkdir(parents=True)
            path.write_bytes(run([installed, "tools", "completions", shell]))
        record["documents"] = {p.relative_to(tree).as_posix(): sha256(p)
                               for p in sorted(tree.rglob("*")) if p.is_file() and p != installed}
        debug_tree = work / (name + ".debug")
        debug_tree.mkdir()
        if elf:
            debug = debug_tree / "sparkles.debug"
            diagnostics = Path(tempfile.mkdtemp(prefix=f".{destination.name}.diagnostics-", dir=destination.parent))
            split_debug(installed, debug, diagnostics / "elf", sections)
            (out / "elf-audit.json").write_text(json.dumps(reports, indent=2, sort_keys=True) + "\n")
        elif target == WINDOWS:
            debug = debug_tree / "sparkles.pdb"
            shutil.copyfile(binary.with_suffix(".pdb"), debug)
        else:
            # Cargo's packed split-debuginfo produces the dSYM beside the executable.
            debug = copy_dsym(binary.with_suffix(".dSYM"), debug_tree / "sparkles.dSYM")
            run(["strip", "-S", installed])
            run(["codesign", "--force", "--sign", "-", installed])
        require(debug.stat().st_size, "missing debug symbols")
        record["binary_sha256"] = sha256(installed)
        record["debug_sha256"] = sha256(debug)
        (doc / "build-record.json").write_text(json.dumps(record, indent=2, sort_keys=True) + "\n")
        distribution = out / (name + extension(target))
        if target == WINDOWS:
            with zipfile.ZipFile(distribution, "w", zipfile.ZIP_DEFLATED) as output:
                for path in sorted(tree.rglob("*")):
                    if path.is_file():
                        output.write(path, path.relative_to(work).as_posix())
        else:
            archive(tree, distribution, epoch)
        archive(debug_tree, out / (name + ".debug.tar.gz"), epoch)
        (out / "candidate.json").write_text(json.dumps(record, indent=2, sort_keys=True) + "\n")
        (out / "SHA256SUMS").write_text("".join(f"{sha256(p)}  {p.name}\n" for p in sorted(out.iterdir())))
        verify(distribution, out / "SHA256SUMS", work / "verified", version, target)
        out.rename(destination)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    ui = commands.add_parser("ui", help="record or verify production assets before native compilation")
    ui.add_argument("--verify")
    ui.add_argument("--tools")
    assembly = commands.add_parser("pack")
    assembly.add_argument("--binary", type=Path, required=True)
    assembly.add_argument("--source", type=Path, default=ROOT)
    assembly.add_argument("--out", type=Path, required=True)
    assembly.add_argument("--builder", required=True)
    auditing = commands.add_parser(
        "audit", help="check a built binary against the glibc 2.28 baseline and print the report")
    auditing.add_argument("--kind", choices=("gnu", "musl", "jvm", "node"), default="gnu")
    auditing.add_argument("--arch", choices=("x86_64", "aarch64"), default="x86_64")
    auditing.add_argument("--binary", type=Path, required=True)
    checking = commands.add_parser("verify")
    checking.add_argument("--archive", type=Path, required=True)
    checking.add_argument("--checksums", type=Path, required=True)
    checking.add_argument("--out", type=Path, required=True)
    checking.add_argument("--version", required=True)
    for command in (assembly, checking):
        command.add_argument("--target", choices=BUILDERS, default=TARGET)
    args = parser.parse_args()
    if args.command == "ui":
        check_ui(ROOT, args.verify, args.tools)
    elif args.command == "pack":
        pack(args.binary, args.source, args.out, args.builder, args.target)
    elif args.command == "audit":
        print(json.dumps(audit_elf(args.binary, args.arch, args.kind)[0], sort_keys=True))
    else:
        verify(args.archive, args.checksums, args.out, args.version, args.target)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.SubprocessError, tarfile.TarError) as error:
        raise SystemExit(f"server-artifact: {error}")
