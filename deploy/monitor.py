import datetime as dt
import json
import urllib.request as http

PREFIX = "/promptlist/monitor/"


def observe(session, now):
    issues = []
    try:
        with http.urlopen("https://promptlist.lat/health", timeout=6) as resp:
            if resp.read().strip() != b"ok":
                issues.append("availability")
    except OSError:
        issues.append("availability")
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


def handler(event, context):
    import boto3
    store = boto3.client("ssm")
    def send(text):
        hook = store.get_parameter(Name=PREFIX+"slack", WithDecryption=True)["Parameter"]["Value"]
        req = http.Request(hook, json.dumps(dict(text=text)).encode(), {"Content-Type":"application/json"})
        with http.urlopen(req, timeout=8) as response:
            if response.read().strip() != b"ok":
                raise RuntimeError("Slack delivery failed")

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
