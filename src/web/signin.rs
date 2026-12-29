//! Passwordless sign-in. A verified identity alone never selects a Spotify
//! library. The first link requires a separate, allowlisted Spotify grant.
use super::*;
use crate::cloud::{Aws, hash};
use hmac::{Hmac, Mac};
use rand::{Rng, rngs::OsRng};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

const WINDOW: i64 = 600;
const DELIVERY_ERROR: &str = "We couldn't send a code. Wait a minute and try again.";
const LINK_ERROR: &str =
    "That sign-in is already linked. Sign in with Spotify to manage your links.";
const GOOGLE_ERROR: &str = "Google sign-in failed. Please try again.";

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Login {
    challenge: Option<Challenge>,
    pub proof: Option<Proof>,
    // A shared grant allows refreshed Spotify credentials to follow the
    // account across linked devices. Direct Spotify sessions remain independent.
    pub grant: Option<String>,
    #[serde(skip)]
    pub verified_now: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Proof {
    pub key: String,
    pub method: String,
    pub email: String,
    pub expires: i64,
}

impl Proof {
    fn new(method: &str, subject: &str, email: String) -> Self {
        Self {
            key: format!("signin#{method}#{}", hash(subject)),
            method: method.into(),
            email,
            expires: now() + WINDOW,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Challenge {
    email: String,
    nonce: String,
    tag: Vec<u8>,
    sent: i64,
    remaining: u8,
}

impl Challenge {
    fn mac(&self, sid: &str, code: &str) -> Hmac<Sha256> {
        // Anonymous cookie secrets are never stored in DynamoDB, only their
        // digests. A leaked challenge row alone cannot test guesses offline.
        let mut mac = Hmac::<Sha256>::new_from_slice(sid.as_bytes()).unwrap();
        mac.update(self.nonce.as_bytes());
        mac.update(self.email.as_bytes());
        mac.update(code.as_bytes());
        mac
    }

    fn issue(sid: &str, email: String, code: &str) -> Self {
        let mut challenge = Self {
            email,
            nonce: provider::random_secret(),
            tag: vec![],
            sent: now(),
            remaining: 5,
        };
        challenge.tag = challenge.mac(sid, code).finalize().into_bytes().to_vec();
        challenge
    }

    fn check(&mut self, sid: &str, code: &str) -> bool {
        if self.remaining == 0 || now() >= self.sent + WINDOW {
            return false;
        }
        self.remaining -= 1;
        code.len() == 6
            && code.bytes().all(|c| c.is_ascii_digit())
            && self.mac(sid, code).verify_slice(&self.tag).is_ok()
    }
}

fn address(input: &str) -> Option<String> {
    let email = input.trim().to_ascii_lowercase();
    let (name, domain) = email.split_once('@')?;
    if email.len() > 254
        || name.is_empty()
        || name.len() > 64
        || name.starts_with('.')
        || name.ends_with('.')
        || name.contains("..")
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
        || !domain.contains('.')
        || domain.split('.').any(|v| {
            v.is_empty()
                || v.len() > 63
                || v.starts_with('-')
                || v.ends_with('-')
                || !v.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
    {
        return None;
    }
    Some(email)
}

#[derive(Default)]
pub(super) struct Local {
    grants: HashMap<String, (i64, Arc<Account>)>,
    sent: Vec<(i64, String)>,
}

impl Local {
    pub fn cleanup(&mut self) {
        self.grants.retain(|_, (expires, _)| *expires > now());
        self.sent.retain(|(at, _)| now() - at < 86400);
    }
    pub fn revoke(&mut self, account: &str) {
        self.grants.remove(account);
    }
}

fn deliver(app: &App, rt: &mut Runtime, email: &str, code: &str) -> Result<()> {
    let recipient = hash(email);
    if rt.visit.is_some() {
        let aws = Aws::env()?;
        let t = now();
        let key = format!("mail#{recipient}");
        // Atomic, rolling cooldown even if the browser changes or delivery fails.
        aws.ddb(
            "PutItem",
            serde_json::json!({
                "TableName": aws.table,
                "Item": {"pk":{"S":"budget"},"sk":{"S":key},"expires":{"N":(t+60).to_string()}},
                "ConditionExpression": "attribute_not_exists(pk) OR expires <= :now",
                "ExpressionAttributeValues": {":now":{"N":t.to_string()}}
            }),
        )?;
        aws.admit(&format!("mail#{recipient}#{}", t / 3600), 5, t + 3600)?;
        aws.admit(&format!("mail-total#{}", t / 86400), 100, t + 86400)?;
        return aws.send_sign_in_code(
            app.config
                .email_sender
                .as_deref()
                .ok_or_else(|| message(DELIVERY_ERROR))?,
            email,
            code,
        );
    }
    rt.local_login.cleanup();
    let sent = &mut rt.local_login.sent;
    if sent.len() >= 100
        || sent
            .iter()
            .any(|(at, k)| k == &recipient && now() - at < 60)
        || sent
            .iter()
            .filter(|(at, k)| k == &recipient && now() - at < 3600)
            .count()
            >= 5
    {
        return Err(message(DELIVERY_ERROR));
    }
    sent.push((now(), recipient));
    if app.config.local_mailbox && !app.config.hosted() {
        // Local development only. Never put a code in HTTP responses or logs.
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.create(true).write(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let path = app.config.data_dir.join("test-mailbox.txt");
        if path.is_symlink() {
            return Err(message(DELIVERY_ERROR));
        }
        return options
            .open(path)
            .and_then(|mut f| writeln!(f, "{code}"))
            .map_err(|_| message(DELIVERY_ERROR));
    }
    let aws = Aws {
        region: "us-east-2".into(),
        table: String::new(),
        bucket: String::new(),
    };
    aws.send_sign_in_code(
        app.config
            .email_sender
            .as_deref()
            .ok_or_else(|| message(DELIVERY_ERROR))?,
        email,
        code,
    )
}

fn anonymous(rt: &Runtime, headers: &HeaderMap, csrf: String) -> Result<String> {
    let id = authorize(rt, headers, &basic_action(csrf))?;
    let s = &rt.sessions[&id];
    if s.account.is_some() || s.job.running || s.login.proof.is_some() {
        return Err(message("Sign out before choosing another sign-in method."));
    }
    Ok(id)
}

fn back(s: &mut Session, notice: &str) -> Response {
    s.notice = Some(notice.into());
    Redirect::to("/").into_response()
}

#[derive(Deserialize)]
pub(super) struct SendForm {
    csrf: String,
    email: String,
}

pub(super) async fn send(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<SendForm>,
) -> Response {
    if !app.config.local_mailbox && app.config.email_sender.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut rt = app.runtime.lock().unwrap();
    let id = match anonymous(&rt, &headers, form.csrf) {
        Ok(v) => v,
        Err(e) => return error_response(e),
    };
    let s = rt.sessions.get_mut(&id).unwrap();
    let Some(email) = address(&form.email) else {
        return back(s, "Enter a valid email address.");
    };
    if s.login
        .challenge
        .as_ref()
        .is_some_and(|c| now() - c.sent < 60)
    {
        return back(s, "Wait a minute before requesting another code.");
    }
    let code = format!("{:06}", OsRng.gen_range(0..1_000_000));
    let sent = deliver(&app, &mut rt, &email, &code);
    let s = rt.sessions.get_mut(&id).unwrap();
    if sent.is_err() {
        return back(s, DELIVERY_ERROR);
    }
    s.pending = None;
    s.csrf = provider::random_secret();
    s.login.challenge = Some(Challenge::issue(&id, email, &code));
    s.notice = None;
    Redirect::to("/").into_response()
}

#[derive(Deserialize)]
pub(super) struct VerifyForm {
    csrf: String,
    code: String,
}

pub(super) async fn verify(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<VerifyForm>,
) -> Response {
    if !app.config.local_mailbox && app.config.email_sender.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut rt = app.runtime.lock().unwrap();
    let id = match anonymous(&rt, &headers, form.csrf) {
        Ok(v) => v,
        Err(e) => return error_response(e),
    };
    let s = rt.sessions.get_mut(&id).unwrap();
    let Some(mut challenge) = s.login.challenge.take() else {
        return back(s, "Request a new code.");
    };
    if !challenge.check(&id, form.code.trim()) {
        if challenge.remaining > 0 && now() < challenge.sent + WINDOW {
            s.login.challenge = Some(challenge);
            return back(s, "Incorrect code. Use the latest code from your email.");
        }
        return back(s, "This code is no longer valid. Request a new one.");
    }
    let proof = Proof::new("email", &challenge.email, challenge.email.clone());
    verified(&app, &mut rt, &id, proof, &headers)
}

#[derive(Deserialize)]
pub(super) struct GoogleForm {
    csrf: String,
    credential: String,
}

fn nonce(csrf: &str) -> String {
    hash(&format!("promptlist-google:{csrf}"))
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    email: String,
    email_verified: bool,
    nonce: String,
    iat: i64,
    azp: Option<String>,
}

fn google_proof(
    token: &str,
    keys: &jsonwebtoken::jwk::JwkSet,
    client: &str,
    expected: &str,
) -> Option<Proof> {
    use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
    let header = decode_header(token).ok()?;
    if header.alg != Algorithm::RS256 {
        return None;
    }
    let key = DecodingKey::from_jwk(keys.find(&header.kid?)?).ok()?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.set_issuer(&["https://accounts.google.com", "accounts.google.com"]);
    validation.set_audience(&[client]);
    validation.leeway = 0;
    validation.validate_nbf = true;
    let claims = decode::<Claims>(token, &key, &validation).ok()?.claims;
    if !claims.email_verified
        || claims.sub.is_empty()
        || claims.sub.len() > 255
        || claims.nonce != expected
        || claims.azp.is_some_and(|azp| azp != client)
        || !(now() - WINDOW..=now() + 30).contains(&claims.iat)
    {
        return None;
    }
    // Never merge on Google email. Third-party mailbox ownership can change.
    Some(Proof::new("google", &claims.sub, address(&claims.email)?))
}

pub(super) async fn google(
    State(app): State<App>,
    headers: HeaderMap,
    Form(form): Form<GoogleForm>,
) -> Response {
    let Some(client) = app.config.google_client_id.as_deref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let expected = nonce(&form.csrf);
    let (id, epoch) = {
        let mut rt = app.runtime.lock().unwrap();
        let id = match anonymous(&rt, &headers, form.csrf) {
            Ok(v) => v,
            Err(e) => return error_response(e),
        };
        let s = rt.sessions.get_mut(&id).unwrap();
        s.csrf = provider::random_secret();
        s.pending = None;
        (id, s.csrf.clone())
    };
    let proof = async {
        jsonwebtoken::decode_header(&form.credential).ok()?;
        let response = app
            .http
            .get("https://www.googleapis.com/oauth2/v3/certs")
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .ok()?;
        let keys = provider::read_json(response, "Google").await.ok()?;
        google_proof(
            &form.credential,
            &serde_json::from_value(keys).ok()?,
            client,
            &expected,
        )
    }
    .await;
    let mut rt = app.runtime.lock().unwrap();
    let Some(s) = rt.sessions.get_mut(&id).filter(|s| s.csrf == epoch) else {
        return error_response(message(GOOGLE_ERROR));
    };
    let Some(proof) = proof else {
        return back(s, GOOGLE_ERROR);
    };
    verified(&app, &mut rt, &id, proof, &headers)
}

fn verified(app: &App, rt: &mut Runtime, id: &str, proof: Proof, headers: &HeaderMap) -> Response {
    let mut s = rt.sessions.remove(id).unwrap();
    rt.last_views.remove(id);
    let sid = provider::random_secret();
    s.login = Login {
        proof: Some(proof.clone()),
        verified_now: true,
        ..Default::default()
    };
    s.pending = None;
    s.notice = None;
    s.csrf = provider::random_secret();
    s.created = now();
    // Lambda resolves the link under the destination account lease.
    if rt.visit.is_none() {
        rt.local_login.cleanup();
        let owner = rt
            .store
            .db
            .query_row(
                "SELECT account FROM login_links WHERE identity=?",
                [&proof.key],
                |row| row.get::<_, String>(0),
            )
            .optional();
        match owner {
            Ok(Some(owner)) if app.config.allows_user(&owner) => {
                if let Some((_, account)) = rt.local_login.grants.get(&owner) {
                    s.account = Some(account.clone());
                    s.login = Login::linked("local".into());
                }
            }
            Ok(None) => (),
            _ => return error_response(message("Sign-in is unavailable.")),
        }
    }
    let account = s.account.as_ref().map(|a| a.profile.account().to_owned());
    rt.sessions.insert(sid.clone(), s);
    if let Some(account) = account {
        record_login(rt, &sid, &account, headers);
    }
    redirect(app, &sid)
}

pub(super) fn redirect(app: &App, id: &str) -> Response {
    let mut response = Redirect::to("/").into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        app.config.session_cookie(id).parse().unwrap(),
    );
    response
}

pub(super) fn local_link(rt: &mut Runtime, id: &str, account: &Arc<Account>) -> Result<()> {
    let owner = account.profile.account();
    if let Some(proof) = &rt.sessions[id].login.proof {
        if proof.expires <= now() {
            return Err(message("Verification expired. Sign in again."));
        }
        let count = rt
            .store
            .db
            .execute(
                "INSERT INTO login_links(identity,account,method) VALUES (?,?,?)
             ON CONFLICT(identity) DO UPDATE SET account=excluded.account
             WHERE login_links.account=excluded.account",
                [&proof.key, owner, &proof.method],
            )
            .map_err(|_| message(LINK_ERROR))?;
        if count != 1 {
            return Err(message(LINK_ERROR));
        }
    }
    if rt
        .store
        .db
        .prepare("SELECT 1 FROM login_links WHERE account=?")?
        .exists([owner])?
    {
        rt.local_login.grants.insert(
            owner.into(),
            (now() + crate::config::SESSION_SECONDS, account.clone()),
        );
    }
    rt.sessions.get_mut(id).unwrap().login = Login::default();
    Ok(())
}

pub(super) async fn unlink(
    State(app): State<App>,
    headers: HeaderMap,
    Form(action): Form<Action>,
) -> Response {
    let mut rt = app.runtime.lock().unwrap();
    let id = match authorize(&rt, &headers, &action) {
        Ok(v) => v,
        Err(e) => return error_response(e),
    };
    let Some(account) = rt.sessions[&id].account.as_ref() else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let owner = account.profile.account().to_owned();
    if action.consent.as_deref() != Some("yes")
        || rt.sessions.values().any(|s| {
            s.job.running
                && s.account
                    .as_ref()
                    .is_some_and(|a| a.profile.account() == owner)
        })
    {
        return error_response(message("Finish any active jobs and confirm removal."));
    }
    if rt.visit.is_none() {
        if rt
            .store
            .db
            .execute("DELETE FROM login_links WHERE account=?", [&owner])
            .is_err()
        {
            return error_response(message("Could not remove sign-ins."));
        }
        rt.local_login.revoke(&owner);
        rt.sessions.retain(|key, s| {
            key == &id
                || s.login.grant.is_none()
                || s.account
                    .as_ref()
                    .is_none_or(|a| a.profile.account() != owner)
        });
    }
    let s = rt.sessions.get_mut(&id).unwrap();
    s.csrf = provider::random_secret();
    s.login = Login::default();
    s.notice = Some("Linked sign-ins removed.".into());
    Redirect::to("/?tab=settings").into_response()
}

pub(super) fn methods(rt: &Runtime, account: &str) -> Result<Vec<String>> {
    if rt.visit.is_some() {
        return serverless::login_methods(account);
    }
    let mut statement = rt
        .store
        .db
        .prepare("SELECT method FROM login_links WHERE account=? ORDER BY method")?;
    Ok(statement
        .query_map([account], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

#[derive(Clone)]
pub(super) struct GoogleButton;

impl Login {
    pub fn linked(id: String) -> Self {
        Self {
            grant: Some(id),
            ..Default::default()
        }
    }
    pub fn show_options(&self) -> bool {
        self.challenge.is_none() && self.proof.is_none()
    }
    pub fn cancel_code(&mut self) {
        self.challenge = None;
    }
    // A provider can be switched off while a browser is entering a code or
    // authorizing a link on Spotify. Invalidate that pending link as well.
    pub fn discard_disabled_proof(&mut self, config: &Config) -> bool {
        let email = config.email_sender.is_some() || config.local_mailbox;
        if !email {
            self.challenge = None;
        }
        self.proof
            .take_if(|proof| match proof.method.as_str() {
                "email" => !email,
                "google" => config.google_client_id.is_none(),
                _ => true,
            })
            .is_some()
    }
    pub fn expire(&mut self) -> bool {
        if self
            .challenge
            .as_ref()
            .is_some_and(|c| c.sent + WINDOW <= now())
        {
            self.challenge = None;
        }
        if self.proof.as_ref().is_some_and(|p| p.expires <= now()) {
            self.proof = None;
            return true;
        }
        false
    }
}

pub(super) fn screen(s: &Session, google: Option<&str>, email: bool) -> Markup {
    use views::action_form;
    let csrf = &s.csrf;
    html! {
        section.connect-stage aria-label="Sign in" {
            @if google.is_none() && !email && s.login.show_options() {
                (action_form(csrf,"/auth/connect","Connect Spotify","primary connect-button",false))
            } @else {
                div.signin-panel {
                    @if let Some(notice)=&s.notice {p.signin-notice role="status" {(notice)}}
                    @if let Some(p)=&s.login.proof {
                        h1 {"Connect your library"}
                        p {"Signed in as " strong {(p.email)} "."}
                        p {"Link your Spotify account to use " (if p.method=="google" {"Google"} else {"email codes"}) " to open this library next time. Only connect your own account."}
                        form action="/auth/connect" method="post" {
                            (hidden(csrf))
                            input type="hidden" name="consent" value="link";
                            button.primary {"Link Spotify"}
                        }
                        (action_form(csrf,"/logout","Use another account","quiet",false))
                    } @else if let Some(c)=&s.login.challenge {
                        h1 {"Check your email"}
                        p {"Enter the latest code sent to " strong {(c.email)} ". It expires in 10 minutes."}
                        form action="/auth/email/verify" method="post" {
                            (hidden(csrf))
                            label for="code" {"6-digit code"}
                            input id="code" name="code" type="text" inputmode="numeric" autocomplete="one-time-code" pattern="[0-9]{6}" maxlength="6" required autofocus;
                            button.primary {"Sign in"}
                        }
                        div.signin-links {
                            form action="/auth/email/send" method="post" {
                                (hidden(csrf)) input type="hidden" name="email" value=(c.email);
                                button.quiet {"Resend code"}
                            }
                            (action_form(csrf,"/logout","Change email","quiet",false))
                        }
                    } @else {
                        h1 {"Sign in"}
                        @if let Some(client)=google {
                            form action="/auth/google" method="post" id="google-form" data-client=(client) data-nonce=(nonce(csrf)) {
                                (hidden(csrf)) input type="hidden" name="credential";
                                div id="google-button" aria-label="Sign in with Google" {}
                                noscript {"Enable JavaScript to use Google."}
                            }
                        }
                        (action_form(csrf,"/auth/connect","Connect Spotify","spotify-login",false))
                        @if email {
                            span.signin-divider {"or use email"}
                            form action="/auth/email/send" method="post" {
                                (hidden(csrf))
                                label for="address" {"Email"}
                                input id="address" name="email" type="email" autocomplete="email" placeholder="you@example.com" autocapitalize="none" spellcheck="false" maxlength="254" required;
                                button.primary {"Email me a code"}
                            }
                        }
                        p.signin-note {"New here? You’ll need an invited Spotify account to connect your library."}
                    }
                }
            }
            a.privacy-link href="/privacy" {"Privacy & cookies"}
        }
    }
}

#[cfg(test)]
#[path = "signin_tests.rs"]
mod tests;
