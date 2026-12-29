use super::*;
use crate::web::tests::{seeded_app, test_app};
use axum::body::{Body, to_bytes};
use serde_json::json;
use tower::ServiceExt;

fn post_request(app: &App, id: &str, path: &str, body: &str) -> Request {
    Request::builder()
        .method("POST")
        .uri(path)
        .header(header::HOST, app.config.host_header())
        .header(header::ORIGIN, app.config.origin())
        .header(header::COOKIE, format!("promptlist_session={id}"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body.to_string()))
        .unwrap()
}

async fn open(app: &App) -> (String, String, String) {
    let r = router(app.clone())
        .oneshot(
            Request::builder()
                .uri("/")
                .header(header::HOST, app.config.host_header())
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let id = cookie::Cookie::parse(r.headers()[header::SET_COOKIE].to_str().unwrap())
        .unwrap()
        .value()
        .to_owned();
    let csrf = app.runtime.lock().unwrap().sessions[&id].csrf.clone();
    let text = String::from_utf8(to_bytes(r.into_body(), 100_000).await.unwrap().to_vec()).unwrap();
    (id, csrf, text)
}

#[test]
fn code_is_bound_to_browser_and_expires_and_is_attempt_limited() {
    let mut c = Challenge::issue("browser", "a@example.test".into(), "000042");
    assert!(!serde_json::to_string(&c).unwrap().contains("000042"));
    assert!(!c.check("other", "000042"));
    assert!(c.check("browser", "000042"));
    let mut expired = c.clone();
    expired.sent = now() - WINDOW;
    assert!(!expired.check("browser", "000042"));
    for guess in ["42", "000043", "000041"] {
        assert!(!c.check("browser", guess));
    }
    assert!(!c.check("browser", "000042"));
    let mut replacement = Challenge::issue("browser", "a@example.test".into(), "654321");
    assert!(!replacement.check("browser", "000042"));
    assert!(replacement.check("browser", "654321"));
}

#[test]
fn email_addresses_are_single_and_normalized() {
    assert_eq!(
        address(" Test+Mail@Example.COM ").unwrap(),
        "test+mail@example.com"
    );
    for input in [
        "a@b",
        "a@b.c\r\nbcc:x@y.z",
        "a@b.c,d@e.f",
        "a@b@c.d",
        "a@..test",
        "..@t.test",
        "a@b-.test",
        "@example.test",
    ] {
        assert!(address(input).is_none());
    }
}

#[test]
fn test_delivery_cannot_be_enabled_in_hosted_mode() {
    let values = HashMap::from([
        ("SPOTIFY_CLIENT_ID".into(), "a".repeat(32)),
        (
            "SPOTIFY_REDIRECT_URI".into(),
            "https://promptlist.lat/callback".into(),
        ),
        ("PROMPTLIST_MODE".into(), "hosted".into()),
        ("PROMPTLIST_ALLOWED_USERS".into(), "fixture".into()),
        ("PROMPTLIST_LOCAL_MAILBOX".into(), "1".into()),
    ]);
    assert!(Config::from_values(values, Default::default()).is_err());
}

#[tokio::test]
async fn privacy_describes_only_configured_sign_in_methods() {
    for google in [true, false] {
        for email in [true, false] {
            let (mut app, _dir) = test_app();
            let config = Arc::get_mut(&mut app.config).unwrap();
            config.google_client_id = google.then(|| "test.apps.googleusercontent.com".into());
            config.email_sender = email.then(|| "noreply@example.test".into());
            let Html(notice) = privacy::notice(State(app)).await;
            assert!(notice.contains("Your Spotify account"));
            assert_eq!(notice.contains("Google"), google);
            assert_eq!(notice.contains("Amazon SES"), email);
            assert_eq!(notice.contains("linked identifier"), google || email);
        }
    }
}

#[tokio::test]
async fn switching_to_spotify_only_discards_unfinished_links() {
    let (app, _dir) = test_app();
    let email = "test@example.test";
    for method in ["google", "email"] {
        let mut login = Login {
            proof: Some(Proof::new(method, "example", email.into())),
            ..Default::default()
        };
        assert!(login.discard_disabled_proof(&app.config));
        assert!(login.show_options());
    }
    let mut login = Login {
        challenge: Some(Challenge::issue("browser", email.into(), "123456")),
        ..Default::default()
    };
    assert!(!login.discard_disabled_proof(&app.config));
    assert!(login.show_options());
}

#[tokio::test]
async fn disabled_methods_and_unsigned_requests_cannot_send() {
    let (mut app, dir) = test_app();
    let (id, csrf, html) = open(&app).await;
    assert!(!html.contains("/auth/email") && !html.contains("/auth/google"));
    for path in ["/auth/email/send", "/auth/email/verify", "/auth/google"] {
        let req = post_request(
            &app,
            &id,
            path,
            &format!("csrf={csrf}&email=test@example.test&credential=invalid&code=000000"),
        );
        assert_eq!(
            router(app.clone()).oneshot(req).await.unwrap().status(),
            404
        );
    }
    Arc::get_mut(&mut app.config).unwrap().local_mailbox = true;
    let req = post_request(
        &app,
        &id,
        "/auth/email/send",
        "csrf=wrong&email=test@example.test",
    );
    assert_eq!(
        router(app.clone()).oneshot(req).await.unwrap().status(),
        400
    );
    assert!(!dir.path().join("test-mailbox.txt").exists());
}

#[tokio::test]
async fn email_proof_rotates_cookie_and_requires_explicit_spotify_grant() {
    let (mut app, dir) = test_app();
    let cfg = Arc::get_mut(&mut app.config).unwrap();
    cfg.local_mailbox = true;
    cfg.google_client_id = Some("test.apps.googleusercontent.com".into());
    let (id, csrf, text) = open(&app).await;
    assert!(text.contains("/auth/google") && text.contains("/auth/email/send"));
    let req = post_request(
        &app,
        &id,
        "/auth/email/send",
        &format!("csrf={csrf}&email=test@example.test"),
    );
    assert_eq!(
        router(app.clone()).oneshot(req).await.unwrap().status(),
        303
    );
    let code = std::fs::read_to_string(dir.path().join("test-mailbox.txt")).unwrap();
    let csrf = app.runtime.lock().unwrap().sessions[&id].csrf.clone();
    let body = format!("csrf={csrf}&code={}", code.trim());
    let verify = || post_request(&app, &id, "/auth/email/verify", &body);
    let r = router(app.clone()).oneshot(verify()).await.unwrap();
    let new = cookie::Cookie::parse(r.headers()[header::SET_COOKIE].to_str().unwrap())
        .unwrap()
        .value()
        .to_owned();
    assert_ne!(id, new);
    assert_eq!(
        router(app.clone())
            .oneshot(verify())
            .await
            .unwrap()
            .status(),
        400
    );
    let csrf = {
        let rt = app.runtime.lock().unwrap();
        let s = &rt.sessions[&new];
        assert!(s.account.is_none() && s.login.challenge.is_none() && !s.auto_sync_pending);
        assert_eq!(s.login.proof.as_ref().unwrap().method, "email");
        s.csrf.clone()
    };
    for (suffix, status) in [("", 400), ("&consent=link", 303)] {
        let req = post_request(&app, &new, "/auth/connect", &format!("csrf={csrf}{suffix}"));
        let reply = router(app.clone()).oneshot(req).await.unwrap();
        assert_eq!(reply.status(), status);
        if status == 303 {
            assert!(
                reply.headers()[header::LOCATION]
                    .to_str()
                    .unwrap()
                    .contains("show_dialog=true")
            );
        }
    }
}

#[tokio::test]
async fn explicit_links_restore_same_library_and_cannot_be_reassigned() {
    let (app, _dir, server, _) = seeded_app().await;
    let (id, _, _) = open(&app).await;
    let (second, _, _) = open(&app).await;
    let mut rt = app.runtime.lock().unwrap();
    let account = rt.sessions["fixture"].account.clone().unwrap();
    let email = "user@example.test";
    let proof = Proof::new("email", email, email.into());
    rt.sessions.get_mut(&id).unwrap().login.proof = Some(proof.clone());
    local_link(&mut rt, &id, &account).unwrap();
    let other = Arc::new(Account {
        profile: Profile {
            id: "other".into(),
            account_id: None,
            display_name: None,
        },
        api: Spotify::fixture("http://127.0.0.1".into()),
    });
    rt.sessions.get_mut(&id).unwrap().login.proof = Some(proof.clone());
    assert!(local_link(&mut rt, &id, &other).is_err());
    rt.sessions.get_mut(&id).unwrap().login.proof = Some(Proof::new(
        "email",
        "new@example.test",
        "new@example.test".into(),
    ));
    assert!(local_link(&mut rt, &id, &account).is_err());
    let google = Proof::new("google", "new-google-sub", email.into());
    let _ = verified(&app, &mut rt, &id, google, &HeaderMap::new());
    assert_eq!(
        rt.sessions.values().filter(|s| s.account.is_some()).count(),
        1
    );
    let _ = verified(&app, &mut rt, &second, proof.clone(), &HeaderMap::new());
    let s = rt
        .sessions
        .values()
        .find(|s| s.login.grant.is_some())
        .unwrap();
    assert_eq!(s.account.as_ref().unwrap().profile.account(), "fixture");
    assert!(!s.auto_sync_pending);
    rt.store.disconnect("fixture").unwrap();
    assert!(
        !rt.store
            .db
            .prepare("SELECT 1 FROM login_links WHERE identity=?")
            .unwrap()
            .exists([proof.key])
            .unwrap()
    );
    server.abort();
}

#[test]
fn google_checks_signature_issuer_audience_time_nonce_and_verified_email() {
    // Ephemeral local signing key for the verifier. No test credentials in source.
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as b64};
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("synthetic.pem");
    let run = |args: &[&str]| {
        let out = Command::new("openssl").args(args).output().unwrap();
        assert!(out.status.success());
        out.stdout
    };
    run(&["genrsa", "-out", key.to_str().unwrap(), "2048"]);
    let modulus = String::from_utf8(run(&[
        "rsa",
        "-in",
        key.to_str().unwrap(),
        "-noout",
        "-modulus",
    ]))
    .unwrap();
    let hex = modulus.trim().strip_prefix("Modulus=").unwrap();
    let n: Vec<_> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let keys = serde_json::from_value(
        json!({"keys":[{"kty":"RSA","kid":"test","alg":"RS256","n":b64.encode(n),"e":"AQAB"}]}),
    )
    .unwrap();
    let data = dir.path().join("claims");
    let signed = |claims: &serde_json::Value| {
        let input = format!(
            "{}.{}",
            b64.encode(br#"{"kid":"test","alg":"RS256"}"#),
            b64.encode(claims.to_string())
        );
        std::fs::write(&data, &input).unwrap();
        let signature = run(&[
            "dgst",
            "-sha256",
            "-sign",
            key.to_str().unwrap(),
            data.to_str().unwrap(),
        ]);
        format!("{input}.{}", b64.encode(signature))
    };
    let claims = json!({"sub":"abc","email":"one@example.test","email_verified":true,"nonce":"nonce","aud":"client","iss":"https://accounts.google.com","iat":now(),"exp":now()+3600});
    let check = |token: &str| google_proof(token, &keys, "client", "nonce");
    let token = signed(&claims);
    assert_eq!(
        check(&token).unwrap().key,
        Proof::new("google", "abc", "two@example.test".into()).key
    );
    assert!(check(&format!("{token}bad")).is_none());
    for (key, value) in [
        ("aud", json!("other")),
        ("iss", json!("evil")),
        ("azp", json!("bad")),
        ("email_verified", json!(false)),
        ("nonce", json!("other")),
        ("exp", json!(now() - 1)),
        ("iat", json!(now() - 700)),
    ] {
        let mut invalid = claims.clone();
        invalid[key] = value;
        assert!(check(&signed(&invalid)).is_none(), "{key}");
    }
}
