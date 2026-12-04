use super::*;

#[test]
fn tokens() {
    let t = new_token();
    assert!(well_formed_token(&t), "{t}");
    assert!(!well_formed_token("spk_short"));
    assert!(!well_formed_token(&format!("xyz_{}", &t[4..])));
    let h = token_hash(&t);
    assert!(config::parse_token_hash(&h).is_some());
}

#[test]
fn password_hashes() {
    let h = hash_password_with("pw", 8, 1, 1).unwrap();
    assert!(h.starts_with("$argon2id$v=19$m=8,t=1,p=1$"), "{h}");
    assert!(verify_password(b"pw", &h));
    assert!(!verify_password(b"px", &h));
}

fn epoch_auth() -> (tempfile::TempDir, Auth) {
    let directory = tempfile::tempdir().unwrap();
    let config: FileConfig = toml::from_str("version = 1").unwrap();
    let auth = Auth::from_config(&config, directory.path()).unwrap();
    (directory, auth)
}

fn epoch_owner() -> Identity {
    Identity {
        kind: Kind::User,
        name: "epoch-owner".into(),
        groups: vec![],
        display_name: None,
    }
}

fn epoch_token(auth: &Auth) -> TokenRecord {
    TokenRecord {
        id: "tok_epoch_fixture".into(),
        name: "epoch fixture".into(),
        hash: token_hash(&new_token()),
        owner: epoch_owner(),
        parent: None,
        scope: super::super::Scope::all(),
        created: store::rfc3339(auth.now()),
        expires: store::rfc3339(auth.now() + 3600),
        via: "api".into(),
        client: None,
        last_used: None,
    }
}

#[test]
fn token_reissue_changes_the_real_auth_epoch_without_policy_reload() {
    let (_directory, auth) = epoch_auth();
    let record = epoch_token(&auth);
    auth.tokens.insert(record.clone(), auth.now()).unwrap();
    let before = auth.epoch();
    auth.tokens
        .reissue(&record.id, auth.now())
        .unwrap()
        .unwrap();
    assert_ne!(
        auth.epoch(),
        before,
        "token reissue must invalidate already authenticated grants"
    );
    let stable = auth.epoch();
    auth.tokens.touch(&record.id, auth.now());
    assert_eq!(
        auth.epoch(),
        stable,
        "last-used bookkeeping must not revoke authority"
    );
}

/// A principal authenticated with `token_id` or `session`, as enforce builds it.
fn credential_principal(token_id: Option<&str>, session: Option<[u8; 32]>) -> Principal {
    Principal::new(
        Kind::User,
        "epoch-owner",
        Scheme::Session,
        Access::of(Grants::default()),
    )
    .with_info(PrincipalInfo {
        token_id: token_id.map(str::to_string),
        session,
        ..Default::default()
    })
}

#[test]
fn token_mint_keeps_the_generation_and_revocation_ends_only_that_token() {
    let (_directory, auth) = epoch_auth();
    let before = auth.epoch();
    let record = epoch_token(&auth);
    auth.tokens.insert(record.clone(), auth.now()).unwrap();
    let other = TokenRecord {
        id: "tok_epoch_other".into(),
        hash: token_hash(&new_token()),
        ..epoch_token(&auth)
    };
    auth.tokens.insert(other.clone(), auth.now()).unwrap();
    assert_eq!(auth.epoch(), before, "minting must not revoke anything");
    let revoked = credential_principal(Some(&record.id), None);
    let kept = credential_principal(Some(&other.id), None);
    assert!(auth.credential_live(&revoked));
    assert_eq!(auth.tokens.remove(&[record.id]).unwrap(), 1);
    assert_eq!(
        auth.epoch(),
        before,
        "revoking one token must not invalidate other principals"
    );
    assert!(
        !auth.credential_live(&revoked),
        "token revocation must end reads bound to that token"
    );
    assert!(auth.credential_live(&kept));
}

#[test]
fn session_logout_ends_only_that_session() {
    let (_directory, auth) = epoch_auth();
    let create = || {
        auth.sessions
            .create(
                Method::Password,
                epoch_owner(),
                None,
                auth.now(),
                auth.now() + 3600,
            )
            .unwrap()
            .1
    };
    let before = auth.epoch();
    let (digest, other) = (create(), create());
    assert_eq!(auth.epoch(), before, "sign-in must not revoke anything");
    let revoked = credential_principal(None, Some(digest));
    let kept = credential_principal(None, Some(other));
    assert!(auth.sessions.remove(&digest).unwrap().is_some());
    assert_eq!(
        auth.epoch(),
        before,
        "one logout must not invalidate other principals"
    );
    assert!(
        !auth.credential_live(&revoked),
        "session logout must end reads bound to that session"
    );
    assert!(auth.credential_live(&kept));
}

#[test]
fn checked_token_mint_fails_only_after_an_exclusive_update() {
    let (_directory, auth) = epoch_auth();
    let original = auth.epoch();
    let first = epoch_token(&auth);
    assert!(
        auth.tokens
            .insert_within(first, auth.now(), usize::MAX, Some(original))
            .unwrap()
    );
    drop(auth.hold_authority_update());
    let second = TokenRecord {
        id: "tok_epoch_second".into(),
        hash: token_hash(&new_token()),
        ..epoch_token(&auth)
    };
    let error = auth
        .tokens
        .insert_within(second.clone(), auth.now(), usize::MAX, Some(original))
        .unwrap_err();
    assert!(
        error
            .downcast_ref::<super::super::store::AuthorityChanged>()
            .is_some()
    );
    assert!(!auth.tokens.contains(&second.id));
    assert!(
        auth.tokens
            .insert_within(second, auth.now(), usize::MAX, Some(auth.epoch()))
            .unwrap()
    );
}

#[test]
fn unchanged_provider_groups_do_not_revoke_an_ordinary_authentication() {
    let (_directory, auth) = epoch_auth();
    let before = auth.epoch();
    auth.refresh_owner(&epoch_owner());
    assert_eq!(auth.epoch(), before);
}

/// Issuing another user's session neither moves the global generation nor fails
/// a correct password login that overlaps it (audit AC-1).
#[tokio::test]
async fn unrelated_session_creation_does_not_fail_a_correct_concurrent_login() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("auth-config.toml");
    let password = hash_password_with("pw", 8, 1, 1).unwrap();
    std::fs::write(
        &path,
        format!("version = 1\n[[users]]\nname = \"race\"\npassword = {password:?}\n"),
    )
    .unwrap();
    let (auth, _) = Auth::open(&path, directory.path()).unwrap();
    let auth = Arc::new(auth);
    let policy = auth.policy();
    auth.password(&policy, "race", "pw", None, None, None)
        .await
        .unwrap();
    let before = auth.epoch();
    auth.sessions
        .create(
            Method::Password,
            epoch_owner(),
            None,
            auth.now(),
            auth.now() + 3600,
        )
        .unwrap();
    assert_eq!(
        auth.epoch(),
        before,
        "issuing an unrelated session must not move the global generation"
    );
    let hold = auth.hold_verifications();
    let other = auth.clone();
    let pending = tokio::spawn(async move { other.check_password("race", "pw", None, None).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while auth.argon_load().1 == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // another user signs in while the password is checked
    auth.sessions
        .create(
            Method::Password,
            epoch_owner(),
            None,
            auth.now(),
            auth.now() + 3600,
        )
        .unwrap();
    drop(hold);
    let result = pending.await.unwrap().unwrap();
    assert!(
        result.is_some(),
        "a correct password login failed because an unrelated session was created"
    );
}

#[tokio::test]
async fn password_login_completion_after_reload_cannot_issue_old_grants() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("auth-config.toml");
    let password = hash_password_with("pw", 8, 1, 1).unwrap();
    let config = |level| {
        format!(
            "version = 1\n[[users]]\nname = \"race\"\npassword = {password:?}\n[users.datasets]\nwiki = \"{level}\"\n"
        )
    };
    std::fs::write(&path, config("write")).unwrap();
    let (auth, _) = Auth::open(&path, directory.path()).unwrap();
    let auth = Arc::new(auth);
    let hold = auth.hold_verifications();
    let old_auth = auth.clone();
    let old = tokio::spawn(async move {
        old_auth
            .check_password_at("race", "pw", None, None, None)
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while auth.argon_load().1 == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("password login must be queued before reload");
    std::fs::write(&path, config("read")).unwrap();
    auth.reload().unwrap();
    drop(hold);
    let overlapped = old.await.unwrap();
    assert_eq!(
        overlapped.err().map(|e| e.failure),
        Some(Failure::Changed),
        "old password completion must not escape as issuable session authority"
    );
    let current = auth
        .check_password("race", "pw", None, None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.level("wiki"), Some(Level::Read));
}

#[tokio::test]
async fn old_basic_completion_after_reload_cannot_repopulate_current_grants() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("auth-config.toml");
    let password = hash_password_with("pw", 8, 1, 1).unwrap();
    let config = |level| {
        format!(
            "version = 1\n[[users]]\nname = \"race\"\npassword = {password:?}\n[users.datasets]\nwiki = \"{level}\"\n"
        )
    };
    std::fs::write(&path, config("write")).unwrap();
    let (auth, _) = Auth::open(&path, directory.path()).unwrap();
    let auth = Arc::new(auth);
    let hold = auth.hold_verifications();
    let old_auth = auth.clone();
    let old = tokio::spawn(async move {
        let policy = old_auth.policy();
        old_auth
            .password(&policy, "race", "pw", None, None, None)
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while auth.argon_load().1 == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("old verification must be queued before reload");
    std::fs::write(&path, config("read")).unwrap();
    auth.reload().unwrap();
    drop(hold);
    let old_principal = old.await.unwrap().unwrap();
    assert_eq!(
        old_principal.level("wiki"),
        Some(Level::Write),
        "fixture must finish its old-generation verification after reload"
    );
    let policy = auth.policy();
    let current = auth
        .password(&policy, "race", "pw", None, None, None)
        .await
        .unwrap();
    assert_eq!(
        current.level("wiki"),
        Some(Level::Read),
        "old Basic completion must not repopulate current-generation grants"
    );
}
