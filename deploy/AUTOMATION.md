# Promptlist production

PRs and main run Tests only. GitHub deployment permission removed. CI alerts
uses workflow_run without checkout and PROMPTLIST_SLACK (same Promptlist-only
hook as /promptlist/monitor/slack SecureString). Compare latest completed
same repo/branch/event in last 100 runs. To drill, dispatch Tests on main with
failure then recovery, awaiting CI alerts each time. No regular green messages.

After CI passes on clean main, Codex on the Mac runs:

    PATH="$PWD/.deploy/cross-tools/bin:$PATH" RUSTC="$PWD/.deploy/rustc-1.89.0-aarch64-apple-darwin/rustc/bin/rustc" python3 -B deploy/rollout.py --production

Reconcile monitoring with python3 deploy/install_monitor.py (manueldev,
manuel-web, Ohio). EventBridge runs promptlist-monitor every ten minutes.
Twelve-minute overlapping windows check public health, Lambda errors,
throttling, URL 5xx and fixed operational log markers. Recovery means
the signal disappeared, not that an individual job was retried. Only
category changes go to private #promptlist. Invoke monitor with JSON drill
set to failure then recovery for a separate synthetic SSM state. Monitor
outages or Slack failures can interrupt delivery; inspect CloudWatch logs.
At light usage ~4320 probes/month, no custom metrics or persistent hosts.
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
