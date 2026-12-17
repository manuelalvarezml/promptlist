# Promptlist production

Merge through PRs only. A push to main (including a merge) runs Deploy
Promptlist; manual dispatch on main retries the current revision. Superseded
queued builds can be skipped. No build artifacts or credentials are published.

The repository variable PROMPTLIST_DEPLOY_ROLE points to promptlist-main-deploy
in us-east-2's deployment account. IAM trusts token.actions.githubusercontent.com
for sts.amazonaws.com and the exact immutable repository subject with
:ref:refs/heads/main. Only lambda:GetFunction and lambda:UpdateFunctionCode on
promptlist-worker and promptlist-api are granted. Treat all main code and
dependencies as trusted production code. Never enable shell tracing or AWS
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
