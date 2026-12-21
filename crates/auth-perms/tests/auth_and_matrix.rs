use auth_perms::totp;
use auth_perms::{
    AuthConfig, AuthError, AuthPermsService, PresetPermission, INVITE_TTL_SECS,
    PERM_ACCOUNTS_INVITE, PERM_LOGS_CONVERSATIONS, PERM_PERMISSIONS_GRANT,
};
use core_types::Scope;
use std::sync::Arc;
use storage::{AuditQuery, SecretCipher, SqliteStorage, StoragePort};

fn test_config(fast: bool) -> AuthConfig {
    AuthConfig {
        fast_hash_for_tests: fast,
        ..AuthConfig::default()
    }
}

async fn setup(fast: bool) -> (Arc<SqliteStorage>, AuthPermsService) {
    let storage = Arc::new(SqliteStorage::in_memory().await.unwrap());
    let cipher = SecretCipher::generate_ephemeral();
    let svc = AuthPermsService::new(storage.clone(), cipher, test_config(fast));
    (storage, svc)
}

#[tokio::test]
async fn owner_bootstrap_production_argon2id_and_mandatory_totp() {
    let (_storage, svc) = setup(false).await;
    let owner = svc
        .bootstrap_owner("foggy", "strong-owner-pass-123")
        .await
        .unwrap();
    assert!(owner.is_owner);
    assert!(matches!(
        svc.bootstrap_owner("second", "another-pass-123").await,
        Err(AuthError::OwnerAlreadyExists)
    ));

    // Before TOTP enrollment, owner login yields a restricted session.
    let initial = svc
        .login(
            "foggy",
            "strong-owner-pass-123",
            None,
            "desktop",
            Some(1000),
        )
        .await
        .unwrap();
    assert!(initial.totp_enrollment_required);
    let auth_ctx = svc
        .authenticate_session(&initial.session_token, Some(1005))
        .await
        .unwrap();
    assert!(!auth_ctx.is_fully_authenticated());

    // Enroll and confirm TOTP.
    let enrollment = svc.enroll_totp(&owner.id).await.unwrap();
    let code = totp::generate_code(&enrollment.secret_base32, 1000).unwrap();
    svc.confirm_totp(&owner.id, &code, Some(1000))
        .await
        .unwrap();

    // Old pre-enrollment session must be revoked.
    assert!(matches!(
        svc.authenticate_session(&initial.session_token, Some(1005))
            .await,
        Err(AuthError::InvalidSession)
    ));

    // Login without TOTP fails.
    assert!(matches!(
        svc.login(
            "foggy",
            "strong-owner-pass-123",
            None,
            "desktop",
            Some(1000)
        )
        .await,
        Err(AuthError::InvalidTotp)
    ));

    // Login with valid TOTP succeeds and is fully authenticated.
    let full = svc
        .login(
            "foggy",
            "strong-owner-pass-123",
            Some(&code),
            "desktop",
            Some(1000),
        )
        .await
        .unwrap();
    assert!(!full.totp_enrollment_required);
    let full_ctx = svc
        .authenticate_session(&full.session_token, Some(1005))
        .await
        .unwrap();
    assert!(full_ctx.is_fully_authenticated());
}

#[tokio::test]
async fn login_lockout_and_session_logout_all() {
    let (storage, svc) = setup(true).await;
    let owner = svc
        .bootstrap_owner("owner", "valid-pass-123")
        .await
        .unwrap();

    let t0 = 10_000;
    for attempt in 1..5 {
        let err = svc
            .login("owner", "wrong-pass", None, "cli", Some(t0 + attempt))
            .await;
        assert!(matches!(err, Err(AuthError::InvalidCredentials)));
    }
    let locked = svc
        .login("owner", "wrong-pass", None, "cli", Some(t0 + 5))
        .await;
    assert!(matches!(locked, Err(AuthError::AccountLocked(_))));

    // Correct password still blocked during lockout window.
    assert!(matches!(
        svc.login("owner", "valid-pass-123", None, "cli", Some(t0 + 60))
            .await,
        Err(AuthError::AccountLocked(_))
    ));

    // After lockout window expires, login succeeds across two devices.
    let s1 = svc
        .login("owner", "valid-pass-123", None, "laptop", Some(t0 + 906))
        .await
        .unwrap();
    let s2 = svc
        .login("owner", "valid-pass-123", None, "phone", Some(t0 + 907))
        .await
        .unwrap();
    assert_eq!(svc.list_sessions(&owner.id).await.unwrap().len(), 2);

    // Log out everywhere revokes both sessions.
    let revoked = svc.logout_all(&owner.id).await.unwrap();
    assert_eq!(revoked, 2);
    assert!(svc
        .authenticate_session(&s1.session_token, Some(t0 + 910))
        .await
        .is_err());
    assert!(svc
        .authenticate_session(&s2.session_token, Some(t0 + 910))
        .await
        .is_err());

    let audit = storage
        .list_audit_events(&AuditQuery {
            action: Some("auth.login.lockout".to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(audit.len(), 1);
}

#[tokio::test]
async fn invites_are_single_use_hashed_and_expire_after_48h() {
    let (storage, svc) = setup(true).await;
    let owner = svc
        .bootstrap_owner("owner", "valid-pass-123")
        .await
        .unwrap();

    let t0 = 1_000_000;
    let invite = svc
        .create_invite(
            &owner.id,
            vec![PresetPermission {
                permission: "bot.view".to_owned(),
                scope: Scope::Global,
            }],
            Some(t0),
        )
        .await
        .unwrap();
    assert_eq!(invite.expires_at_unix, t0 + INVITE_TTL_SECS);

    // Raw token must NOT be persisted in the database.
    assert!(storage
        .get_invite_by_token_hash(&invite.token)
        .await
        .unwrap()
        .is_none());

    // Expired invite is rejected.
    let expired_invite = svc
        .create_invite(&owner.id, vec![], Some(t0))
        .await
        .unwrap();
    assert!(matches!(
        svc.accept_invite(
            &expired_invite.token,
            "late-user",
            "password-123",
            Some(t0 + INVITE_TTL_SECS + 1),
        )
        .await,
        Err(AuthError::InvalidInvite)
    ));

    // Valid invite works once and applies preset permissions.
    let alice = svc
        .accept_invite(&invite.token, "alice", "alice-pass-123", Some(t0 + 100))
        .await
        .unwrap();
    assert!(svc
        .check_permission(&alice.id, "bot.view", &Scope::Bot("b1".to_owned()))
        .await
        .unwrap());

    // Reusing the same invite token fails.
    assert!(matches!(
        svc.accept_invite(&invite.token, "bob", "bob-pass-123", Some(t0 + 200))
            .await,
        Err(AuthError::InvalidInvite)
    ));
}

#[tokio::test]
async fn password_reset_link_is_single_use_and_revokes_sessions() {
    let (_storage, svc) = setup(true).await;
    let owner = svc
        .bootstrap_owner("owner", "valid-pass-123")
        .await
        .unwrap();
    let inv = svc
        .create_invite(&owner.id, vec![], Some(100))
        .await
        .unwrap();
    let user = svc
        .accept_invite(&inv.token, "member", "old-pass-123", Some(105))
        .await
        .unwrap();

    let sess = svc
        .login("member", "old-pass-123", None, "browser", Some(110))
        .await
        .unwrap();

    let reset = svc
        .create_password_reset(&owner.id, &user.id, Some(200))
        .await
        .unwrap();
    svc.accept_password_reset(&reset.token, "new-pass-456", Some(250))
        .await
        .unwrap();

    // Reuse fails, old session revoked, old password rejected, new password accepted.
    assert!(matches!(
        svc.accept_password_reset(&reset.token, "third-pass-789", Some(260))
            .await,
        Err(AuthError::InvalidPasswordReset)
    ));
    assert!(svc
        .authenticate_session(&sess.session_token, Some(260))
        .await
        .is_err());
    assert!(svc
        .login("member", "old-pass-123", None, "browser", Some(270))
        .await
        .is_err());
    assert!(svc
        .login("member", "new-pass-456", None, "browser", Some(270))
        .await
        .is_ok());
}

#[tokio::test]
async fn permission_matrix_delegation_copy_non_cascading_revoke_and_owner_protection() {
    let (_storage, svc) = setup(true).await;
    let owner = svc
        .bootstrap_owner("owner", "owner-pass-123")
        .await
        .unwrap();

    let mk_user = |name: &'static str| {
        let svc = svc.clone();
        let owner_id = owner.id.clone();
        async move {
            let inv = svc.create_invite(&owner_id, vec![], None).await.unwrap();
            svc.accept_invite(&inv.token, name, "user-pass-123", None)
                .await
                .unwrap()
        }
    };

    let unpriv = mk_user("unpriv").await;
    let grantor = mk_user("grantor").await;
    let bob = mk_user("bob").await;
    let charlie = mk_user("charlie").await;

    // Owner gives `grantor`:
    //   - permissions.grant globally (allowed only by owner)
    //   - bot.view globally
    //   - persona.edit on server s1 only
    let grantor_perm_grant = svc
        .grant_permission(
            &owner.id,
            &grantor.id,
            PERM_PERMISSIONS_GRANT,
            Scope::Global,
        )
        .await
        .unwrap();
    svc.grant_permission(&owner.id, &grantor.id, "bot.view", Scope::Global)
        .await
        .unwrap();
    svc.grant_permission(
        &owner.id,
        &grantor.id,
        "persona.edit",
        Scope::Server("s1".to_owned()),
    )
    .await
    .unwrap();

    // Check matrix table: (actor, permission, scope, expected_allow)
    let matrix: Vec<(&str, &str, Scope, bool)> = vec![
        // Owner can do anything in any scope.
        (&owner.id, "bot.view", Scope::Global, true),
        (
            &owner.id,
            PERM_LOGS_CONVERSATIONS,
            Scope::Server("s9".to_owned()),
            true,
        ),
        (&owner.id, PERM_PERMISSIONS_GRANT, Scope::Global, true),
        (&owner.id, "secrets.manage", Scope::Global, true),
        // Unprivileged is denied by default everywhere.
        (&unpriv.id, "bot.view", Scope::Global, false),
        (&unpriv.id, "bot.view", Scope::Bot("b1".to_owned()), false),
        (&unpriv.id, PERM_LOGS_CONVERSATIONS, Scope::Global, false),
        (&unpriv.id, PERM_ACCOUNTS_INVITE, Scope::Global, false),
        // Grantor has global bot.view and s1-scoped persona.edit only.
        (&grantor.id, "bot.view", Scope::Global, true),
        (&grantor.id, "bot.view", Scope::Bot("b2".to_owned()), true),
        (
            &grantor.id,
            "persona.edit",
            Scope::Server("s1".to_owned()),
            true,
        ),
        (
            &grantor.id,
            "persona.edit",
            Scope::Server("s2".to_owned()),
            false,
        ),
        (&grantor.id, "persona.edit", Scope::Global, false),
        (&grantor.id, "bot.control", Scope::Global, false),
        (&grantor.id, PERM_LOGS_CONVERSATIONS, Scope::Global, false),
    ];

    for (actor, perm, scope, expected) in matrix {
        let actual = svc.check_permission(actor, perm, &scope).await.unwrap();
        assert_eq!(
            actual, expected,
            "matrix mismatch: actor={actor}, perm={perm}, scope={scope:?}"
        );
    }

    // Delegation rules:
    // Allowed: grantor grants bot.view on bot b1 and persona.edit on s1.
    svc.grant_permission(
        &grantor.id,
        &bob.id,
        "bot.view",
        Scope::Bot("b1".to_owned()),
    )
    .await
    .unwrap();
    svc.grant_permission(
        &grantor.id,
        &bob.id,
        "persona.edit",
        Scope::Server("s1".to_owned()),
    )
    .await
    .unwrap();

    // Denied: grantor tries to grant out-of-scope, unheld, or owner-only permissions.
    assert!(matches!(
        svc.grant_permission(
            &grantor.id,
            &bob.id,
            "persona.edit",
            Scope::Server("s2".to_owned())
        )
        .await,
        Err(AuthError::PermissionDenied(_))
    ));
    assert!(matches!(
        svc.grant_permission(&grantor.id, &bob.id, "bot.control", Scope::Global)
            .await,
        Err(AuthError::PermissionDenied(_))
    ));
    assert!(matches!(
        svc.grant_permission(&grantor.id, &bob.id, PERM_PERMISSIONS_GRANT, Scope::Global)
            .await,
        Err(AuthError::PermissionDenied(_))
    ));
    assert!(matches!(
        svc.grant_permission(&grantor.id, &bob.id, PERM_LOGS_CONVERSATIONS, Scope::Global)
            .await,
        Err(AuthError::PermissionDenied(_))
    ));

    // Copy permissions from bob to charlie via owner.
    let copy_res = svc
        .copy_permissions(&owner.id, &bob.id, &charlie.id)
        .await
        .unwrap();
    assert_eq!(copy_res.copied.len(), 2);
    assert!(svc
        .check_permission(&charlie.id, "bot.view", &Scope::Bot("b1".to_owned()))
        .await
        .unwrap());

    // Revoking grantor's `permissions.grant` returns what grantor issued, does NOT auto-cascade!
    let revoke_res = svc
        .revoke_permission(&owner.id, &grantor_perm_grant.id)
        .await
        .unwrap();
    assert_eq!(revoke_res.delegated_by_subject.len(), 2);
    // Bob still has bot.view because revocation does not cascade automatically.
    assert!(svc
        .check_permission(&bob.id, "bot.view", &Scope::Bot("b1".to_owned()))
        .await
        .unwrap());

    // Explicit one-click revoke-all removes everything grantor issued.
    let bulk_count = svc
        .revoke_all_granted_by(&owner.id, &grantor.id)
        .await
        .unwrap();
    assert_eq!(bulk_count, 2);
    assert!(!svc
        .check_permission(&bob.id, "bot.view", &Scope::Bot("b1".to_owned()))
        .await
        .unwrap());

    // Owner cannot be demoted or deleted (invariant I-9).
    assert!(matches!(
        svc.demote_account(&owner.id, &owner.id).await,
        Err(AuthError::OwnerProtected)
    ));
    assert!(matches!(
        svc.delete_account(&owner.id, &owner.id).await,
        Err(AuthError::OwnerProtected)
    ));
}
