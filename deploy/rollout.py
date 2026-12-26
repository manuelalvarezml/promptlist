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


def notify(text):
    hook = subprocess.check_output([
        "aws", "ssm", "get-parameter", "--name", "/promptlist/monitor/slack",
        "--with-decryption", "--query", "Parameter.Value", "--output", "text"
    ], text=True).strip()
    with urlopen(Request(hook, json.dumps(dict(text=text)).encode(),
                         {"Content-Type": "application/json"}), timeout=10) as response:
        if response.read().strip() != b"ok":
            raise RuntimeError("Slack notification failed")


def require_green(sha):
    runs = json.loads(subprocess.check_output([
        "gh", "api", "repos/manuelalvarezml/promptlist/actions/workflows/ci.yml/runs"
        f"?event=push&branch=main&head_sha={sha}"], text=True))["workflow_runs"]
    if not runs or runs[0]["head_sha"] != sha or runs[0]["conclusion"] != "success":
        raise RuntimeError("Release requires passing main checks for this commit")


if __name__ == "__main__":
    import sys
    if sys.platform != "darwin" or sys.argv[1:] != ["--production"]:
        raise SystemExit("Manual Mac release only: --production")
    os.environ.update(AWS_PROFILE="manueldev", AWS_REGION="us-east-2")
    def output(*args):
        return subprocess.check_output(args, text=True).strip()
    if not output("aws", "sts", "get-caller-identity", "--query", "Arn", "--output", "text").endswith("3649:user/manuel-web"):
        raise SystemExit("Wrong AWS identity")
    sha = output("git", "rev-parse", "HEAD")
    if output("git", "status", "--porcelain") or sha != output("git", "ls-remote", "origin", "refs/heads/main").split()[0]:
        raise SystemExit("Require clean current main")
    try:
        require_green(sha)
        # Set deliberately by the operator, independent of the beta allowlist.
        pin = Path(".deploy/observatory-owner.sha256").read_text().strip()
        if len(pin) != 64 or any(c not in "0123456789abcdef" for c in pin):
            raise RuntimeError("Invalid private Observatory owner pin")
        os.environ["PROMPTLIST_OWNER_SHA256"] = pin
        subprocess.run(["cargo", "zigbuild", "--locked", "--offline", "--release",
                        "--target", "x86_64-unknown-linux-musl", "--bin", "bootstrap"], check=True)
        with tempfile.TemporaryDirectory() as tmp:
            rollout(Path(tmp), Path("target/x86_64-unknown-linux-musl/release/bootstrap").read_bytes())
    except Exception:
        notify("Promptlist production deployment failed: " + sha[:10])
        raise
    notify("Promptlist production deployed: " + sha[:10])
