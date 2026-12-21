# Promptlist production

PRs and main run Tests only. GitHub deployment permission removed. CI alerts
uses workflow_run without checkout and PROMPTLIST_SLACK (same Promptlist-only
hook as /promptlist/monitor/slack SecureString). Compare latest completed
same repo/branch/event in last 100 runs. To drill, dispatch Tests on main with
failure then recovery, awaiting CI alerts each time. No regular green messages.

The release command requires a clean Mac checkout matching remote main and a successful GitHub Tests push run for that exact commit. Manual drills cannot authorize releases. On explicit release requests, Codex runs:

    PATH="$PWD/.deploy/cross-tools/bin:$PATH" RUSTC="$PWD/.deploy/rustc-1.89.0-aarch64-apple-darwin/rustc/bin/rustc" python3 -B deploy/rollout.py --production

Reconcile monitoring with python3 deploy/install_monitor.py (manueldev,
manuel-web, Ohio). EventBridge runs promptlist-monitor every five minutes.
Probe GET /privacy and /health without redirects. GET / creates an anonymous session.
Read only the budget partition via GetItem to alert at 100 anonymous sessions
per UTC day. Keep this threshold aligned with src/web/serverless.rs.
Twelve-minute overlapping windows check Lambda errors,
throttling, URL 5xx and fixed operational log markers. Recovery means
the signal disappeared, not that an individual job was retried. Only
category changes go to private #promptlist. Invoke monitor with JSON drill
set to failure then recovery for a separate synthetic SSM state. Monitor
outages or Slack failures can interrupt delivery; inspect CloudWatch logs.
The independent queue check also runs every five minutes. Neither schedule needs a persistent host.
Never enable shell tracing or AWS
debug logs; GetFunction includes private configuration and a signed URL.

This is code-only. The worker and API must start on the same package. The
runner reuses only the existing artwork and fonts and replaces bootstrap.
CloudFormation's S3 key stays at the last manual infrastructure release.
Before changing infrastructure, rebuild from current main with the manual
release tooling; never apply a stale package. Do not overlap manual releases
with Actions.

A failed update or health check attempts to restore the previous ZIP only
where the candidate hash is still installed. An interrupted runner cannot
guarantee rollback. If hashes differ, inspect both functions and recover
from the known good function or manually rebuild a known good revision.
For a regression after successful deployment, merge a revert PR. Verify both
hashes and https://promptlist.lat/health; health alone does not test Spotify.

## Failed stream deliveries

The monitor can only read SQS attributes on the Promptlist failure queue.
Red reports newly observed sends, grouped per interval, even while older
messages remain. Orange reports approximate depth, including delayed and
in-flight messages. Two empty intervals confirm green. Expiration can clear
the queue without recovering a playlist. Never redrive an uncertain job.

The queue-checkpoint parameter under /promptlist/monitor stores timestamps
and counts only. The overlapping 12-hour CloudWatch window handles late
metrics. Longer outages can miss arrivals. Concurrent delivery or a failed
checkpoint after a successful Slack post can result in duplicates.
Invoke promptlist-monitor with {"task":"queue-drill"} for a labeled test
using in-memory counts. The drill never reads or modifies production jobs.
