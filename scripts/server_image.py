"""Check the non-root image, its health probe and installed query path.

The checks run no shell in the container, so they also cover the Nix images, which have none."""
import argparse
import importlib.util
import json
import subprocess
import tempfile
import time
import uuid
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("installed", Path(__file__).with_name("server-installed-smoke.py"))
installed = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(installed)
require = installed.artifact.require


def pdf():
    """One text page for the OCR image. No model service or weights are needed."""
    content = b"BT /F1 12 Tf 72 720 Td (Sparkles release verification reads this document.) Tj ET"
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Count 1 /Kids [3 0 R] >>",
        (b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R "
         b"/Resources << /Font << /F1 5 0 R >> >> >>"),
        b"<< /Length %d >>\nstream\n%s\nendstream" % (len(content), content),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    data = b"%PDF-1.4\n"
    offsets = b"0000000000 65535 f \n"
    for number, body in enumerate(objects, 1):
        offsets += b"%010d 00000 n \n" % len(data)
        data += b"%d 0 obj\n%s\nendobj\n" % (number, body)
    return data + b"xref\n0 6\n" + offsets + (
        b"trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % len(data))


def smoke(image, version, ocr=False):
    name = "sparkles-image-" + uuid.uuid4().hex

    def docker(*args, check=True):
        return subprocess.run(["docker", *args], check=check, stdout=subprocess.PIPE,
                              text=True, timeout=60).stdout.strip()

    try:
        docker("run", "--pull=never", "-d", "--name", name, "--cap-drop=ALL",
               "-e", "SPARKLES_ALLOW_OPEN_NETWORK=1", "-p", "127.0.0.1::3030", image)
        deadline = time.monotonic() + 300
        while True:
            state = json.loads(docker("inspect", "--format={{json .State}}", name))
            require(state["Running"] and time.monotonic() < deadline, "image failed startup")
            if state["Health"]["Status"] == "healthy":
                break
            time.sleep(2)
        config = json.loads(docker("inspect", "--format={{json .Config}}", name))
        env = dict(entry.split("=", 1) for entry in config["Env"])
        require(config["User"] == "10001:10001", "image does not run as uid 10001")

        def holds(path):
            with tempfile.TemporaryDirectory() as work:
                copy = Path(work) / "copy"
                docker("cp", "-L", f"{name}:{path}", copy)
                require(copy.stat().st_size > 0, f"{path} is empty")

        holds(env.get("SSL_CERT_FILE", "/etc/ssl/certs/ca-certificates.crt"))
        require(docker("exec", name, "sparkles", "--version") == f"sparkles {version}", "wrong version")
        queries = installed.Queries()
        queries.base = "http://" + docker("port", name, "3030/tcp")
        queries.request("/api/v1/server/ready")
        installed.exercise(queries, 0)
        if ocr:
            holds(env["PDFIUM_LIB_PATH"])
            holds(env["ORT_DYLIB_PATH"])
            with tempfile.TemporaryDirectory() as work:
                path = Path(work) / "page.pdf"
                path.write_bytes(pdf())
                docker("cp", path, f"{name}:/tmp/page.pdf")
                triples = Path(work) / "init.nt"
                triples.write_text("<urn:a> <urn:b> <urn:c> .\n")
                docker("cp", triples, f"{name}:/tmp/init.nt")
                docker("exec", name, "sparkles", "load", "--create", "--store", "/tmp/document", "/tmp/init.nt")
                docker("exec", name, "sparkles", "ai", "ingest", "--store", "/tmp/document",
                       "--mode", "auto", "--no-extract", "docs", "/tmp/page.pdf")
                result = json.loads(docker("exec", name, "sparkles", "query", "--store", "/tmp/document",
                                           "--format", "json",
                                           "SELECT (COUNT(?n) AS ?pages) WHERE { "
                                           "GRAPH ?g { ?r <urn:x-sparkles:pageStart> ?n } }"))
                require(result["results"]["bindings"][0]["pages"]["value"] == "1", "PDF conversion failed")
    finally:
        docker("logs", name, check=False)
        docker("rm", "-fv", name, check=False)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image")
    parser.add_argument("version")
    parser.add_argument("--ocr", action="store_true")
    args = parser.parse_args()
    smoke(args.image, args.version, args.ocr)
