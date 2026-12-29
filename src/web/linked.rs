//! Hosted login index. Forward and reverse links change atomically under the
//! Spotify account lease. Tokens only live in the private expiring grant.
use super::*;
use crate::cloud::key;
use std::collections::BTreeMap;

type Links = BTreeMap<String, String>;

#[derive(Serialize, Deserialize)]
pub(super) struct Grant {
    pub id: String,
    pub generation: String,
    pub profile: Profile,
    pub tokens: provider::Tokens,
    pub until: i64,
}

pub(super) fn links(aws: &Aws, pk: &str) -> Result<Links> {
    let Some(raw) = aws.get(pk, "links")? else {
        return Ok(Links::new());
    };
    Ok(serde_json::from_value(decode(&raw)?)?)
}

fn owner(aws: &Aws, proof: &signin::Proof) -> Result<Option<String>> {
    aws.get(&proof.key, "owner")?
        .map(|raw| Ok(serde_json::from_value(decode(&raw)?)?))
        .transpose()
}

pub(super) fn grant(aws: &Aws, account: &str, generation: &str) -> Result<Option<Grant>> {
    let Some(raw) = aws.get(&account_pk(account), "grant")? else {
        return Ok(None);
    };
    valid_grant(&raw, account, generation)
}

fn valid_grant(raw: &Value, account: &str, generation: &str) -> Result<Option<Grant>> {
    if generation.is_empty() || expired(raw) {
        return Ok(None);
    }
    let grant: Grant = serde_json::from_value(decode(raw)?)?;
    Ok((grant.until > now()
        && raw["grant_id"]["S"] == grant.id
        && grant.generation == generation
        && grant.profile.account() == account)
        .then_some(grant))
}

fn grant_item(pk: &str, grant: &Grant) -> Result<Value> {
    let mut row = item(
        pk,
        "grant",
        &serde_json::to_value(grant)?,
        Some(grant.until),
    )?;
    row["grant_id"] = json!({"S":grant.id});
    Ok(row)
}

pub(super) fn refresh(
    aws: &Aws,
    account: &str,
    generation: &str,
    id: &str,
    tokens: provider::Tokens,
) -> Result<()> {
    let Some(mut current) = grant(aws, account, generation)?.filter(|g| g.id == id) else {
        return Err(message("Spotify authorization expired."));
    };
    if current.tokens == tokens {
        return Ok(());
    }
    current.tokens = tokens;
    aws.ddb(
        "PutItem",
        json!({"TableName":aws.table,"Item":grant_item(&account_pk(account),&current)?,
        "ConditionExpression":"grant_id = :id","ExpressionAttributeValues":{":id":{"S":id}}}),
    )?;
    Ok(())
}

// Called only for a newly verified sign-in. Check both directions under
// the account lease so unlink and deletion cannot race a returning device.
pub(super) fn resolve(app: &App, aws: &Arc<Aws>, id: &str) -> Result<Option<Arc<Lease>>> {
    let login = app.runtime.lock().unwrap().sessions[id].login.clone();
    let Some(proof) = login
        .proof
        .filter(|p| login.verified_now && p.expires > now())
    else {
        return Ok(None);
    };
    let Some(account) = owner(aws, &proof)?.filter(|a| app.config.allows_user(a)) else {
        return Ok(None);
    };
    let pk = account_pk(&account);
    let lease = Arc::new(aws.lock(&pk, 45)?);
    let control = aws
        .get(&pk, "control")?
        .map(|v| decode(&v))
        .transpose()?
        .unwrap_or_default();
    let Some(grant) = grant(aws, &account, control["generation"].as_str().unwrap_or(""))? else {
        lease.release()?;
        return Ok(None);
    };
    if links(aws, &pk)?.get(&proof.method) != Some(&proof.key) {
        lease.release()?;
        return Ok(None);
    }
    let mut rt = app.runtime.lock().unwrap();
    let s = rt.sessions.get_mut(id).unwrap();
    s.account = Some(Arc::new(Account {
        profile: grant.profile,
        api: Spotify::new(
            app.http.clone(),
            app.config.client_id.clone(),
            grant.tokens,
            app.gate.clone(),
            app.quota.clone(),
        ),
    }));
    s.login = signin::Login::linked(grant.id);
    Ok(Some(lease))
}

fn binding(
    table: &str,
    owner: &str,
    proof: &signin::Proof,
    mut links: Links,
    grant: &Grant,
) -> Result<Vec<Value>> {
    if proof.expires <= now() || links.get(&proof.method).is_some_and(|k| k != &proof.key) {
        return Err(message("Sign-in verification expired or already linked."));
    }
    let pk = account_pk(owner);
    links.insert(proof.method.clone(), proof.key.clone());
    let forward = item(&proof.key, "owner", &json!(owner), None)?;
    Ok(vec![
        json!({"Put":{"TableName":table,"Item":forward,
            "ConditionExpression":"attribute_not_exists(pk) OR #p = :same","ExpressionAttributeNames":{"#p":"payload"},
            "ExpressionAttributeValues":{":same":forward["payload"]}}}),
        json!({"Put":{"TableName":table,"Item":item(&pk,"links",&json!(links),None)?}}),
        json!({"Put":{"TableName":table,"Item":grant_item(&pk,grant)?}}),
    ])
}

pub(super) async fn bind(
    app: &App,
    id: &str,
    account: &Account,
    generation: &str,
    lease: &Lease,
) -> Result<bool> {
    let proof = app.runtime.lock().unwrap().sessions[id].login.proof.clone();
    let Some(proof) = proof else { return Ok(true) };
    let aws = &lease.aws;
    let owner_id = account.profile.account();
    let existing = links(aws, &lease.pk)?;
    if proof.expires <= now()
        || owner(aws, &proof)?.is_some_and(|v| v != owner_id)
        || existing.get(&proof.method).is_some_and(|k| k != &proof.key)
    {
        let mut rt = app.runtime.lock().unwrap();
        let s = rt.sessions.get_mut(id).unwrap();
        s.account = None;
        s.auto_sync_pending = false;
        s.notice = Some(
            "This link couldn't be confirmed. Sign in with Spotify to manage existing links."
                .into(),
        );
        s.login = Default::default();
        return Ok(false);
    }
    let grant = Grant {
        id: grant(aws, owner_id, generation)?
            .map(|g| g.id)
            .unwrap_or_else(provider::random_secret),
        generation: generation.to_owned(),
        profile: account.profile.clone(),
        tokens: account.api.saved_tokens().await,
        until: now() + crate::config::SESSION_SECONDS,
    };
    lease.commit(binding(&aws.table, owner_id, &proof, existing, &grant)?)?;
    app.runtime
        .lock()
        .unwrap()
        .sessions
        .get_mut(id)
        .unwrap()
        .login = signin::Login::linked(grant.id);
    Ok(true)
}

pub(super) fn remove(lease: &Lease, account: &str) -> Result<()> {
    let aws = &lease.aws;
    let mut writes = vec![];
    for identity in links(aws, &lease.pk)?.values() {
        writes.push(
            json!({"Delete":{"TableName":aws.table,"Key":key(identity,"owner"),
            "ConditionExpression":"attribute_not_exists(pk) OR #p = :same","ExpressionAttributeNames":{"#p":"payload"},
            "ExpressionAttributeValues":{":same":{"S":serde_json::to_string(account)?}}}}),
        );
    }
    for sk in ["links", "grant"] {
        writes.push(json!({"Delete":{"TableName":aws.table,"Key":key(&lease.pk,sk)}}));
    }
    lease.commit(writes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (signin::Proof, Grant) {
        let email = "synthetic@example.test";
        let proof = signin::Proof {
            key: format!("signin#email#{}", hash(email)),
            method: "email".into(),
            email: email.into(),
            expires: now() + 600,
        };
        let grant = Grant {
            id: "opaque-reference".into(),
            generation: "active".into(),
            until: now() + 3600,
            profile: Profile {
                id: "owner".into(),
                account_id: None,
                display_name: None,
            },
            tokens: serde_json::from_value(
                json!({"access":"fixture","refresh":"fixture","expires_at":now()+3600}),
            )
            .unwrap(),
        };
        (proof, grant)
    }

    #[test]
    fn link_commit_requires_matching_owner_and_reverse_index() {
        let (mut proof, grant) = fixture();
        let writes = binding("table", "owner", &proof, Links::new(), &grant).unwrap();
        assert_eq!(writes.len(), 3);
        let forward = &writes[0]["Put"];
        assert_eq!(forward["Item"]["pk"]["S"], proof.key);
        assert_eq!(
            forward["ExpressionAttributeValues"][":same"],
            forward["Item"]["payload"]
        );
        assert!(
            forward["ConditionExpression"]
                .as_str()
                .unwrap()
                .contains("attribute_not_exists(pk)")
        );
        let reverse = &writes[1]["Put"]["Item"];
        assert_eq!(reverse["pk"]["S"], account_pk("owner"));
        assert_eq!(decode(reverse).unwrap()["email"], proof.key);
        assert!(!json!(writes).to_string().contains(&proof.email));
        let taken = Links::from([("email".into(), "another-identity".into())]);
        assert!(binding("table", "owner", &proof, taken, &grant).is_err());
        proof.expires = now() - 1;
        assert!(binding("table", "owner", &proof, Links::new(), &grant).is_err());
    }

    #[test]
    fn account_generation_and_expiry_are_checked_before_restoring_tokens() {
        let (_, grant) = fixture();
        let mut raw = grant_item(&account_pk("owner"), &grant).unwrap();
        assert!(valid_grant(&raw, "owner", "active").unwrap().is_some());
        assert!(valid_grant(&raw, "owner", "removed").unwrap().is_none());
        assert!(valid_grant(&raw, "different", "active").unwrap().is_none());
        raw["expires"]["N"] = json!((now() - 1).to_string());
        assert!(valid_grant(&raw, "owner", "active").unwrap().is_none());
    }

    #[test]
    fn existing_spotify_sessions_still_deserialize() {
        let legacy = json!({"csrf":"fixture","created":now(),"profile":{"id":"owner"},"tokens":{"access":"fixture","refresh":"fixture","expires_at":now()+3600},"generation":"active"});
        let saved: SavedSession = serde_json::from_value(legacy).unwrap();
        assert!(saved.login.grant.is_none() && saved.login.proof.is_none());
        assert_eq!(saved.profile.unwrap().account(), "owner");
        assert!(saved.tokens.is_some());
    }
}
