"""The build report of the installed extension (spec X12 §2.4)."""

import re

import sparkles


def test_build_info_describes_the_extension() -> None:
    info = sparkles.build_info()
    assert set(info) == {
        "version", "commit", "target", "profile", "features", "allocator",
        "availableParallelism", "formats",
    }
    assert info["version"] == sparkles.__version__
    assert re.fullmatch(r"unknown|[0-9a-f]{40}|[0-9a-f]{64}", info["commit"])
    assert "-" in info["target"]
    assert info["profile"] in {"debug", "release"}
    assert info["features"] == sorted(info["features"])
    # FEATURES also names the codecs that every build has
    assert set(info["features"]) - {"default", "mimalloc"} == sparkles.FEATURES - {"zstd", "brotli"}
    assert info["allocator"] == ("mimalloc" if "mimalloc" in info["features"] else "system")
    assert info["availableParallelism"] is None or info["availableParallelism"] >= 1


def test_build_info_reports_the_formats() -> None:
    formats = sparkles.build_info()["formats"]
    assert formats["sparkles"] == sparkles.__version__
    index = next(kind for kind in formats["kinds"] if kind["id"] == "index")
    assert index["writes"] in index["reads"]
    assert formats["settings"]
