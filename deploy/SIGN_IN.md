# Google and email sign-in

Spotify is the only active sign-in method by default. Keep both optional
settings empty for this mode. The sign-in page and privacy notice reflect
the enabled providers. With both disabled, the app loads no Google button
and the stack grants no permission to send codes.

Each new identity must complete its own Spotify OAuth authorization. Hosted access still requires the existing Spotify allowlist.
There is no import or backfill of email addresses from existing accounts.

## Provider setup

1. Create a dedicated Promptlist **Web application** client in
   [Google Identity Services](https://developers.google.com/identity/gsi/web/guides/get-google-api-clientid).
   Add `https://promptlist.lat` as an authorized JavaScript origin. Add the
   exact development origin for local testing if supported by the Google
   project. Configure branding and test users as appropriate. The popup
   returns an ID token. No Google client secret or server redirect is used.
   Keep Spotify's existing callback unchanged.
2. For email, verify the sender or the `promptlist.lat` domain in
   [Amazon SES in us-east-2](https://docs.aws.amazon.com/ses/latest/dg/creating-identities.html).
   Verify DKIM and delivery status. In the SES sandbox use verified recipients.
   [Production access](https://docs.aws.amazon.com/ses/latest/dg/request-production-access.html)
   is needed to deliver to arbitrary inboxes. Preserve any existing MX and SPF
   records. Sender verification and DNS changes are separate from the stack.
3. Put the client ID in `PROMPTLIST_GOOGLE_CLIENT_ID` and the verified sender
   address in `PROMPTLIST_EMAIL_FROM` in the private project `.env.local`.
   The hosted release reads these two values from this file, independent of
   the local Spotify redirect. Do not reuse another project's client or sender.
   Leave a value empty to disable that method. Removing configuration hides
   the method and blocks new sign-ins. Unfinished code and linking attempts
   are discarded when a hosted session resumes. Disabling configuration
   preserves existing links. To revoke a link and its shared Spotify grant,
   use **Settings → Remove linked sign-ins** on that account.
4. For an authorized hosted rollout follow [the release procedure](AUTOMATION.md).
   This change requires the manual infrastructure path with a freshly built,
   owner-pinned Linux bootstrap from the tested main revision. The guarded
   `node deploy/release.cjs deploy-final` passes `GoogleClientId` and `EmailFrom`
   to `serverless.json`. Check the owner list and both provider settings before
   running. A code-only update cannot add the sender permission or configuration.
   The shared Lambda role receives conditional `ses:SendEmail` permission for
   the specified sender. Only the API receives sign-in configuration.

## Verification

For local development with no outgoing email, leave the sender blank and
set `PROMPTLIST_LOCAL_MAILBOX=1`. Read the latest test code from
`test-mailbox.txt` in the private data directory. Use only with synthetic
addresses and an isolated data directory. Anyone who can read the file can
complete a local challenge. Hosted mode rejects this switch. Real local SES
delivery uses temporary AWS credentials in the process environment and the
same Ohio sender as the hosted app.

Run `cargo test --locked` with OpenSSL available for the ephemeral RSA test.
For the isolated browser suite, start the fixture below, then pass its printed
temporary mailbox directory to the Node script. Set `PLAYWRIGHT_MODULE` if
Playwright is installed outside the project.

```sh
PROMPTLIST_TEST_LOGIN=1 cargo test --locked --lib browser_fixture -- --ignored --nocapture
node tests/signin.cjs "$FIXTURE_DIRECTORY"
```

The suite intercepts Google, rejects an invalid credential, tests code entry,
resend limits, new and returning accounts, unlinking and sign-out. The Rust
tests separately verify a signed synthetic Google credential. For provider
acceptance, use an approved beta account with a saved library. Confirm a real
Google popup and inbox delivery separately, link each to that same Spotify
account, then sign in from a second browser. Verify the saved library opens
without a new sync and that removing links ends the other linked session.
Keep credentials, codes, screenshots of real accounts and signed URLs private.

## Storage and limits

- Google IDs use the signed subject. Email identities use the normalized address.
  Both indexes use method-specific hashed keys. One account may have one link
  per method. A forward and reverse link and the expiring Spotify authorization
  are committed together under the account lease. Local SQLite keeps the links
  while local Spotify credentials stay in memory and expire on restart.
- The API checks Google signatures against Google's public keys, issuer,
  audience, authorized party if present, issue time, expiry, nonce and verified
  email. It never treats Google email as proof of a separate mailbox link.
- Codes are six digits, browser-bound and valid for ten minutes with five
  attempts. Resending replaces that browser's code. Sends are limited to one
  per address per minute, five per address per UTC hour and 100 per UTC day
  across the hosted app. Failed deliveries consume budget. Address hashes
  used for delivery limits have separate expiry. During sign-in the address
  and code authenticator can remain in an anonymous session for up to a day.
  The code itself is never returned over HTTP or written to the hosted store.
- Hosted links remain until removal or account deletion. Linked sessions
  reference a private shared Spotify grant for up to 90 days after linking.
  Authorization refreshes update that grant without extending its lifetime.
  Account generation, grant reference and expiry are checked on restore.
  Pre-existing Spotify-only sessions still use their own credentials.
