import datetime as dt
import json
import os
import time
from datetime import datetime, timezone
import urllib.request as http

PREFIX = "/promptlist/monitor/"


class NoRedirect(http.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def observe(session, now):
    # Never follow a redirect to /, which creates a session on every fresh GET.
    opener = http.build_opener(NoRedirect())
    issues = []
    try:
        with opener.open("https://promptlist.lat/health", timeout=6) as resp:
            if resp.read().strip() != b"ok":
                issues.append("availability")
    except OSError:
        issues.append("availability")
    try:
        with opener.open("https://promptlist.lat/privacy", timeout=6) as page:
            if b"<title>Promptlist / Privacy</title>" not in page.read(65536):
                issues.append("website")
    except OSError:
        issues.append("website")
    # Mirror the UTC day and admission limit in src/web/serverless.rs.
    budget = session.client("dynamodb").get_item(
        TableName=os.environ["STATE_TABLE"], ConsistentRead=True,
        Key={"pk": {"S": "budget"}, "sk": {"S": f"anonymous#{int(now.timestamp()) // 86400}"}},
        ProjectionExpression="#used", ExpressionAttributeNames={"#used": "used"})
    if int(budget.get("Item", {}).get("used", {}).get("N", "0")) >= 100:
        issues.append("anonymous session limit")
    cw = session.client("cloudwatch")
    logs = session.client("logs")
    start = now - dt.timedelta(minutes=12)
    for component in ("api", "worker"):
        name = "promptlist-" + component
        metrics = ["Errors", "Throttles"]
        if component == "api":
            metrics.append("Url5xxCount")
        for metric in metrics:
            data = cw.get_metric_statistics(
                Namespace="AWS/Lambda", MetricName=metric,
                Dimensions=[dict(Name="FunctionName", Value=name)],
                StartTime=start, EndTime=now, Period=300, Statistics=["Sum"])
            if any(p["Sum"] for p in data["Datapoints"]):
                issues.append(component + " " + metric)
        pages = logs.get_paginator("filter_log_events").paginate(
            logGroupName="/aws/lambda/" + name,
            startTime=int(start.timestamp()*1000),
            filterPattern='?"Promptlist:" ?"Promptlist invocation failed"')
        if any(page["events"] for page in pages):
            issues.append(component + " operational errors")
    return issues


def transition(old, new, send):
    for label, items in (("failure", set(new)-set(old)), ("recovery", set(old)-set(new))):
        if items:
            send("Promptlist " + label + ": " + ", ".join(sorted(items)))


STATE = "/promptlist/monitor/queue-checkpoint"
COUNTS = ["ApproximateNumberOfMessages", "ApproximateNumberOfMessagesNotVisible",
          "ApproximateNumberOfMessagesDelayed"]


def queue_transition(previous, depth, sent, cutoff):
    """Compare overlapping five-minute buckets. Never drop data on a sparse read."""
    known = {k: v for k, v in previous.get("sent", {}).items() if int(k) >= cutoff}
    arrivals = 0
    for stamp, count in sent.items():
        if int(stamp) >= cutoff and count > known.get(stamp, 0):
            arrivals += count - known.get(stamp, 0)
            known[stamp] = count

    pending = previous.get("pending", 0)
    empty = depth == 0 and pending and not arrivals
    cleared = bool(empty and previous.get("empty"))
    texts = []
    if arrivals:
        label = "New failure" if arrivals == 1 else f"{arrivals} new failures"
        texts.append(f"🔴 {label} · check playlist worker logs in us-east-2")
    if depth and (depth != pending or arrivals):
        texts.append(f"🟠 Unresolved failures · approximately {depth} in the queue")
    if cleared:
        texts.append("🟢 Queue cleared · two empty checks. Previous jobs may have expired.")
    state = dict(pending=0 if cleared else depth or pending or arrivals,
                 empty=bool(empty and not cleared), sent=known)
    return state, texts


def poll_queue(sqs, cloudwatch, ssm, url, now, send):
    try:
        prior = json.loads(ssm.get_parameter(Name=STATE)["Parameter"]["Value"])
    except ssm.exceptions.ParameterNotFound:
        prior = {}
    # One sample per interval even if EventBridge delivers the event twice.
    tick = now // 300 * 300
    if tick <= prior.get("tick", 0):
        return {"duplicate": True}
    counts = sqs.get_queue_attributes(QueueUrl=url, AttributeNames=COUNTS)["Attributes"]
    depth = sum(int(counts[name]) for name in COUNTS)
    cutoff = tick - 12 * 3600
    data = cloudwatch.get_metric_statistics(
        Namespace="AWS/SQS", MetricName="NumberOfMessagesSent", Statistics=["Sum"],
        Dimensions=[dict(Name="QueueName", Value=url.rsplit("/", 1)[1])],
        StartTime=datetime.fromtimestamp(cutoff, timezone.utc),
        EndTime=datetime.fromtimestamp(now + 1, timezone.utc), Period=300)
    sent = {str(int(row["Timestamp"].timestamp())): int(row["Sum"])
            for row in data["Datapoints"] if row["Sum"]}
    state, texts = queue_transition(prior, depth, sent, cutoff)
    if texts:
        send("Promptlist · " + "\n".join(texts))
    state["tick"] = tick
    ssm.put_parameter(Name=STATE, Type="String", Overwrite=True,
                      Value=json.dumps(state, separators=(",", ":")))
    return {"depth": depth, "notifications": len(texts)}


def queue_drill(send):
    # Never touch production queue data or checkpoints during a delivery test.
    state = {"pending": 1}
    for depth in (2, 2, 0, 0):
        state, texts = queue_transition(state, depth, {"300": 1}, 0)
        if texts:
            send("TEST ONLY · Promptlist · " + "\n".join(texts))
    return {"drill": "complete"}


def handler(event, context):
    import boto3
    store = boto3.client("ssm")
    def send(text):
        hook = store.get_parameter(Name=PREFIX+"slack", WithDecryption=True)["Parameter"]["Value"]
        req = http.Request(hook, json.dumps(dict(text=text)).encode(), {"Content-Type":"application/json"})
        with http.urlopen(req, timeout=8) as response:
            if response.read().strip() != b"ok":
                raise RuntimeError("Slack delivery failed")

    if event.get("task") == "queue-drill":
        return queue_drill(send)
    if event.get("task") == "queue":
        return poll_queue(boto3.client("sqs"), boto3.client("cloudwatch"), store,
                          os.environ["QUEUE_URL"], int(time.time()), send)

    drill = event.get("drill")
    key = PREFIX + ("test" if drill else "state")
    try:
        old = json.loads(store.get_parameter(Name=key)["Parameter"]["Value"])
    except store.exceptions.ParameterNotFound:
        old = []
    if drill:
        new = ["TEST availability", "TEST API", "TEST job"] if drill == "failure" else []
    else:
        try:
            new = observe(boto3, dt.datetime.now(dt.timezone.utc))
        except Exception:
            new = sorted(set(old) | {"monitor collection"})
    if new != old:
        transition(old, new, send)
        store.put_parameter(Name=key, Type="String", Value=json.dumps(new), Overwrite=True)
    return new
