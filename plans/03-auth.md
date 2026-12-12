# Plan 03: Auth

Builds on [`00-overview.md`](00-overview.md), which wins on conflict, and on plans 01 and 02. This
plan applies D3, D28, D29, D32, D41, D42 and D73–D79.

It delivers:
- **`circular-auth`** (new crate, D50): the server key, session biscuits and their policy, and
  sealing for stored GitHub tokens.
- **`circular-github` additions:** the user OAuth flow (authorize URL, code exchange, refresh),
  `GET /user`, team membership queries, and webhook signals for teams.
- **`circular-server/src/auth`:** sign-in (web and loopback), sessions, user tokens with refresh,
  team-driven membership, server admins, and `authenticate` and `authorize` for plan 04 to call.
- **Changes to `circular-types`:** specs for `Session` and `UserToken`, `Member` sources,
  workspace teams, and 2xxx error codes.

HTTP routes belong to plan 04. This plan exposes the functions the routes call, as plan 02 did
with `receive`.

## 1. Overview

```text
 browser / app                     Circular server                          GitHub
 ─────────────                     ───────────────                          ──────
 GET /auth/github/login ─────────▶ begin: state + PKCE, signin_attempts
   ?return_to=…&challenge=…        302 ─────────────────────────────────▶  /login/oauth/authorize
                                                                            user approves
 GET /auth/github/callback ◀─────────────────────────────────────────────  302 ?code&state
                                   finish: exchange code (PKCE) ─────────▶  /login/oauth/access_token
                                           GET /user ────────────────────▶  api
                                           check teams (installation) ───▶  api
                                           Session + UserToken objects
                                   302 return_to?code=<one-time>
 POST /auth/exchange {code, verifier} ▶ biscuit
```

- **One flow for web and native.** The callback never puts the biscuit in a URL. It redirects
  to `return_to` with a one-time code (60 s, single use). The client exchanges that code and its
  own PKCE verifier for the biscuit (gap-fill 1).
  - The web GUI's `return_to` is a path on the server. It keeps the biscuit in `localStorage`, as
    metor-ci does (its D109).
  - Native apps and the CLI use `http://127.0.0.1:<port>/…` (D42).
- **Sign-in needs a reason to exist.** Anyone who isn't a server admin, a member of a workspace
  team, or invited is refused, and nothing is stored for them (gap-fill 2).

## 2. Configuration

```toml
[server.auth]
public_url = "https://circular.example.com"     # callback is {public_url}/auth/github/callback
client_id = "Iv23liABC…"                         # the GitHub App's client id
client_secret_path = "/etc/circular/github-client-secret"
oauth_url = "https://github.com"                 # tests point this at the fake
session_key_path = "/etc/circular/session.key"   # Ed25519 PEM, D73
data_key_path = "/etc/circular/data.key"         # 32 random bytes, AES-256-GCM, D41
admins = ["sphw"]                                # GitHub logins, D78
session_ttl_days = 30                            # sliding, D77
```

`circular auth init <dir>` writes `session.key` (mode 0600) and `data.key` (mode 0600). It
refuses to overwrite either unless given `--force`. The key loaders and writers are copied from
`metor-ci-auth/src/keys.rs`. The CLI subcommand lands in plan 12; this plan provides the library
function.

The GitHub App's settings must include:
- the callback URL
- **Expire user authorization tokens**, which is on by default
- organization **Members: read** permission (D75)
- `membership`, `team` and `organization` events

## 3. `circular-auth`

Copied and adapted from `metor-ci-auth` (D32). The delegation, job attenuation and root minting
code is dropped (D73).

### 3.1 Keys

`SessionKey::load(path)` and `SessionKey::generate()` wrap `biscuit_auth::KeyPair`. They read and
write PEM or hex like metor-ci's `keys.rs`. Rotating the key ends every session; that is
documented, not automated.

### 3.2 Session biscuits

```text
session("ses_01J…");
user("U_kgDO…");                       // GitHub node id
check if time($t), $t <= <created + 365 days>;
```

- **Validity comes from the session object**, not from the token. The time check is only a
  backstop for a leaked token whose session row survived (gap-fill 3).
- **Rights are not in the token** (D76). The server supplies them as authorizer facts, and the
  policy decides:

```text
// The server adds:
//   operation($op), resource($r), workspace($ws) when the request names one,
//   role($ws, "admin"|"member") for each of the user's memberships,
//   server_admin() if the user is in [server.auth] admins.
allow if server_admin();
allow if workspace($ws), role($ws, "admin");
allow if workspace($ws), role($ws, "member"), operation($op), ["read", "watch", "write", "system_write"].contains($op);
allow if resource("self");                     // own sessions, own profile, sign-out
deny if true;
```

- **Operations:** `read`, `watch`, `write` (GitHub-backed, using the user's own token), and
  `system_write` (installation-token writes any member may trigger, D28). There is also
  `configure`, which covers Circular-only state: views, charts, status categories and field
  mappings. Members get everything but `configure`, and admins get all of it.
  - **Open question for plan 04:** D28 says roles only gate "workspace settings, status
    categories, field mappings, charts and views". This policy lets members edit their own views
    but gates shared ones. That split is plan 07's call, and the policy table here is the default
    it can change.
- **Errors:**
  - A token appended with a restricting block still works. That's free with biscuits, unused in
    v1 (D79), and keeps the CLI able to attenuate later.
  - `VerifiedToken::verify` fails with `unauthenticated`.
  - `authorize` fails with `forbidden`, or with `token_expired` when the backstop check fails.

### 3.3 Sealing

`DataKey::load(path)` reads 32 bytes. `seal(&self, plaintext) -> Sealed` and
`open(&self, &Sealed) -> Secret` use AES-256-GCM with a random 96-bit nonce. The object's id is
the associated data, so a ciphertext copied onto another user's object fails to open.

`Sealed` serializes as `"k1:" + base64url(nonce ‖ ciphertext)`. The `k1` prefix names the key and
leaves room for rotation; v1 has one key (gap-fill 4). It uses the `aes-gcm` crate.

## 4. GitHub additions (`circular-github`)

- **`OAuthApp { client_id, client_secret, oauth_url }`:**
  - `authorize_url(state, challenge, redirect_uri)` returns
    `{oauth_url}/login/oauth/authorize?client_id&redirect_uri&state&code_challenge&code_challenge_method=S256`.
  - `exchange(code, verifier, redirect_uri) -> UserTokens`.
  - `refresh(refresh_token) -> UserTokens`.

  Both calls POST `{oauth_url}/login/oauth/access_token` with `Accept: application/json`. GitHub
  reports failures as `200 {"error": …}`, which become `GitHubError::OAuth`. `UserTokens` holds
  the access token, `expires_in` (8 h), the refresh token and `refresh_token_expires_in`
  (6 months). Tokens that don't expire, from an App with expiry turned off, are accepted: their
  `expires_in` is absent.
- **`GitHub::viewer(token) -> GhViewer { id, login, name, avatar_url }`:** `GET /user` with a
  user token. The client gains `rest_as_user` and `graphql_as_user` for plan 05. They share the
  retry and rate-limit code, budgeted per user.
- **Teams, with the installation token:**
  - `TeamQuery(org, slug)` returns the team's node id, name and `members(first: 100)`, paged.
  - `TeamMembership` calls `GET /orgs/{org}/teams/{slug}/memberships/{login}` (404 means not a
    member; `state: pending` is not a member).
- **Signals:**
  - `membership.added/removed` gives `Signal::Team(team_node_id)`.
  - `team.*` gives `Signal::Team`. A deleted team leaves the workspace's mapping in place, and the
    team reads as empty.
  - `organization.member_removed` gives `Signal::OrgMember(login)`, which re-checks that user's
    teams.
  - `github_app_authorization.revoked` gives `Signal::AuthorizationRevoked(user_node_id)`.
- **`FakeGitHub` additions:** `/login/oauth/access_token` (code and refresh grants, rotation,
  PKCE check), `/user`, teams and memberships, and builders `add_team`, `add_team_member`,
  `remove_team_member` and `authorize(user) -> code`.

## 5. Model changes (`circular-types`)

```rust
pub struct Session {
    pub user: UserId,
    pub login: String,               // at sign-in, for display
    pub client: ClientKind,          // web | native | cli, from return_to
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,   // last_seen_at + session_ttl_days
}

pub struct UserToken {
    pub user: UserId,                // unique
    pub access: Sealed,
    pub access_expires_at: Option<DateTime<Utc>>,
    pub refresh: Option<Sealed>,
    pub refresh_expires_at: Option<DateTime<Utc>>,
}

pub struct Member {
    pub workspace: WorkspaceId,
    pub user: UserId,
    pub role: Role,                  // derived: the highest of its sources
    pub sources: MemberSources,
}
pub struct MemberSources {
    pub members_team: bool,
    pub admins_team: bool,
    pub invited: Option<Role>,
}

pub struct Workspace { …, pub access: Access }
pub struct Access {
    pub members_team: Option<TeamRef>,
    pub admins_team: Option<TeamRef>,
}
pub struct TeamRef { pub id: TeamId, pub slug: String }
```

- **Signing out deletes the session object.** Revocation does the same. The `delete` event (with
  no payload, since the kind is private) is the audit trail (gap-fill 5).
- **A member is deleted once no source remains.** `Role` derives from the sources, and `Member`
  validates that `role` matches them.
- **`TeamId`** is a new node id, from `node_id!`.
- **The wire golden test** gains `Session`, `UserToken` (with fake sealed strings), `Member` with
  sources, and `Workspace.access`.

`Sealed` lives in `circular-types` as an opaque string newtype whose `Debug` redacts it. Opening
it needs `circular-auth`, which the wasm build never pulls in.

## 6. Server: `circular-server/src/auth`

### 6.1 Tables (migration 3)

```sql
CREATE TABLE signin_attempts (
  state            text PRIMARY KEY,         -- 32 random bytes, base64url
  pkce_verifier    text NOT NULL,            -- ours, toward GitHub
  client_challenge text NOT NULL,            -- the client's, toward /auth/exchange
  return_to        text NOT NULL,
  created_at       timestamptz NOT NULL DEFAULT now());   -- valid 10 minutes
CREATE TABLE signin_codes (
  code_hash        bytea PRIMARY KEY,        -- sha256 of the one-time code
  session          text NOT NULL,
  client_challenge text NOT NULL,
  expires_at       timestamptz NOT NULL);    -- 60 seconds
CREATE UNIQUE INDEX objects_user_token_user ON objects ((payload->>'user')) WHERE type = 'user_token';
CREATE INDEX objects_session_user ON objects ((payload->>'user')) WHERE type = 'session';
CREATE INDEX objects_member_user ON objects ((payload->>'user')) WHERE type = 'member';
```

Expired attempts and codes are deleted by the inbox worker's hourly prune. `sync_targets.kind`
gains `team` and `org_member`.

### 6.2 Sign-in

`Auth::begin(return_to, client_challenge) -> Url`:
- Checks `return_to`: a path on this server, or `http://127.0.0.1|[::1]|localhost:<port>/…`.
  This is metor-ci's `check_return_to`.
- Stores an attempt and returns GitHub's authorize URL.

`Auth::callback(state, code | error) -> Url` (the redirect target):
1. **Take the attempt** with `DELETE … RETURNING`. An unknown or expired state is
   `signin_expired`. It has nowhere safe to redirect, so it's a plain error page.
2. **Exchange the code** with our PKCE verifier, then call `GET /user`.
3. **Resolve access**, all in one `Tx`, with the user object upserted (D71):
   - Server admin if the login is in `admins` (compared case-insensitively).
   - For each workspace with teams, check team membership through the installation token, then
     upsert or delete the `Member` sources.
   - Invites already on file.

   Nothing found is `signin_not_member`, sent back as `return_to?error=CIR-2006&message=…`.
4. **Create the session**, and upsert the `UserToken` (sealed) in the same `Tx`.
5. **Issue a one-time code.** Store its hash with the client challenge and redirect to
   `return_to?code=…`.

`Auth::exchange(code, client_verifier) -> String`:
- Takes the code with `DELETE … RETURNING`.
- Checks `S256(verifier) == client_challenge` and that the code hasn't expired.
- Mints the biscuit.

Any failure is `signin_expired`.

### 6.3 Authenticating requests

`Auth::authenticate(bearer) -> Principal { session, user, login, server_admin }`:
- Verifies the biscuit, then reads the session object. Missing or expired is `session_ended`.
- **Slides the expiry.** Writes `last_seen_at` and `expires_at` at most once an hour. That
  write bumps the private object's version; there is no payload in the event.
- **Caches** verified sessions in memory for 30 s, so a burst of requests reads the row once.
  A sign-out on this server evicts the entry immediately (gap-fill 6).

`Auth::authorize(&Principal, op, resource, workspace: Option<&WorkspaceId>)`:
- Loads the user's members, cached alongside the session for 30 s and invalidated by the watch
  feed in plan 04.
- Runs §3.2's policy.

### 6.4 User tokens

`Auth::user_token(&UserId) -> Secret`, for plan 05's writes:
- Returns the access token while more than 5 minutes remain.
- Otherwise it refreshes under `Tx::lock(NoKeyUpdate)` on the `UserToken`, re-checking expiry
  after taking the lock. GitHub's refresh tokens rotate, and the old one dies on use, so two
  concurrent refreshes would sign the user out (gap-fill 7).
- A failed refresh (revoked, or expired after 6 months unused) deletes the token and is
  `user_token_missing`. The client asks the user to sign in again before writing; reads keep
  working.
- `github_app_authorization.revoked` deletes the user's token **and all their sessions**,
  because GitHub no longer vouches for them (gap-fill 8).

### 6.5 Membership

- **`Auth::set_teams(ws, members_team, admins_team)`** (server admin only):
  - Resolves each slug in the Project's org.
  - Stores the `TeamRef`s and syncs both teams at once.
  - Clearing a team removes that source from every member.
- **Team sync** is a `team` sync target (plan 02's queue, D67):
  - Page the team's members, upsert their `User`s, and diff against the members whose source is
    that team in each workspace that uses it.
  - Members who gained or lost the source are written in one `Tx` per workspace.
- **Hourly:** the incremental pass (plan 02 §6.1) queues a `team` target for every team a
  workspace names.
- **`org_member` target:** re-checks every team for one login (`organization.member_removed`).
- **Invites:**
  - `Auth::invite(ws, login, role)` resolves the login through `GET /users/{login}` with the
    installation token, upserts the user, and sets `sources.invited`.
  - `Auth::uninvite` clears it.
  - Inviting needs the workspace's `admin` role.
- **Server admins** are config, never stored. A login removed from the list loses admin at the
  session's next request, since `Principal::server_admin` is computed when the session is read.

### 6.6 Effects of losing access

Access is checked on every request (D76), so a removed member's next request is `forbidden` for
that workspace. Watch streams (plan 04) must re-authorize when the user's `Member` object
changes; plan 04 owns that. A user with no memberships and no admin status keeps a valid session
but can reach nothing. Their sessions are not deleted, so getting re-added works without a new
sign-in.

## 7. Codes (2xxx)

| Code | Name | HTTP |
|---|---|---|
| CIR-2001 | `unauthenticated` | 401 |
| CIR-2002 | `token_expired` | 401 |
| CIR-2003 | `forbidden` | 403 |
| CIR-2004 | `session_ended` | 401 |
| CIR-2005 | `signin_failed` | 502 |
| CIR-2006 | `signin_not_member` | 403 |
| CIR-2007 | `signin_expired` | 400 |
| CIR-2008 | `return_to_invalid` | 400 |
| CIR-2009 | `user_token_missing` | 401 |
| CIR-2010 | `key_file_invalid` | – |
| CIR-2011 | `key_exists` | – |
| CIR-2012 | `seal_failed` | 500 |
| CIR-4010 | `github_oauth` | 502 |

## 8. Tests

**Unit tests:**
- `circular-auth`:
  - mint and verify round trips
  - a token signed by another key, a tampered token and a malformed token are each
    `unauthenticated`
  - the policy table for every operation, role and server admin
  - an attenuated block restricts the token
  - the time backstop
  - sealing round trips
  - a sealed value with the wrong associated data, a wrong key or a flipped bit fails to open
  - key files keep mode 0600 and `--force` is honoured
- `check_return_to`: metor-ci's cases, plus `[::1]`.
- OAuth error bodies arriving as `200 {"error": …}`.

**DB tests (`db_auth_*`), against `FakeGitHub`:**
- **Web sign-in:** begin, callback and exchange give a biscuit, and `authenticate` returns the
  principal. The `UserToken` is stored sealed; the raw token appears nowhere in `objects` or
  `events`.
- **Loopback:** a `127.0.0.1` return. A wrong verifier fails, and the code is single use.
- **Replay:** a reused state or code, and an expired code.
- **Refused:** a non-member is refused and nothing is stored.
- **Admin bootstrap:** a server admin with no workspace gets in and can create one.
- **Teams:**
  - signing in grants the role the team gives
  - the admins team wins over the members team
  - a `membership.removed` delivery removes the member and their next request is `forbidden`
  - the hourly pass catches a removal whose webhook was dropped
  - an invite survives team removal
- **Refresh:**
  - an expired access token refreshes, and the old refresh token stops working
  - two concurrent `user_token` calls refresh once
  - a failed refresh is `user_token_missing`
- **Revoked authorization:** deletes the token and sessions.
- **Sessions:** the expiry slides with use, and a session past it is `session_ended`. Sign-out
  ends the session at the next request, including through the cache on the same server.

**Live (opt-in, `live_*`):** `TeamQuery` and `TeamMembership` against the test org's team. The
OAuth flow needs a browser and isn't tested live.

## 9. Implementation steps

1. `circular-types`: specs, `Sealed`, `TeamId`, `Access`, codes, wire tests.
2. `circular-auth`: keys, biscuits, policy, sealing, with unit tests.
3. `circular-github`: OAuth, viewer, teams, signals, fake additions.
4. Migration 3, `Auth` with sign-in, exchange and authenticate.
5. User tokens and refresh, revocation.
6. Membership: `set_teams`, team targets, invites, hourly checks.
7. DB tests, then the live team test.

## 10. Acceptance criteria

- `just check`, `just test` and `nix flake check` pass with no network access.
- A raw GitHub token never appears in a log line, `Debug` output, an event or a field event.

## Gap-fills (flag any you disagree with)

1. **One-time code plus client PKCE for every client**, web included. The biscuit never appears
   in a URL. This differs from metor-ci's fragment token (its D109).
2. **Sign-in is refused** without admin status, team membership or an invite, and nothing is
   stored for the person refused.
3. **A 365-day backstop expiry** inside the biscuit. Liveness comes from the sliding session
   object.
4. **AES-256-GCM with the object id as associated data**, and a `k1:` key-id prefix for later
   rotation.
5. **Sign-out deletes the session object.** The delete event is the audit trail.
6. **A 30 s in-memory cache** of sessions and members per server. Another server process sees a
   revocation within 30 s; the same server sees it at once.
7. **Refresh under a row lock**, because GitHub's refresh tokens rotate.
8. **Revoking the App's authorization on GitHub ends all of that user's sessions.**
9. **Server admins act as admins of every workspace.** They configure the server and hold its
   keys anyway.
10. **Only members get `write` and `system_write`.** Admin-only `configure` covers Circular-only
    state (D28). Plan 07 may move personal views to members.
11. **A deleted team reads as empty.** Its members lose that source, and the mapping stays until
    an admin changes it.

## Implementation notes

1. **`Session.signed_in_at`**, not `created_at`. A spec's fields are flattened into the object
   envelope, which already has `created_at`.
2. **`ClientKind` has two values, `web` and `native`.** `return_to` can't tell the native app
   from the CLI, since both use a loopback address.
3. **Code CIR-2013 `mint_failed` (500)** was added for biscuit build errors. Codes 2001–2012 and
   4010 are as §7 lists them.
4. **Teams are fetched by node id.** `TeamQuery` takes the team's node id and pages its members,
   so a renamed team is still found and its stored slug gets refreshed. `TeamBySlugQuery`
   resolves slugs for `set_teams`. `GitHub::team_member` (REST membership) checks one login at
   sign-in, and `GitHub::user` resolves a login for invites. `GhViewer` is the REST user shape.
5. **The `org_member` and revocation targets.**
   - `organization.member_removed` (`Signal::OrgMember`, carrying the user's node id) queues
     `team` targets for every team named by a workspace on that installation. There is no
     `org_member` target kind; re-paging the few teams is simpler than a per-login re-check.
   - Revocation is a new target kind, `revoked`, keyed by user. It deletes the user's token and
     sessions through `Tx`.
   - `github_app_authorization` deliveries carry no installation, so they are accepted without
     one.
   - Migration 3 widens `sync_targets.kind` with `team` and `revoked`.
6. **One membership per user and workspace** is enforced by plan 01's unique `objects_member`
   index. `objects_member_user` stays a plain index on the user, as §6.1 has it. Member writes
   also take a per-workspace advisory lock (`members::lock_members`), so sign-in and team sync
   can't race on one user's sources.
7. **A refused sign-in rolls back the whole transaction.** That includes any team-source changes
   the sign-in checks made; the next team sync applies those instead.
8. **Pruning.** The inbox worker's hourly prune also deletes expired attempts, expired codes and
   expired sessions (`auth::prune`).
9. **The members cache isn't invalidated yet.** Changes to a member are seen when the 30 s cache
   expires; plan 04's watch feed will invalidate it sooner. Tests call `Auth::clear_cache`.
   `Auth::sessions(user)` lists live sessions for a future sessions page.
10. **Server admin** is computed from the session's login at sign-in.
11. **Rate limits.** `rest_as_user`, `graphql_as_user` and `viewer` share the client's retry
    code. Rate budgets are keyed by actor: the App, an installation, or a hash of the user
    token.
12. **`FakeGitHub` additions:**
    - OAuth token endpoint: code grant with S256 check, refresh grant with rotation, errors
      returned as `200 {"error"}`.
    - REST: `/user`, `/users/{login}`, and team memberships.
    - GraphQL: `Team` and `TeamBySlug`.
    - Builders: `add_team`, `add_team_member`, `remove_team_member`, `delete_team`,
      `authorize(user, url)`, `set_token_lifetime`, `revoke` and `token_is_live`.
    - Call counters: `oauth:code` and `oauth:refresh`.
13. **The live team test** (`live_team`) also needs `CIRCULAR_LIVE_TEAM=org/slug`.
14. **biscuit-auth's `datalog-macro` default feature** pulls in `proc-macro-error2`, which causes
    a future-incompatibility warning. 6.0.0 doesn't build without that feature, so the warning
    stays, as it does in metor-ci.
