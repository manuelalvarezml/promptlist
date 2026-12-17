"""Code-only release. Never print GetFunction responses or signed URLs."""
import base64
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from urllib.request import Request, urlopen
from zipfile import ZipFile, ZIP_DEFLATED

FUNCTIONS = ("promptlist-worker", "promptlist-api")
ASSETS = ["assets/island-background.jpg"] + [
    f"assets/fonts/satoshi-{weight}.woff2"
    for weight in ("regular", "medium", "bold", "black")
]


def digest(data):
    return base64.b64encode(hashlib.sha256(data).digest()).decode()


def aws(operation, name, *args):
    raw = subprocess.check_output([
        "aws", "lambda", operation, "--function-name", name, "--output", "json", *args
    ], timeout=100)
    return json.loads(raw)


def current(name):
    return aws("get-function", name, "--query",
               "{hash:Configuration.CodeSha256,revision:Configuration.RevisionId,"
               "status:Configuration.LastUpdateStatus,state:Configuration.State,url:Code.Location}")


def ready(info):
    return info["status"] == "Successful" and info["state"] == "Active"


def package(previous, binary):
    out = io.BytesIO()
    with ZipFile(io.BytesIO(previous)) as old, ZipFile(out, "w", ZIP_DEFLATED) as new:
        entry = old.getinfo("bootstrap")
        entry.external_attr = 0o100755 << 16
        entry.compress_type = ZIP_DEFLATED
        new.writestr(entry, binary)
        for path in ASSETS:
            new.writestr(path, old.read(path))
    return out.getvalue()


def update(name, path, revision, expected):
    result = aws("update-function-code", name, "--revision-id", revision,
                 "--zip-file", "fileb://" + str(path), "--query", "CodeSha256")
    if result != expected:
        raise RuntimeError(f"{name}: unexpected uploaded hash")


def settled(name):
    for _ in range(60):
        info = current(name)
        if info["status"] != "InProgress":
            return info
        time.sleep(2)
    raise TimeoutError(name)


def verify(name, expected):
    info = settled(name)
    if not ready(info) or info["hash"] != expected:
        raise RuntimeError(f"{name}: release verification failed")
    print(name, expected, flush=True)


def smoke():
    for attempt in range(4):
        try:
            with urlopen("https://promptlist.lat/health", timeout=10) as response:
                if response.read().strip() == b"ok":
                    return
        except OSError:
            pass
        if attempt < 3:
            time.sleep(3)
    raise RuntimeError("Public health check failed")


def rollout(folder, binary):
    before = {name: current(name) for name in FUNCTIONS}
    api = before["promptlist-api"]
    if not all(ready(i) and i["hash"] == api["hash"] for i in before.values()):
        raise RuntimeError("Expected two healthy functions on the same release")
    with urlopen(api["url"], timeout=30) as response:
        old = response.read()
    if digest(old) != api["hash"]:
        raise RuntimeError("Invalid rollback package")
    previous, candidate = folder / "old.zip", folder / "new.zip"
    previous.write_bytes(old)
    data = package(old, binary)
    candidate.write_bytes(data)
    target = digest(data)
    attempted = []
    try:
        for name in FUNCTIONS:
            attempted.append(name)
            update(name, candidate, before[name]["revision"], target)
            verify(name, target)
        smoke()
    except Exception:
        for name in reversed(attempted):
            try:
                info = settled(name)
                if info["hash"] == target:
                    update(name, previous, info["revision"], api["hash"])
                verify(name, api["hash"])
            except Exception:
                print(f"::error::Inspect {name} manually; rollback not confirmed")
        raise


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        folder = Path(tmp)
        token = folder / "oidc"
        request = Request(os.environ["ACTIONS_ID_TOKEN_REQUEST_URL"] + "&audience=sts.amazonaws.com",
                          headers={"Authorization": "Bearer " + os.environ["ACTIONS_ID_TOKEN_REQUEST_TOKEN"]})
        with urlopen(request, timeout=15) as response:
            token.write_text(json.load(response)["value"])
        os.environ["AWS_WEB_IDENTITY_TOKEN_FILE"] = str(token)
        rollout(folder, Path("target/x86_64-unknown-linux-musl/release/bootstrap").read_bytes())
