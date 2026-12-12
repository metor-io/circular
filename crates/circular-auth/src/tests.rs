use std::time::{Duration, SystemTime};

use biscuit_auth::{Biscuit, BlockBuilder, KeyPair};
use circular_types::{Role, SessionId, UserId, WorkspaceId};

use crate::*;

const SES: &str = "ses_01JF8ZQK3V7W9X2Y4Z6A8B0C1D";
const WS_A: &str = "ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D";
const WS_B: &str = "ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1E";

fn claims() -> SessionClaims {
    SessionClaims {
        session: SessionId::parse(SES).unwrap(),
        user: UserId::from("U_kgDOme".to_owned()),
    }
}

fn ws(s: &str) -> WorkspaceId {
    WorkspaceId::parse(s).unwrap()
}

#[test]
fn mint_verify_roundtrip() {
    let key = SessionKey::generate();
    let token = key.mint(&claims(), SystemTime::now()).unwrap();
    assert_eq!(key.verify(&token).unwrap().claims, claims());
}

/// Browsers send the token without `=` padding, which a WebSocket subprotocol can't hold.
#[test]
fn unpadded_tokens_verify() {
    let key = SessionKey::generate();
    // Claims of different lengths, so some tokens are padded.
    let mut padded = false;
    for n in 0..3 {
        let c = SessionClaims {
            user: format!("U_{}", "x".repeat(n)).into(),
            ..claims()
        };
        let token = key.mint(&c, SystemTime::now()).unwrap();
        padded |= token.ends_with('=');
        assert_eq!(key.verify(token.trim_end_matches('=')).unwrap().claims, c);
    }
    assert!(padded);
}

#[test]
fn foreign_tampered_and_malformed_tokens_are_unauthenticated() {
    let key = SessionKey::generate();
    let other = SessionKey::generate()
        .mint(&claims(), SystemTime::now())
        .unwrap();
    assert!(matches!(
        key.verify(&other),
        Err(AuthError::Unauthenticated(_))
    ));
    let mut token = key.mint(&claims(), SystemTime::now()).unwrap().into_bytes();
    let mid = token.len() / 2;
    token[mid] = if token[mid] == b'A' { b'B' } else { b'A' };
    let token = String::from_utf8(token).unwrap();
    assert!(matches!(
        key.verify(&token),
        Err(AuthError::Unauthenticated(_))
    ));
    assert!(matches!(
        key.verify("not a token"),
        Err(AuthError::Unauthenticated(_))
    ));
    // A token signed by the key but without the claims.
    let bare = Biscuit::builder()
        .fact("role(\"admin\")")
        .unwrap()
        .build(&key.0)
        .unwrap()
        .to_base64()
        .unwrap();
    assert!(matches!(
        key.verify(&bare),
        Err(AuthError::Unauthenticated(_))
    ));
}

fn check(
    op: Operation,
    resource: Resource,
    workspace: Option<&str>,
    roles: &[(&str, Role)],
    admin: bool,
) -> bool {
    let key = SessionKey::generate();
    let token = key
        .verify(&key.mint(&claims(), SystemTime::now()).unwrap())
        .unwrap();
    let roles: Vec<(WorkspaceId, Role)> = roles.iter().map(|(w, r)| (ws(w), *r)).collect();
    let workspace = workspace.map(ws);
    let facts = RequestFacts {
        op,
        resource,
        workspace: workspace.as_ref(),
        roles: &roles,
        server_admin: admin,
        now: SystemTime::now(),
    };
    match token.authorize(&facts) {
        Ok(()) => true,
        Err(AuthError::Forbidden { .. }) => false,
        Err(e) => panic!("unexpected {e}"),
    }
}

#[test]
fn policy_table() {
    use Operation::*;
    let member = [(WS_A, Role::Member)];
    let admin = [(WS_A, Role::Admin)];
    for op in [Read, Watch, Write, SystemWrite] {
        assert!(
            check(op, Resource::Workspace, Some(WS_A), &member, false),
            "{op:?}"
        );
        assert!(
            check(op, Resource::Workspace, Some(WS_A), &admin, false),
            "{op:?}"
        );
        // Membership elsewhere grants nothing here.
        assert!(
            !check(op, Resource::Workspace, Some(WS_B), &member, false),
            "{op:?}"
        );
        assert!(
            !check(op, Resource::Workspace, Some(WS_A), &[], false),
            "{op:?}"
        );
    }
    assert!(!check(
        Configure,
        Resource::Workspace,
        Some(WS_A),
        &member,
        false
    ));
    assert!(check(
        Configure,
        Resource::Workspace,
        Some(WS_A),
        &admin,
        false
    ));
    // Server work is server admins' alone (D78), who also act as every workspace's admin.
    assert!(!check(Configure, Resource::Server, None, &admin, false));
    assert!(check(Configure, Resource::Server, None, &[], true));
    assert!(check(Configure, Resource::Workspace, Some(WS_B), &[], true));
    // Anyone signed in manages their own sessions.
    assert!(check(Configure, Resource::OwnSelf, None, &[], false));
}

#[test]
fn appended_block_restricts() {
    let key = SessionKey::generate();
    let token = key.mint(&claims(), SystemTime::now()).unwrap();
    let read_only = Biscuit::from_base64(&token, key.public())
        .unwrap()
        .append(
            BlockBuilder::new()
                .code("check if operation(\"read\");")
                .unwrap(),
        )
        .unwrap()
        .to_base64()
        .unwrap();
    let t = key.verify(&read_only).unwrap();
    let roles = [(ws(WS_A), Role::Admin)];
    let w = ws(WS_A);
    let facts = |op| RequestFacts {
        op,
        resource: Resource::Workspace,
        workspace: Some(&w),
        roles: &roles,
        server_admin: false,
        now: SystemTime::now(),
    };
    t.authorize(&facts(Operation::Read)).unwrap();
    assert!(matches!(
        t.authorize(&facts(Operation::Write)),
        Err(AuthError::Forbidden { .. })
    ));
    // A block can't widen: a role fact in it is ignored by the policy.
    let widened = Biscuit::from_base64(&token, key.public())
        .unwrap()
        .append(BlockBuilder::new().fact("server_admin(true)").unwrap())
        .unwrap()
        .to_base64()
        .unwrap();
    let t = key.verify(&widened).unwrap();
    let none: [(WorkspaceId, Role); 0] = [];
    let f = RequestFacts {
        op: Operation::Configure,
        resource: Resource::Server,
        workspace: None,
        roles: &none,
        server_admin: false,
        now: SystemTime::now(),
    };
    assert!(matches!(t.authorize(&f), Err(AuthError::Forbidden { .. })));
}

#[test]
fn backstop_expiry() {
    let key = SessionKey::generate();
    let minted = SystemTime::now() - BACKSTOP - Duration::from_secs(60);
    let t = key.verify(&key.mint(&claims(), minted).unwrap()).unwrap();
    let f = RequestFacts {
        op: Operation::Read,
        resource: Resource::OwnSelf,
        workspace: None,
        roles: &[],
        server_admin: false,
        now: SystemTime::now(),
    };
    assert!(matches!(t.authorize(&f), Err(AuthError::TokenExpired)));
}

#[test]
fn sealing() {
    let key = DataKey::generate();
    let sealed = key.seal("ghu_secret", "tok_1").unwrap();
    assert!(sealed.as_str().starts_with("k1:"));
    assert!(!sealed.as_str().contains("ghu_secret"));
    assert_eq!(key.open(&sealed, "tok_1").unwrap(), "ghu_secret");
    // Fresh nonce each time.
    assert_ne!(key.seal("ghu_secret", "tok_1").unwrap(), sealed);
    // Wrong object, wrong key, flipped bit, unknown key id.
    assert!(key.open(&sealed, "tok_2").is_err());
    assert!(DataKey::generate().open(&sealed, "tok_1").is_err());
    let mut s = sealed.as_str().to_owned().into_bytes();
    let last = s.len() - 2;
    s[last] = if s[last] == b'A' { b'B' } else { b'A' };
    assert!(
        key.open(
            &circular_types::Sealed::new(String::from_utf8(s).unwrap()),
            "tok_1"
        )
        .is_err()
    );
    let k2 = sealed.as_str().replacen("k1:", "k2:", 1);
    assert!(key.open(&circular_types::Sealed::new(k2), "tok_1").is_err());
    assert_eq!(format!("{sealed:?}"), "Sealed(***)");
}

#[test]
fn pkce() {
    // RFC 7636 appendix B.
    let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    assert_eq!(
        Pkce::challenge_of(v),
        "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
    );
    let p = Pkce::default();
    assert_eq!(p.verifier.len(), 43);
    assert!(Pkce::verify(&p.verifier, &p.challenge()));
    assert!(!Pkce::verify("other", &p.challenge()));
    assert_ne!(random_token(), random_token());
}

#[test]
fn key_files() {
    let dir = tempfile::tempdir().unwrap();
    let (session, data) = init(dir.path(), false).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [&session, &data] {
            assert_eq!(
                std::fs::metadata(p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    let sk = SessionKey::load(&session).unwrap();
    let dk = DataKey::load(&data).unwrap();
    // Loaded keys work with each other's output.
    let t = sk.mint(&claims(), SystemTime::now()).unwrap();
    SessionKey::load(&session).unwrap().verify(&t).unwrap();
    let s = dk.seal("x", "a").unwrap();
    assert_eq!(DataKey::load(&data).unwrap().open(&s, "a").unwrap(), "x");
    assert!(matches!(
        init(dir.path(), false),
        Err(AuthError::KeyExists(_))
    ));
    init(dir.path(), true).unwrap();
    assert!(SessionKey::load(&session).unwrap().verify(&t).is_err());
    // Hex keys load too.
    let hex = dir.path().join("hex.key");
    std::fs::write(&hex, KeyPair::new().private().to_bytes_hex()).unwrap();
    SessionKey::load(&hex).unwrap();
    std::fs::write(&hex, "nope").unwrap();
    assert!(matches!(
        SessionKey::load(&hex),
        Err(AuthError::KeyFileInvalid { .. })
    ));
    assert!(matches!(
        DataKey::load(&hex),
        Err(AuthError::KeyFileInvalid { .. })
    ));
}
