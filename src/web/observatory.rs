//! Read-only view over existing audit partitions. No session writes or account leases.
use super::*;
use crate::web::privacy::VISIT_GAP;
use std::collections::{BTreeSet, HashMap};

const ROOT: &str = "/observatory";
const DAY: i64 = 86400;
const PAGE: usize = 40;
const CSS: &str = include_str!("observatory.css");

pub(super) fn pinned(account: &str, pin: Option<&str>) -> bool {
    !account.is_empty() && pin.is_some_and(|v| v == hash(&format!("promptlist-owner:{account}")))
}

fn response_page(body: Markup) -> Value {
    use sha2::{Digest, Sha256};
    let digest = STANDARD.encode(Sha256::digest(CSS.as_bytes()));
    let mut reply = plain(200, &body.into_string());
    let h = &mut reply["headers"];
    h["content-type"] = json!("text/html; charset=utf-8");
    h["cache-control"] = json!("private, no-store");
    h["referrer-policy"] = json!("no-referrer");
    h["x-frame-options"] = json!("DENY");
    h["x-robots-tag"] = json!("noindex, nofollow, noarchive");
    h["cross-origin-resource-policy"] = json!("same-origin");
    h["content-security-policy"] = json!(format!(
        "default-src 'none'; style-src 'sha256-{digest}'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    ));
    reply
}

fn valid_path(path: &str) -> bool {
    matches!(
        path,
        "/observatory" | "/observatory/users" | "/observatory/sessions" | "/observatory/errors"
    ) || ["/observatory/users/", "/observatory/sessions/"]
        .iter()
        .any(|prefix| {
            path.strip_prefix(prefix)
                .is_some_and(|id| id.len() == 16 && id.bytes().all(|c| c.is_ascii_hexdigit()))
        })
}

fn authorized<'a>(
    config: &Config,
    saved: Option<&'a SavedSession>,
    method: &str,
    path: &str,
    headers: &HeaderMap,
    pin: Option<&str>,
) -> Option<&'a str> {
    // load_session has already checked TTL and the current revocation generation.
    let session = saved?;
    let profile = session.profile.as_ref()?;
    let account = profile.account();
    if !config.hosted()
        || !config.allows_user(account)
        || !pinned(account, pin)
        || session.tokens.is_none()
        || session.generation.as_deref().is_none_or(str::is_empty)
        || method != "GET"
        || !valid_path(path)
        || headers
            .get("sec-fetch-site")
            .is_some_and(|site| site != "same-origin" && site != "none")
    {
        return None;
    }
    Some(account)
}

pub(super) fn serve(
    aws: &Aws,
    config: &Config,
    saved: Option<&SavedSession>,
    method: &str,
    path: &str,
    query: &str,
    headers: &HeaderMap,
) -> Result<Value> {
    let denied = || plain(404, "Not found");
    let Some(account) = authorized(
        config,
        saved,
        method,
        path,
        headers,
        option_env!("PROMPTLIST_OWNER_SHA256"),
    ) else {
        return Ok(denied());
    };
    let page = if query.is_empty() {
        1
    } else if let Some(n) = query
        .strip_prefix("page=")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| (1..=10000).contains(n))
    {
        n
    } else {
        return Ok(denied());
    };
    let at = now();
    let data = read(aws, &config.allowed_users, account, at)?;
    Ok(render(&data, path, page, at)
        .map(response_page)
        .unwrap_or_else(denied))
}

#[derive(Default)]
struct Data {
    users: Vec<User>,
    visits: Vec<Visit>,
}
struct User {
    key: String,
    label: String,
    events: Vec<Event>,
}
struct Event {
    seq: i64,
    at: i64,
    kind: String,
    run: Option<String>,
    info: Value,
}
impl Event {
    fn text(&self, key: &str) -> &str {
        self.info[key].as_str().unwrap_or("")
    }
    fn failed(&self) -> bool {
        matches!(self.text("status"), "failed" | "interrupted")
            || self.info["http_status"].as_u64().unwrap_or(0) >= 400
    }
    fn built(&self) -> bool {
        self.kind == "job_finished"
            && self.text("operation") == "build"
            && self.text("status") == "completed"
    }
}
struct Visit {
    user: usize,
    key: String,
    estimated: bool,
    start: i64,
    last: i64,
    indices: Vec<usize>,
}

fn short(id: &str) -> String {
    hash(id)[..16].to_string()
}

impl Data {
    fn add(&mut self, mut user: User) {
        user.events.sort_by_key(|e| (e.at, e.seq));
        let mut by_id = HashMap::new();
        let mut prior: Option<usize> = None;
        for (i, e) in user.events.iter().enumerate() {
            let id = e.text("visit");
            let estimated = id.is_empty();
            let existing = if estimated {
                prior.filter(|&n| e.kind != "signed_in" && e.at - self.visits[n].last < VISIT_GAP)
            } else {
                by_id.get(id).copied()
            };
            let n = existing.unwrap_or_else(|| {
                let n = self.visits.len();
                let key = short(&format!(
                    "{}/{}/{}",
                    user.key,
                    id,
                    if estimated { e.seq } else { 0 }
                ));
                self.visits.push(Visit {
                    user: self.users.len(),
                    key,
                    estimated,
                    start: e.at,
                    last: e.at,
                    indices: vec![],
                });
                if !estimated {
                    by_id.insert(id, n);
                }
                n
            });
            prior = (estimated && e.kind != "sign_out").then_some(n);
            self.visits[n].last = e.at;
            self.visits[n].indices.push(i);
        }
        self.users.push(user);
    }
}

fn read(aws: &Aws, accounts: &[String], owner: &str, at: i64) -> Result<Data> {
    let mut data = Data::default();
    for account in accounts.iter().collect::<BTreeSet<_>>() {
        let pk = account_pk(account);
        let Some(identity) = aws.query(&pk, "row#audit_users#")?.into_iter().next() else {
            continue;
        };
        let identity = aws.payload(&identity)?;
        let values = &identity["values"];
        if identity["table"] != "audit_users" || values[0] != *account {
            return Err(message("Invalid audit identity"));
        }
        let key = short(
            values[1]
                .as_str()
                .ok_or_else(|| message("Missing audit identity"))?,
        );
        let label = if account == owner {
            "You".into()
        } else {
            format!("User {}", &key[..8])
        };
        let mut events = Vec::new();
        for item in aws.query(&pk, "row#app_events#")? {
            if expired(&item) {
                continue;
            }
            let row = aws.payload(&item)?;
            let v = &row["values"];
            if row["table"] != "app_events" || v[1] != *account {
                return Err(message("Invalid audit event"));
            }
            let created = v[2].as_i64().unwrap_or(0);
            if created <= at - 90 * DAY || created > at {
                continue;
            }
            events.push(Event {
                seq: v[0].as_i64().unwrap_or(0),
                at: created,
                kind: v[3].as_str().unwrap_or_default().into(),
                run: v[4].as_str().map(str::to_owned),
                info: serde_json::from_str(v[5].as_str().unwrap_or("{}"))?,
            });
        }
        data.add(User { key, label, events });
    }
    data.visits.sort_by_key(|v| std::cmp::Reverse(v.last));
    Ok(data)
}

fn when(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0)
        .unwrap()
        .format("%d %b %Y · %H:%M:%S")
        .to_string()
}
fn span(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60000 {
        format!("{:.1} s", ms as f64 / 1000.)
    } else {
        format!("{}m {}s", ms / 60000, ms / 1000 % 60)
    }
}
fn user_link(u: &User) -> Markup {
    html! {a href=(format!("{ROOT}/users/{}",u.key)) {(u.label)}}
}
fn device(e: &Event) -> String {
    format!("{} · {}", e.text("browser"), e.text("platform"))
}

fn overview(data: &Data, at: i64) -> Markup {
    let active = |days| {
        data.users
            .iter()
            .filter(|u| u.events.last().is_some_and(|e| e.at >= at - days * DAY))
            .count()
    };
    let since = at - 30 * DAY;
    let new = data
        .users
        .iter()
        .filter(|u| u.events.first().is_some_and(|e| e.at >= since))
        .count();
    let events: Vec<_> = data
        .users
        .iter()
        .flat_map(|u| &u.events)
        .filter(|e| e.at >= since)
        .collect();
    let builds: Vec<_> = events.iter().filter(|e| e.built()).collect();
    let converted = builds
        .iter()
        .filter(|b| {
            b.run.is_some()
                && events
                    .iter()
                    .any(|e| e.kind == "export_completed" && e.run == b.run)
        })
        .count();
    let times: Vec<_> = builds
        .iter()
        .filter_map(|e| e.info["elapsed_ms"].as_u64())
        .collect();
    let mean = if times.is_empty() {
        "—".into()
    } else {
        span(times.iter().sum::<u64>() / times.len() as u64)
    };
    let rate = if builds.is_empty() {
        "—".into()
    } else {
        format!("{:.0}%", 100. * converted as f64 / builds.len() as f64)
    };
    let counts: Vec<_> = (0..14)
        .rev()
        .map(|i| {
            let day = at / DAY - i;
            (
                day,
                data.visits.iter().filter(|v| v.start / DAY == day).count(),
            )
        })
        .collect();
    let peak = counts.iter().map(|c| c.1).max().unwrap().max(1);
    html! {
        div.metrics {
            @for (label,value) in [("Active · 24h",active(1)),("Active · 7d",active(7)),("Active · 30d",active(30))] {
                div {small {(label)} strong {(value)}}
            }
        }
        p {"Last 30 days · " (new) " first seen in the 90-day history · " (active(30)-new) " returning"}
        h2 {"Sessions · 14 UTC days"}
        div.chart {
            @for (day,n) in counts {
                div { b {(n)} progress max=(peak) value=(n) {} small {(chrono::DateTime::from_timestamp(day*DAY,0).unwrap().format("%d"))} }
            }
        }
        h2 {"Last 30 days"}
        @for (k,v) in [
            ("Sessions",data.visits.iter().filter(|v|v.start>=since).count().to_string()),
            ("Playlists built",builds.len().to_string()),("Average build time",mean),
            ("Builds exported",format!("{converted} of {} · {rate}",builds.len())),
            ("Recorded errors",events.iter().filter(|e|e.failed()).count().to_string())
        ] {div.row {span {(k)} b {(v)}}}
    }
}

fn directory(data: &Data) -> Markup {
    html! {
        @if data.users.is_empty(){ p {"No accounts with history."} }
        @for (i,u) in data.users.iter().enumerate() {
            article {
                h2 {(user_link(u))}
                p {(data.visits.iter().filter(|v|v.user==i).count()) " sessions · " (u.events.len()) " events"}
                (logins(u))
            }
        }
    }
}
fn logins(u: &User) -> Markup {
    let logins: Vec<_> = u.events.iter().filter(|e| e.kind == "signed_in").collect();
    let devices: BTreeSet<_> = logins.iter().map(|e| device(e)).collect();
    html! {
        @if let (Some(first),Some(last))=(logins.first(),logins.last()) {
            p {(logins.len()) " sign-ins · " (devices.into_iter().collect::<Vec<_>>().join(", "))}
            p {"First login " (when(first.at)) br; "Last login " (when(last.at))}
        } @else {p {"No sign-ins recorded in this window."}}
        @if let Some(last)=u.events.last() {p {"Last activity " (when(last.at))}}
    }
}

fn summary(v: &Visit) -> Markup {
    html! {
        span {(if v.estimated {"Estimated"} else {"Tracked"}) " · " (v.indices.len()) " events · "
            @if v.indices.len()==1 {"Single event"} @else {(span(((v.last-v.start)*1000) as u64))}
        }
    }
}

fn pages(path: &str, page: usize, len: usize) -> Markup {
    html! { @if len>PAGE {nav {
        @if page>1 {a href=(format!("{path}?page={}",page-1)) {"Previous"}}
        span {"Page " (page) " of " (len.div_ceil(PAGE))}
        @if page*PAGE<len {a href=(format!("{path}?page={}",page+1)) {"Next"}}
    }}}
}

// Deliberately omit free-form error messages, URLs, prompt text and credentials.
fn action(e: &Event) -> Markup {
    html! {
        div {
            b {(e.kind.replace('_'," "))}
            @for key in ["operation","status","tab","command"] {
                @if !e.text(key).is_empty() {" · " (e.text(key))}
            }
            @if e.kind=="signed_in" {" · " (device(e))}
            @if let Some(code)=e.info["http_status"].as_u64() {" · HTTP " (code)}
            @if let Some(ms)=e.info["elapsed_ms"].as_u64().or_else(||e.info["request_ms"].as_u64()) {" · " (span(ms))}
            @if let Some(n)=e.info["remaining"].as_u64() {" · " (n) " left"}
            @if let Some(n)=e.info["tracks"].as_u64() {" · " (n) " tracks"}
        }
    }
}

fn timeline(data: &Data, path: &str, page: usize) -> Option<Markup> {
    let selected = path
        .strip_prefix("/observatory/users/")
        .map(|id| data.users.iter().position(|u| u.key == id));
    if selected == Some(None) {
        return None;
    }
    let selected = selected.flatten();
    let session = path.strip_prefix("/observatory/sessions/");
    let errors = path == "/observatory/errors";
    let mut rows = vec![];
    for v in &data.visits {
        if selected.is_some_and(|n| n != v.user) || session.is_some_and(|id| id != v.key) {
            continue;
        }
        let u = &data.users[v.user];
        for &i in &v.indices {
            let e = &u.events[i];
            if !errors || e.failed() {
                rows.push((u, v, e))
            }
        }
    }
    rows.sort_by_key(|(_, _, e)| std::cmp::Reverse((e.at, e.seq)));
    if session.is_some() && rows.is_empty() {
        return None;
    }
    Some(html! {
        @if let Some(n)=selected {
            h2 {(data.users[n].label)}
            (logins(&data.users[n]))
        }
        @if session.is_some() {
            @if let Some((u,v,_))=rows.first() {
                h2 {(user_link(u))}
                (summary(v))
            }
        }
        @if errors {p {"Failed or interrupted jobs and recorded HTTP errors. Infrastructure alerts stay in Slack."}}
        @if rows.is_empty() {p {"No matching events."}}
        @for (u,v,e) in rows.iter().skip((page-1)*PAGE).take(PAGE) {
            article class=[e.failed().then_some("failure")] {
                small {
                    (when(e.at))
                    @if errors {" · " (user_link(u))}
                    @if session.is_none() {" · " a href=(format!("{ROOT}/sessions/{}",v.key)) {(if v.estimated {"Estimated session"} else {"Tracked session"})}}
                }
                (action(e))
            }
        }
        (pages(path,page,rows.len()))
    })
}

fn render(data: &Data, path: &str, page: usize, at: i64) -> Option<Markup> {
    let tabs = [
        (ROOT, "Overview"),
        ("/observatory/users", "Users"),
        ("/observatory/sessions", "Sessions"),
        ("/observatory/errors", "Errors"),
    ];
    let (current, title) = tabs.iter().rev().find(|(link, _)| path.starts_with(link))?;
    let content = match path {
        ROOT => overview(data, at),
        "/observatory/users" => directory(data),
        "/observatory/sessions" => html! {
            p {"Sessions split at sign-in or after 30 minutes of inactivity. Older sessions are estimated. Duration covers the first to last recorded action."}
            @if data.visits.is_empty(){p {"No sessions recorded."}}
            @for v in data.visits.iter().skip((page-1)*PAGE).take(PAGE) {
                article {
                    div {a href=(format!("{ROOT}/sessions/{}",v.key)) {(when(v.start))} " · " (user_link(&data.users[v.user]))}
                    (summary(v))
                }
            }
            (pages(path,page,data.visits.len()))
        },
        _ => timeline(data, path, page)?,
    };
    let heading = if path.starts_with("/observatory/users/") {
        "Activity"
    } else if path.starts_with("/observatory/sessions/") {
        "Session"
    } else {
        title
    };
    Some(html! {
        (DOCTYPE) html lang="en" {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title {(heading) " · Promptlist"}
                style {(maud::PreEscaped(CSS))}
            }
            body {main {
                header {a href="/" {"← Promptlist"} small {"Observatory · Read only"}}
                nav aria-label="Observatory" {
                    @for (link,label) in tabs {a href=(link) aria-current=[(link==*current).then_some("page")] {(label)}}
                }
                h1 {(heading)}
                (content)
                footer {"Last 90 days · UTC · Signed-in activity only. Navigation and playback require opt-in."}
            }}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_routes_require_pinned_hosted_identity_and_read_only_navigation() {
        let mut config = Config::from_values(
            HashMap::from([
                ("SPOTIFY_CLIENT_ID".into(), "b".repeat(32)),
                (
                    "SPOTIFY_REDIRECT_URI".into(),
                    "https://promptlist.lat/callback".into(),
                ),
                ("PROMPTLIST_MODE".into(), "hosted".into()),
                ("PROMPTLIST_ALLOWED_USERS".into(), "owner,other".into()),
            ]),
            Default::default(),
        )
        .unwrap();
        let saved = |id: &str| {
            serde_json::from_value::<SavedSession>(json!({
            "csrf":"dummy","created":now(),"generation":"live","profile":{"id":id,"display_name":"owner"},
            "tokens":{"access":"fake","refresh":"fake","expires_at":now()+100}
        })).unwrap()
        };
        let mut owner = saved("owner");
        let other = saved("other");
        let hash = hash("promptlist-owner:owner");
        let pin = Some(hash.as_str());
        let mut h = HeaderMap::new();
        for path in [
            ROOT,
            "/observatory/sessions",
            "/observatory/users",
            "/observatory/errors",
            "/observatory/users/123456789abcdef0",
            "/observatory/sessions/123456789abcdef0",
        ] {
            assert_eq!(
                authorized(&config, Some(&owner), "GET", path, &h, pin),
                Some("owner")
            );
            assert!(authorized(&config, None, "GET", path, &h, pin).is_none());
            assert!(authorized(&config, Some(&other), "GET", path, &h, pin).is_none());
            assert!(authorized(&config, Some(&owner), "GET", path, &h, None).is_none());
            assert!(authorized(&config, Some(&owner), "POST", path, &h, pin).is_none());
        }
        assert!(!valid_path("/observatory/users/../"));
        h.insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert!(authorized(&config, Some(&owner), "GET", ROOT, &h, pin).is_none());
        h.clear();
        owner.generation = None;
        assert!(authorized(&config, Some(&owner), "GET", ROOT, &h, pin).is_none());
        config.allowed_users.clear();
        assert!(authorized(&config, Some(&saved("owner")), "GET", ROOT, &h, pin).is_none());
    }

    #[test]
    fn separates_accounts_and_interleaved_visits_and_redacts_detail() {
        let mut d = Data::default();
        let at = 1_800_000_000;
        for key in ["0123456789abcdef", "fedcba9876543210"] {
            let events=[
                (0,"signed_in",json!({"browser":"Safari","platform":"iOS"})),
                (20,"sync_submit",json!({})),
                (1820,"signed_in",json!({})),
                (1830,"sign_out",json!({})),
                (1840,"build_submit",json!({})),
                (1850,"job_finished",json!({"visit":"secret1","operation":"build","status":"completed","elapsed_ms":2300})),
                (1860,"job_finished",json!({"visit":"secret2","operation":"sync","status":"failed","error":"secret3"})),
                (1870,"export_completed",json!({"visit":"secret1","tracks":14})),
                (1880,"view",json!({"visit":"secret2","tab":"<script>"}))
            ].into_iter().enumerate().map(|(seq,(t,kind,info))|Event{at:at-2000+t,seq:seq as i64,kind:kind.into(),info,run:Some(key.into())}).collect();
            d.add(User {
                key: key.into(),
                label: format!("User {}", &key[..8]),
                events,
            });
        }
        assert_eq!(d.visits.len(), 10);
        assert_eq!(d.visits.iter().filter(|v| v.estimated).count(), 6);
        assert_eq!(d.visits[3].indices, [5, 7]);
        assert_ne!(d.visits[3].key, d.visits[8].key);
        assert!(render(&d, "/observatory/users/0000000000000000", 1, at).is_none());
        for (name, path) in [
            ("overview", ROOT),
            ("users", "/observatory/users"),
            ("sessions", "/observatory/sessions"),
            ("errors", "/observatory/errors"),
            ("timeline", "/observatory/users/0123456789abcdef"),
            ("visit", &format!("{ROOT}/sessions/{}", d.visits[3].key)),
        ] {
            let reply = response_page(render(&d, path, 1, at).unwrap());
            let body = reply["body"].as_str().unwrap();
            assert!(!body.contains("secret") && !body.contains("<script>"));
            assert_eq!(reply["headers"]["cache-control"], "private, no-store");
            if name == "errors" {
                assert!(body.contains("failed") && !body.contains("completed"))
            }
            if name == "overview" {
                assert!(body.contains("2 of 2 · 100%"))
            }
            if name == "visit" {
                assert!(body.contains("14 tracks") && !body.contains("failed"))
            }
            if let Ok(dir) = std::env::var("PROMPTLIST_FIXTURE_DIR") {
                std::fs::write(
                    std::path::Path::new(&dir).join(format!("{name}.json")),
                    reply.to_string(),
                )
                .unwrap();
            }
        }
    }
}
