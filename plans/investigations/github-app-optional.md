# Investigation: making the GitHub App optional

Status: research for a decision, 2026-12-12. D112 settled it as a server-wide token mode for
testing, polled, with sign-in through a plain OAuth App; §11 records what was built. It touches
D3, D28, D41, D46, D65, D67, D68, D70, D74, D75 and plan 02 gap-fill 6.

## Summary

Circular can run without a GitHub App, using a token that belongs to a person. This needs three
substitutions:

1. **Sync and system writes** use a server token: a fine-grained PAT, a classic PAT, or an
   admin's OAuth token.
2. **Change detection** uses an organization webhook that Circular creates with that token, with
   polling as a fallback.
3. **Sign-in** uses a registered **OAuth App**.

Every API sync reads has a PAT equivalent. Fine-grained PATs list organization permissions for
Projects, Members, Webhooks and Issue Fields.

Org webhooks receive `projects_v2_item`, `issues`, `sub_issues`, `issue_dependencies`,
`membership` and `team`, so a token-mode server can keep webhook latency.

What is lost:

- **One bot identity.** System writes show the token holder's name.
- **A per-installation rate limit.** Up to 12,500 points an hour becomes one user's 5,000,
  shared with everything else that user does.
- **Short-lived, narrowly scoped tokens.**
- **Revocation webhooks.**

What is not avoided is registering something with GitHub. Browser sign-in for non-admins needs
an OAuth client, either an OAuth App or a GitHub App. New organizations have OAuth App access
restrictions on by default, so an org owner still has to approve that OAuth App. The friction
moves from installing an App to approving an OAuth App and minting a PAT.

A token mode would also reopen user-owned Projects (D65), but only with classic tokens and only
by polling.

## Current App dependency map

The installation is threaded through the code as `installation: u64`, about 135 references in
`circular-server`. `Workspace.installation_id` holds it; plan 02 gap-fill 6 made it required.
`sync_targets.installation` (NOT NULL) and `webhook_deliveries.installation` also carry it.
`circular-github` already has a user-token path: `graphql_as_user`, `rest_as_user` and
`Writer::User`. A server token can reuse that path.

| # | Use | Where | Needs | Could a user token or PAT stand in? | What breaks or degrades |
|---|---|---|---|---|---|
| 1 | App JWT | `circular-github/src/auth.rs` `AppCredentials::jwt` | `app_id`, private key PEM | Not needed in token mode. It exists only to mint installation tokens and look up installations. | Nothing. It goes away. |
| 2 | Installation tokens (1 h, cached) | `client.rs` `installation_token`, `TokenCache` | JWT, installation id | Yes. One long-lived server token replaces them. | Token lifetime goes from 1 h to days or forever. Scope is the person's, not the App's. |
| 3 | `installation_for_org` | `client.rs:289`, `sync/setup.rs` `find_project` | JWT, `GET /orgs/{org}/installation` | Replaced by "can this token read `organization.projectV2(number)`?" | `AppNotInstalled` becomes "token can't see the Project". |
| 4 | Sync reads (Project definition, items, issues, comments, connection pages, repos, refs) | `sync/write.rs`, `sync/reconcile.rs`, `sync/setup.rs` | Installation with Issues R, Metadata R, org Projects R, org Issue Fields R | Yes; see §2. | Budget (§6). Classic scopes are broad. |
| 5 | Repo picker | `http/lookup.rs` `GET /installation/repositories` | Installation | Use `GET /orgs/{org}/repos`, or `GET /user/repos` with a classic token. | Offers every repo the token can see, not the installed set. |
| 6 | System writes: status sync, reassertion, auto-add, add-on-create, field creation | `sync/status.rs`, `sync/edit.rs:609`, `sync/fields.rs` via `Writer::Installation` | Issues RW, org Projects RW | Yes, as `Writer::User(server token)`. | The actor on GitHub is the token holder (§4). |
| 7 | User-authored writes | `sync/edit.rs`, bulk jobs, `Writer::User` | The user's App user-to-server token | Unchanged in shape, but the token must come from an OAuth App (§1). An App user token reaches only orgs where the App is installed. | Users' tokens carry classic scopes (`repo`, `project`), so each one is far broader. |
| 8 | Sign-in (OAuth with PKCE, refresh) | `circular-github/src/oauth.rs`, `auth/signin.rs`, `auth/token.rs` | App client id and secret; expiring tokens with refresh | An OAuth App uses the same endpoints. Its tokens don't expire; the code already accepts that. `authorize_url` would need a `scope` parameter. | No refresh tokens. No `github_app_authorization.revoked`. Org approval is needed (§1). |
| 9 | Team checks at sign-in and invites | `auth/signin.rs:244` `team_member`, `auth/members.rs` `TeamBySlug`, `user` | Installation with org Members R | Yes: classic `read:org`, or fine-grained Members R (§5). | Secret teams are visible only to owners and team members. |
| 10 | Team sync (hourly, and from webhooks) | `sync/team.rs`, `team::teams_of` keyed by installation | Members R, plus `membership`, `team` and `organization` events | Yes. Org webhooks carry those events. | `teams_of(installation)` needs another key: org login or credential. |
| 11 | Webhook verification | `circular-github/src/webhook.rs` `WebhookSecret`, `sync::receive` | One shared secret | Yes. An org webhook is created with a secret Circular chooses. | None. |
| 12 | Delivery routing | `sync/mod.rs:412` | `delivery.installation()`; without it the delivery is **ignored**, except revocations, which use the sentinel 0 | Org hook deliveries carry `organization`, not `installation`. | Must change: map the org (or hook id) to the credential. |
| 13 | Revocation | `github_app_authorization.revoked` → `revoked` target | App-only event | No equivalent for OAuth Apps or PATs. | Detect revocation on a 401 at use, or with `POST /applications/{client_id}/token` (OAuth App). |
| 14 | Rate budgets | `client.rs` `Actor::{App, Installation, User(hash)}` | Per-installation budget | Works keyed by `User(hash)`. | GitHub pools all of one user's tokens. The tracker keys by token, so it undercounts (§6). |
| 15 | Live suite and fake | `circular-github/tests/live*.rs`, `fake.rs` | App fixtures | The fake would need a token-auth mode. | Test surface roughly doubles for sync paths. |

## 1. Sign-in

**What exists.** Sign-in is the App's OAuth flow: client id and secret, PKCE, 8 h tokens with
6-month rotating refresh tokens. The same token is each user's write token.

**Without an App, something still has to be registered.** Browser sign-in for anyone other than
the admin needs an OAuth client. The candidates:

- **An OAuth App.** It uses the same `/login/oauth/authorize` and `/login/oauth/access_token`
  endpoints, so `OAuthApp` mostly works as is.
  - It asks for classic scopes, and **can't** narrow them to repos or to one org
    ([scopes](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/scopes-for-oauth-apps)).
  - To keep D3, where users write as themselves, it needs `repo` and `project`. `repo` is full
    read and write to every private repository the user can reach, code included.
  - For identity only, it needs no scope at all: `GET /user` works with an unscoped token.
- **OAuth App access restrictions** are on by default for new organizations
  ([about restrictions](https://docs.github.com/en/organizations/managing-oauth-access-to-your-organizations-data/about-oauth-app-access-restrictions)).
  Until an org owner approves the OAuth App, its tokens can't reach private org resources.
  Sign-in itself still works, since `GET /user` isn't org data.
- **A GitHub App used only for sign-in, never installed.** Its user tokens identify the user but
  can't reach org resources without an installation, so writes would need the server token. It
  is still an App to register, but it needs no org owner. This is the cheapest identity-only
  option.
- **PAT-only sign-in** (each user pastes a fine-grained PAT; the server calls `GET /user`) is
  possible, but poor: each user mints and rotates a token. It suits the CLI more than the web.

**Two coherent shapes:**

- **(a) OAuth App with `repo project` scopes.** Users keep writing as themselves (D3, D28
  intact). Circular stores a broad token for every user. Today it stores App user tokens limited
  by the App's permissions.
- **(b) Identity-only sign-in.** All writes go through the server token. D3 and D28 are lost:
  GitHub shows the admin as author of every edit and comment, and Circular alone gates who can
  write. Members with no GitHub access to a repo could edit its issues through Circular.

## 2. Sync reads: scopes and permissions

| What | GraphQL or REST | Classic PAT or OAuth scope | Fine-grained PAT permission |
|---|---|---|---|
| Repos, issues, comments, labels, milestones, assignees | `Issue`, `Issues(ids:)`, `RepoIssuesSince`, `Repo` | `repo` for private repos (`public_repo` for public only) | Repository: Issues R, Metadata R |
| Sub-issues, `blockedBy` | `Issue.subIssues`/`parent`/`blockedBy` | `repo` | Repository: Issues R |
| Project v2 definition, items, field values, workflows | `ProjectDefinition`, `ProjectItems`, `ProjectItemIds` | `read:project` (`project` to write) | Organization: Projects R (W to write) |
| Org issue fields behind Project fields | `ProjectV2ItemIssueFieldValue`, `issueField` | **Unknown.** Probably `read:org` or `repo`; no doc found that names it. | Organization: Issue Fields R (W for `setIssueFieldValue`) |
| Teams and memberships | `Team`, `TeamBySlug`, `GET /orgs/{org}/teams/{slug}/memberships/{login}` | `read:org` | Organization: Members R |
| Users by login | `GET /users/{login}` | none | none |
| Org webhooks | `POST /orgs/{org}/hooks` | `admin:org_hook`, as an org owner | Organization: Webhooks RW (see unknowns) |

Sources:

- [Permissions required for fine-grained PATs](https://docs.github.com/en/rest/authentication/permissions-required-for-fine-grained-personal-access-tokens)
  lists organization permissions "Projects", "Members", "Webhooks", "Issue Fields" and "Issue
  Types", and puts the team membership endpoint under Members read.
- [Scopes for OAuth Apps](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/scopes-for-oauth-apps):
  `read:org` is "Read-only access to organization membership, organization projects, and team
  membership"; `project` is "read/write access to user and organization projects".

**Can fine-grained PATs reach org Projects v2 and issue fields?** The permissions page lists both
org permissions, so probably yes. Two caveats:

- The page lists REST endpoints. Whether the GraphQL `projectV2` objects honor a fine-grained
  Projects permission is not stated there.
- A fine-grained PAT is limited to **one organization**
  ([managing PATs](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens)).
  A Project that holds issues from repos in another org can't be fully synced with one
  fine-grained token. The App has the same limit per installation, but a server can hold
  several installations.

**How to check live:** run the existing live suite (`cargo nextest run -E 'test(/^live_/)'`)
with a fine-grained PAT in place of the installation token, once the client accepts one. Until
then, use `gh api graphql` with `GH_TOKEN=<pat>`:

- the `ProjectDefinition` text, including `issueField` on a field an issue field backs;
- `ProjectItems` on a backed field;
- `TeamBySlug`.

The client logs a refused `issueField` as a warning instead of failing (`client.rs:413`), so a
missing permission shows as unbacked fields, not as an error. Do the same with a classic PAT
scoped `repo read:org project` to settle the classic row.

## 3. Change detection without App webhooks

**Event availability**
([webhook events](https://docs.github.com/en/webhooks/webhook-events-and-payloads)):

| Event | Available to |
|---|---|
| `projects_v2`, `projects_v2_item`, `projects_v2_status_update` | `organization` (marked public preview; needs Projects org read) |
| `issues`, `issue_comment`, `issue_dependencies`, `sub_issues`, `label`, `milestone` | `repository`, `organization`, `app` |
| `membership`, `team`, `organization` | `organization`, `business`, `app` |
| `repository` | `business`, `repository`, `organization`, `app` |
| `github_app_authorization` | `app` only |

So **`projects_v2_item` does exist as an org webhook outside Apps.** In fact `organization` is
the only availability the docs list for it, not `app`. Plan 02 already relies on Apps receiving
it, so treat the docs' list as incomplete rather than exclusive.

| Option | Latency | Setup | Rate-limit cost |
|---|---|---|---|
| **Org webhook created by Circular** (`POST /orgs/{org}/hooks`, events above, secret generated by Circular) | Seconds, as today | The token holder must be an **org owner** ([org webhooks](https://docs.github.com/en/rest/orgs/webhooks)) with `admin:org_hook`, or fine-grained Webhooks. A public URL is needed, as today. With an OAuth token, `admin:org_hook` only manages hooks that OAuth App created. | Near zero: refetches only, plus the hourly incremental pass |
| **Repo webhooks** (`admin:repo_hook`, repo admin) | Seconds | One per repo. Needed only for repos outside the Project's org. No `projects_v2_item`. | Same |
| **Polling** (D46's mode, `poll_interval_secs`) | Up to the interval | None. No public URL. | About 50 points per pass for 3,000 issues across 20 repos: 3,000 points an hour at 60 s, 600 at 5 min (§6). |
| **Both:** org hook plus hourly reconciliation (today's design with a different hook owner) | Seconds | As the org hook | About 50 points an hour |

Code consequences:

- The inbox drops deliveries with no `installation` (`sync/mod.rs:412`). It must route org hook
  deliveries by `organization.login`, or by `X-GitHub-Hook-ID`, to a credential.
- `Target.installation` (NOT NULL) needs a credential key instead.
- Circular should store each created hook's id, so it can repair or delete it.

The existing `mode = "polling"` already works with any token once the client accepts one.

## 4. System writes as the admin

System writes are status sync, reassertion, auto-add, add-on-create and field creation. If they
go as a person:

- **The GitHub timeline names that person.** "sphw closed this as completed" or "sphw added this
  to Project X" appears for changes nobody made by hand, and other subscribers are notified as if
  that person acted. GitHub doesn't notify an actor about their own actions, so the admin also
  stops getting notifications for issues Circular auto-closes.
- **Circular's own logic is unaffected.** Reassertion and status rules key on `Provenance.source`
  (`sync/status.rs:129`), not on the sender, and writes refetch with source `circular`
  (plan 05 §1). GitHub's Project workflows act as `github-project-automation[bot]`, so D43 still
  tells them apart.
- **The field log's actor becomes ambiguous.** A webhook whose sender is the admin may be the
  admin's own edit on GitHub or Circular's system write. The refetch-after-write means the
  stored event already has source `circular`, so Circular's log stays right; only GitHub's
  history is ambiguous.
- **Permissions follow the person.** If the token holder can't write to a repo in the Project,
  status sync for its issues fails with `github_forbidden`.
- **Content-creation secondary limits** (80 a minute, 500 an hour) are per user, and the
  admin's own activity shares them.

**A machine user** is a dedicated GitHub account such as `acme-circular`, holding the PAT. It
fixes the naming, notification and "admin leaves" problems. It costs a seat in paid orgs and
needs org owner rights to create org hooks. GitHub's terms allow a person to operate a machine
account ([Terms of Service, account terms](https://docs.github.com/en/site-policy/github-terms/github-terms-of-service);
verify the current wording).

## 5. Membership by teams

Yes, a user token can read teams:

- `read:org` (classic or OAuth) or Members read (fine-grained) covers `Team`, `TeamBySlug` and
  `GET /orgs/{org}/teams/{slug}/memberships/{login}`
  ([fine-grained permissions](https://docs.github.com/en/rest/authentication/permissions-required-for-fine-grained-personal-access-tokens)).
- The `membership`, `team` and `organization` events are available to org webhooks, so D75's
  "apply from webhooks, re-read hourly" still works.

There is one difference. Secret teams are visible only to org owners and the team's members. An
admin who isn't an owner can't sync a secret team, and Circular sees it as empty (plan 03
gap-fill 11). An App with Members read sees every team.

## 6. Rate limits

Plan 02's rate-limit design gives mechanics (a floor of 100, waiting for reset, retries), not
volumes. The volumes below are estimates from GitHub's point formula: connection requests ÷ 100,
minimum 1
([GraphQL limits](https://docs.github.com/en/graphql/overview/rate-limits-and-query-limits-for-the-graphql-api)).
Verify them by adding `rateLimit { cost }` to the queries in a live run.

**Budgets** (GraphQL points an hour; REST is a separate 5,000-request budget of the same kind):

| Identity | Budget | Shared with |
|---|---|---|
| App installation | 5,000, plus 50 per repo over 20 and 50 per org user over 20, capped at 12,500 (10,000 flat on Enterprise Cloud for GraphQL; REST 15,000) | Nothing |
| User (PAT, OAuth or App user token) | 5,000 | **Every token and app that user uses**: "All of these requests count towards your personal rate limit" ([REST limits](https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api)) |

**Estimated cost for a workspace of 3,000 issues in 20 repos:**

| Work | Points |
|---|---|
| Incremental pass: `ProjectItemIds` 30 pages, plus `RepoIssuesSince` × 20 | about 50 |
| One changed issue: `Issue` + comments + item | about 3 |
| Daily full sweep: items 30, plus `Issues(ids:)` 120 batches × about 2, plus one comments page **per issue**, 3,000 (`reconcile.rs:276`) | about 3,300 |
| Bootstrap of a new workspace | about 3,300 |
| Team sync | a few |

In webhook mode with hourly reconciliation and 200 changed issues an hour, that is about 700
points an hour, plus a 3,300 burst once a day. An installation in an org of 60 people has
7,000 points an hour to itself. A single user has 5,000, which a sweep plus a bootstrap in the
same hour exceeds, and polling at 60 s alone uses 3,000.

Exceeding the budget isn't fatal. `RateBudget` waits for the reset. But the admin's own GitHub
use stalls alongside: their `gh` CLI, their IDE, and their Circular edits when the server token
is theirs.

The tracker keys user budgets by token hash (`Actor::User`). If the admin's PAT and the admin's
session token are different tokens, Circular tracks two budgets that GitHub counts as one.

**Mitigations:**

- Skip the per-issue comments page in the sweep when the issue's `updatedAt` and
  `comments.totalCount` are unchanged. This cuts the sweep to about 300 points.
- Key user budgets by user id, not token.
- Use polling only at 5 minutes or slower.
- Use a machine user, so the budget isn't shared with a human.

## 7. Security of a long-lived server token

| Concern | App today | Server token |
|---|---|---|
| Lifetime | Installation token 1 h; private key long-lived | Fine-grained: up to "infinite", unless an org lifetime policy caps it (UI default 30 days). Classic: no maximum; removed after a year unused ([managing PATs](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens)). OAuth App token: no expiry. |
| Scope | The App's declared permissions on installed repos | Fine-grained: one org, chosen repos and permissions, close to the App. Classic or OAuth: everything the person can do with `repo` (all their private code, every org) plus the org scopes. |
| Org control | Owners install and uninstall | Fine-grained may need owner approval (pending tokens read public data only). Classic PATs can be blocked by org policy. |
| At rest | PEM file at `private_key_path` | A file at `token_path`, as the other secrets are. Or sealed in `objects` with `data.key`, as `UserToken` is (AES-256-GCM, object id as AAD, `k1:` prefix). Sealing protects database dumps and backups, not a compromised server, which holds `data.key` too. |
| Rotation | Automatic | Manual. GitHub emails before a PAT expires. API responses for expiring tokens carry a `github-authentication-token-expiration` header (verify), which Circular could surface as a warning days ahead. |
| Revocation | `github_app_authorization` webhook, uninstall events | None. Discovered on the first 401. |

**When the admin leaves or the token is revoked:**

- Every sync read and system write fails with 401 (`Bad credentials`), or 403/404 once they're
  removed from the org.
- Under today's code, targets back off up to an hour forever (plan 02 notes) and jobs fail
  after 5 attempts. Nothing tells an admin.
- A token mode needs a health state: the last 401, shown to server admins with a code, and a
  pause of the workers instead of retry churn.
- After a new token is configured, the watermarks still hold, so the next incremental pass, or a
  forced sweep, catches up. Webhooks missed during the outage are covered by D70.
- Whether an org webhook created with a person's token survives that person's removal is
  **unknown**. Hooks are org-owned, so probably yes. Check by removing a test user who created
  a hook.

The user tokens of everyone else keep working, so their inline edits still land. The refetch
after each write fails, though, because it uses the system credential (`edit.rs` refetches with
`t.installation()`), so the edit errors after GitHub has applied it.

## 8. User-owned Projects (D65)

D65 exists because Apps can't reach user-owned Projects. A token mode lifts that only partly:

- **Classic PATs and OAuth tokens** with `read:project`/`project` reach user Projects
  ([scopes](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/scopes-for-oauth-apps)).
- **Fine-grained PATs can't**: "Using fine-grained personal access token to access Projects
  owned by a user account" is listed as a gap
  ([managing PATs](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens)).
- **There are no Project webhooks for user Projects** (`projects_v2_item` is `organization`
  only). Item changes come only from polling, which is D31's old design. Issue events can come
  from repo webhooks.
- **User accounts have no teams**, so membership would be invites only (D74).

So it is possible with classic tokens, at polling cost, and it would reverse D65. It is better
handled as its own decision after a token mode exists.

## 9. Designs

### Design A: server token mode (App or token, chosen per server)

`[server.github]` holds either the App or a token:

```toml
[server.github]
token_path = "/etc/circular/github-token"   # instead of app_id and private_key_path
webhook_secret_path = "/etc/circular/webhook-secret"
mode = "webhooks"                           # Circular creates org webhooks
```

`[server.auth]` takes an OAuth App's `client_id`, `client_secret_path` and `scopes =
["repo", "project"]`. Users write as themselves (§1a).

- **Schema:**
  - `Workspace.installation_id` becomes a `credential` enum, `{ installation: u64 } | "server"`.
    That is a wire change pinned by `wire.rs`, and plan 02 gap-fill 6 changes.
  - `sync_targets.installation` and `webhook_deliveries.installation` become nullable or a text
    credential key.
  - A small `org_hooks` table (org, hook id, events) tracks the hooks Circular created.
- **`circular-github`** (about 400 to 600 lines):
  - A `Credential` enum, `Installation(u64)` or `Token(Secret)`, replaces `installation: u64` in
    `graphql`, `rest` and `Writer`.
  - Budgets keyed by user id.
  - Org hook create, list and delete.
  - `authorize_url` gains scopes.
  - `GET /orgs/{org}/repos` for the picker.
  - A token-auth mode in `FakeGitHub`.
- **`circular-server`** (about 800 to 1,500 lines, mostly mechanical):
  - Thread the credential through `sync/*` (about 135 sites).
  - Route deliveries by org.
  - `find_project` without `installation_for_org`.
  - Hook registration at workspace creation.
  - Repo lookup.
  - `teams_of` keyed by credential.
  - A credential health state and pause.
  - A 401-driven revocation path in `auth/token.rs`.
  - Config parsing for both shapes.
- **`circular-types`:** the `Workspace` and `ProjectCandidate` fields, and new codes such as
  "server token rejected" (4xxx) and "token can't see Project".
- **`circular-ui`:** setup and settings text ("App not installed" becomes "token can't see"),
  and a credential-health banner for server admins.
- **Tests:** the sync, write and auth suites run against both credential kinds, at least for a
  smoke subset, plus live checks of §2's unknowns.

### Design B: admin session token

There is no PAT file. A server admin signs in through the OAuth App with extra scopes (`repo
project read:org admin:org_hook`), and setup marks that admin's stored `UserToken` as the
workspace's system credential.

- **Reuses:** sealing, `UserToken` storage, refresh code (unused, since OAuth App tokens don't
  expire) and the setup UI. No secret files beyond the OAuth App's.
- **Schema:** `Workspace.system_user: Option<UserId>` beside or instead of `installation_id`.
- **Code:** as Design A, but the credential resolves through `Auth::user_token(system_user)`.
  Sync then depends on `auth`. Signing out must not delete that token, though today it doesn't
  anyway. Re-consent flows ask an admin for the larger scopes only when they set a workspace up.
- **Downsides:**
  - OAuth tokens are classic-scoped and can't be fine-grained.
  - The admin's personal identity is always the actor.
  - The admin's own Circular edits share the budget exactly.
  - Revoking the OAuth App's grant silently stops sync.
  - Two scope sets from one OAuth App complicate sign-in.
- **Size:** similar to A in `circular-github` and sync. About 200 more lines in `auth`, and
  about 200 fewer in config.

### Design C: hybrid, credential per workspace

The App stays supported and remains the default. Each workspace records its credential:
installation, server token, or system user. A server may configure the App, a token, or both.

- **Benefit:** one server can host org A through the App and org B, which won't install Apps,
  through a token. It is also the natural base for user-owned Projects later.
- **Cost:**
  - Every sync path and test runs in two modes inside one server.
  - Sign-in must use one OAuth client for everyone. A GitHub App's user tokens don't reach org B,
    and an OAuth App's tokens don't carry "via App" attribution for org A. So the write identity
    for user edits depends on the workspace, or user edits in token workspaces go through the
    system token, which is shape §1b.
- **Size:** A plus about 30% for the per-workspace dispatch and mixed tests.

## 10. Risks and unknowns

- **Fine-grained PATs and GraphQL Projects v2.** The permission exists, but GraphQL coverage is
  not confirmed. Check: `ProjectDefinition` with a fine-grained PAT.
- **Issue fields with classic tokens.** No doc names the scope. Check: query `issueField` with
  `repo read:org project`.
- **Fine-grained PAT creating org webhooks.** The Webhooks org permission exists; whether it
  covers `POST /orgs/{org}/hooks` is not stated on the endpoint page. Check live.
- **Org webhook deliveries of `projects_v2_item`** are public preview, and the docs list them as
  org-only. Confirm a hook created with a token receives `created/edited/reordered`.
- **Hook survival** after the creating user leaves the org. Check live.
- **The `github-authentication-token-expiration` header.** Confirm it's present for
  fine-grained and classic PATs.
- **Budget estimates** in §6 are from the formula. Measure with `rateLimit { cost }`.
- **OAuth App approval.** New orgs restrict OAuth Apps by default. Until an owner approves,
  user writes to private repos fail with 403, even with `repo` scope.
- **Scope creep in stored user tokens** (§1a). A database leak plus `data.key` exposes full
  `repo` access for every user, not App-limited access.
- **Test matrix.** Two credential kinds over the sync, write and auth suites slows CI unless the
  token mode is covered by a subset.

## Decisions for the user

1. **Support a token mode at all?**
   - (a) No; keep D3/D65 as they are.
   - (b) Yes, server-wide: Design A, App or token per server.
   - (c) Yes, per workspace: Design C.

   *Recommendation: (b).* It meets the need, namely orgs that won't install an App or a quick
   self-host, without running both modes inside one server. Design C can follow if a real mixed
   deployment appears.
2. **Where the server token comes from.**
   - (a) A PAT in a file (`token_path`), fine-grained recommended.
   - (b) An admin's OAuth session token (Design B).
   - (c) Either.

   *Recommendation: (a)*, with the docs recommending a fine-grained PAT on a **machine user**.
   Fine-grained scope is close to the App's, and a file matches how every other secret is
   handled. The admin session token forces classic scopes and ties sync to a person's grant.
3. **How users sign in and write without an App.**
   - (a) An OAuth App with `repo project` scopes; users write as themselves (D3 and D28 kept,
     broad stored tokens).
   - (b) Identity-only sign-in; all writes as the server token (D3 and D28 dropped).
   - (c) A never-installed GitHub App for identity, writes as the server token.

   *Recommendation: (a).* Real authorship and GitHub-enforced permissions are core to D3 and
   D28. State the broader token risk in the setup docs.
4. **Change detection in token mode.**
   - (a) Circular creates and maintains an org webhook, with hourly reconciliation.
   - (b) Polling only.
   - (c) The admin creates the hook by hand.

   *Recommendation: (a)*, with `mode = "polling"` kept for dev. Polling at a useful interval
   costs most of a user's budget.
5. **Rate-limit handling under one user's 5,000.**
   - (a) Accept it as is.
   - (b) Make the sweep skip unchanged comment pages, key user budgets by user id, and set a
     5-minute minimum poll interval in token mode.

   *Recommendation: (b).* The sweep change helps App mode too.
6. **System-write identity.**
   - (a) Whoever owns the token.
   - (b) Require or strongly recommend a machine user.

   *Recommendation: (b)*, as documentation and a setup warning when the token's login is a
   server admin, not as enforcement.
7. **Token failure.**
   - (a) Today's behavior: endless backoff.
   - (b) A credential health state that pauses workers, shows a coded error to server admins, and
     reads the expiry header to warn ahead.

   *Recommendation: (b).*
8. **User-owned Projects (D65).**
   - (a) Keep D65.
   - (b) Reopen it for classic-token servers, polling items and inviting members.

   *Recommendation: (a) for now.* Decide separately once a token mode exists, since it needs
   polling, invites-only membership and classic scopes.

## 11. Token mode as built (D112)

A server runs in token mode when `[server.github]` sets `token_path` and neither `app_id` nor
`private_key_path`. The server token stands in for every installation; sync reads, status
sync, reassertion, auto-add, add-on-create and field creation all use it. People sign in
through a plain OAuth App and write as themselves with their stored tokens (D3, D28). App mode
is unchanged.

### Setting it up

1. **The server token.** Mint a PAT as an org member who can read and write every repo in the
   Project; a machine user (§4) keeps the timeline's names honest. Put the token, alone, in a
   file readable only by the server.
   - *Classic:* scopes `repo`, `project` and `read:org`. `read:org` is for team membership
     (§5); `repo` reaches private repos; `project` writes Project items and creates fields.
   - *Fine-grained:* resource owner the Project's org. Repository access to every repo with
     issues on the Project; repository permissions Issues read and write, Metadata read.
     Organization permissions Projects read and write, Members read, and Issue Fields read and
     write if the Project has fields backed by org issue fields.
2. **The OAuth App.** Register one under the org (Settings, Developer settings, OAuth Apps).
   - Homepage URL: the server's `public_url`.
   - Authorization callback URL: `{public_url}/auth/github/callback`, such as
     `https://circular.example.com/auth/github/callback`.
   - Generate a client secret and put it in a file.
   - If the org restricts OAuth App access (the default for new orgs), an org owner must
     approve the App, or users' tokens can't reach private org resources.
3. **The config.**

   ```toml
   [server.github]
   token_path = "/etc/circular/github-token"
   # mode = "polling"           # the default in token mode
   # poll_interval_secs = 60    # how often the incremental pass runs
   # webhook_secret_path        # optional in token mode; without it every delivery is refused

   [server.auth]
   public_url = "https://circular.example.com"
   client_id = "Ov23li..."       # the OAuth App's client id
   client_secret_path = "/etc/circular/oauth-client-secret"
   session_key_path = "/etc/circular/session.key"
   data_key_path = "/etc/circular/data.key"
   admins = ["your-login"]
   ```

   Paths are read as given, relative to the working directory, as `private_key_path` is.
4. Start the server. It logs `token mode (D112)` with the sync mode. Sign in, then create the
   workspace from the org Project as usual.

### Implementation notes and gap-fills

- **`Credentials` enum in `circular-github`**, `App(AppCredentials)` or `Token(Secret)`.
  `GitHub::new` takes either. Everything else keeps passing `installation: u64`; in token mode
  the client ignores it. This kept the change out of the schema and the wire: no new columns,
  and `Workspace.installation_id` stays.
- **`TOKEN_INSTALLATION = 0`.** `installation_for_org` returns it in token mode without calling
  GitHub, so new workspaces and their sync targets store installation 0. Whether the token
  reaches the org shows as `project_not_found`, whose message then says "that the server
  token can see". A token-mode database can't be switched to App mode without setting each
  workspace's `installation_id`; the reverse works, since token mode ignores the stored id.
- **Budgets key by the token** (`Actor::User(hash)`), as user tokens' do. GitHub counts the
  token owner's other use against the same 5,000 points; the tracker doesn't see that (§6).
- **Token failure.** A 401 to the server token is `CIR-4015 github_token_rejected`. The first
  in a streak logs an error with that code. Calls then fail at once, without reaching GitHub,
  for 30 s, doubling with each rejection in a row up to an hour; then one call tries again. A
  success ends the streak and logs that the token works again. Sync's loops log the paused
  failures at debug only. Targets still record each failure and back off as before. Token mode
  reads the file once at startup, so a new token needs a restart.
- **Polling.** `mode` became optional: unset, it is `polling` in token mode and `webhooks`
  with the App. The interval is the existing `poll_interval_secs`, default 60 s. That is about
  `1 + repos` points per pass for a small Project, well inside one user's budget; raise it for
  large Projects (§6). No new config keys besides `token_path`.
- **Webhooks in token mode** are not expected, but if `mode = "webhooks"` is set and someone
  creates an org hook by hand with the same secret, deliveries without an installation route
  to the server token instead of being dropped.
- **`webhook_secret_path`** became optional, and is required only with the App. In token mode
  without it, the server uses a random secret, so `/github/webhook` refuses every delivery.
- **Config validation.** `credentials()` refuses a config with both the App and a token, with
  neither, or with half the App (`CIR-4009`).
- **Sign-in.** `OAuthApp::with_scopes` adds `scope` to the authorize URL; token mode asks for
  `repo project` (`auth::TOKEN_MODE_SCOPES`). Users need no `read:org`, since team checks use
  the server token. OAuth App tokens have no expiry and no refresh token; the stored-token code
  already treats a token without `expires_in` as always fresh, so nothing else changed.
- **Repo picker.** `GitHub::repositories` lists `GET /orgs/{org}/repos` in token mode instead
  of `GET /installation/repositories`.
- **Fake.** `FakeGitHub::token_client()` uses `fake::SERVER_TOKEN`, whose writes record as
  `installation`. `reject_server_token(true)` makes the fake answer 401 "Bad credentials" to
  it. `app_requests()` counts JWT calls; `orgs/{org}/repos` is served.

### Left unverified (no live GitHub)

- **Fine-grained PATs and GraphQL Projects v2.** That a fine-grained token's Projects
  permission covers `organization.projectV2`, `ProjectItems` and the field mutations. Check
  with `ProjectDefinition` as in §2.
- **Org issue fields.** The classic scope that reads and writes them; and fine-grained Issue
  Fields. A missing permission shows as a warning and unbacked fields (`client.rs`), not an
  error. Users' `repo project` tokens may also lack it for `setIssueFieldValue` writes.
- **PKCE with OAuth Apps.** Sign-in sends `code_challenge`; GitHub documents PKCE for OAuth
  Apps as well as GitHub Apps, but it hasn't been run live here.
- **`GET /orgs/{org}/repos` with a fine-grained PAT** listing exactly the selected repos.
- **Revoked user tokens.** There is no `github_app_authorization` event for OAuth Apps. A user
  who revokes the OAuth App gets `github_http` 401 on their next write, not
  `user_token_missing`, until they sign in again.
