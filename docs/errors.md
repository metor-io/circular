# Circular error codes

<!-- Generated from circular_types::codes::REGISTRY by `just gen-errors`. Do not edit. -->

## Validation (1000–1999)

| Code | Name | HTTP | Help |
|---|---|---|---|
| CIR-1001 | `meta_toml_syntax` | 422 | the circular metadata block is not valid TOML of the expected shape; fix it on GitHub or reset the metadata |
| CIR-1002 | `meta_version_missing` | 422 | the metadata block needs `version = 1` |
| CIR-1003 | `meta_version_unsupported` | 422 | the metadata block was written by a newer Circular; upgrade, or reset the metadata |
| CIR-1004 | `meta_unknown_key` | 422 | the metadata block has a key Circular doesn't know; remove it or reset the metadata |
| CIR-1005 | `meta_bad_issue_ref` | 422 | issue references look like owner/repo#123 |
| CIR-1006 | `meta_duplicate_predecessor` | 422 | list each predecessor and link kind once |
| CIR-1007 | `meta_self_predecessor` | 422 | an issue can't be its own predecessor |
| CIR-1008 | `meta_fs_without_lag` | 422 | a finish-to-start link without lag is a native GitHub dependency; remove it from the block |
| CIR-1009 | `meta_multiple_blocks` | 422 | an issue body may hold one circular metadata block; merge or remove the others |
| CIR-1010 | `meta_terminator_in_block` | 422 | metadata values can't contain `-->`, which would end the block |
| CIR-1011 | `bad_local_id` | 422 | Circular ids are a kind prefix and a ULID, such as ws_01JF8ZQK3V7W9X2Y4Z6A8B0C1D |
| CIR-1012 | `empty_node_id` | 422 | GitHub node ids are non-empty strings |
| CIR-1013 | `meta_unterminated_block` | 422 | the metadata block has no closing `-->` line, which hides the rest of the body on GitHub |
| CIR-1014 | `bad_request` | 400 | the request was malformed; see the message |
| CIR-1015 | `mapping_invalid` | 422 | a mapped field is missing from the Project or has the wrong type for its role |
| CIR-1016 | `patch_invalid` | 422 | the edit names a field, option or value this workspace doesn't have; see the message |
| CIR-1017 | `query_invalid` | 422 | the search query has a term that doesn't parse or names nothing in this workspace; see the message |
| CIR-1018 | `slug_invalid` | 422 | a workspace slug is 2 to 40 lowercase letters, digits and single dashes, and not a reserved path |
| CIR-1019 | `slug_taken` | 409 | another workspace uses that slug; pick another |
| CIR-1020 | `schedule_cycle` | 422 | the link would make an issue wait on itself through its successors; remove a link on the path first |
| CIR-1021 | `link_self` | 422 | an issue can't be linked to itself |
| CIR-1022 | `chart_row_unknown` | 422 | a chart's members must be issues in the workspace's Project; the details list those that aren't |
| CIR-1023 | `chart_name_empty` | 422 | give the chart a name |
| CIR-1024 | `line_not_commentable` | 422 | GitHub takes line comments only inside its diff of the file, within one hunk; comment on the file as a whole instead |
| CIR-1025 | `suggestion_invalid` | 422 | two of the suggestions change the same lines; apply one, then ask for the other on the new revision |
| CIR-1026 | `suggestion_missing` | 422 | the comment holds no suggestion block; pick a comment that suggests a change |
| CIR-1027 | `suggestion_ambiguous` | 422 | the comment holds more than one suggestion block, so which to apply is unclear; apply it on GitHub or split it |
| CIR-1028 | `suggestion_left_side` | 422 | the thread is on the old side of the diff, which a commit can't change |
| CIR-1029 | `suggestion_out_of_range` | 422 | the thread's lines aren't in the head's file; the file changed since the suggestion was written |
| CIR-1030 | `bulk_too_large` | 422 | the bulk edit names more issues than the server's `max_bulk_issues` allows; edit fewer at once |

## Auth (2000–2999)

| Code | Name | HTTP | Help |
|---|---|---|---|
| CIR-2001 | `unauthenticated` | 401 | send a valid session token as `Authorization: Bearer …`; sign in again if it was lost |
| CIR-2002 | `token_expired` | 401 | the token is past its expiry; sign in again |
| CIR-2003 | `forbidden` | 403 | your role doesn't allow this here; ask a workspace or server admin |
| CIR-2004 | `session_ended` | 401 | the session was signed out, revoked or expired; sign in again |
| CIR-2005 | `signin_failed` | 502 | GitHub couldn't complete the sign-in; try again, and check the App's client id and secret if it persists |
| CIR-2006 | `signin_not_member` | 403 | you aren't in a workspace team, invited, or a server admin; ask an admin to add you |
| CIR-2007 | `signin_expired` | 400 | this sign-in expired or was already used; start again |
| CIR-2008 | `return_to_invalid` | 400 | return_to must be a path on this server or http://127.0.0.1:<port>/… |
| CIR-2009 | `user_token_missing` | 401 | Circular has no working GitHub token for you; sign in again to write to GitHub |
| CIR-2010 | `key_file_invalid` | – | check the key file path and that it holds a key `circular auth init` wrote |
| CIR-2011 | `key_exists` | – | a key file is already there; pass --force to replace it, which ends every session or makes stored tokens unreadable |
| CIR-2012 | `seal_failed` | 500 | a stored GitHub token couldn't be decrypted; the data key may have changed, so the user must sign in again |
| CIR-2013 | `mint_failed` | 500 | internal: the server couldn't build a session token |

## Server and database (3000–3999)

| Code | Name | HTTP | Help |
|---|---|---|---|
| CIR-3001 | `db_wrong_object_type` | 500 | internal: row type mismatch |
| CIR-3002 | `db_corrupt_payload` | 500 | internal: stored payload failed to decode |
| CIR-3003 | `db_bad_event_op` | 500 | internal: unknown event op |
| CIR-3004 | `version_conflict` | 409 | the object changed; re-read it and retry |
| CIR-3005 | `not_found` | 404 | no object with that id |
| CIR-3006 | `unavailable` | 503 | the server is temporarily unavailable; retry |
| CIR-3007 | `migration_failed` | – | check database connectivity and migration state |
| CIR-3008 | `database` | 500 | a database error occurred; see the server logs |
| CIR-3009 | `resync_required` | 410 | events were pruned; reload the snapshot and watch from its version |
| CIR-3010 | `payload_too_large` | 413 | the request body is over the server's limit |
| CIR-3011 | `server_config` | – | fix the server configuration file; see the message |
| CIR-3012 | `server_io` | – | the server could not bind or serve its socket; check the listen address |
| CIR-3013 | `edit_conflict` | 409 | the description changed on GitHub since you started editing; merge your text into the current version and save again |
| CIR-3014 | `model_invalid` | – | the embedding model directory must hold bge-small-en-v1.5's model.safetensors, tokenizer.json and config.json |
| CIR-3015 | `chart_stale` | 409 | the chart changed since this edit started; apply the edit to the chart in the details and save again |
| CIR-3016 | `schedule_stale` | 409 | dates or links changed since the preview; show the outcome in the details and confirm again |
| CIR-3017 | `doc_too_large` | 413 | the description would be longer than GitHub allows; shorten it |
| CIR-3018 | `doc_changed` | 409 | the description changed on GitHub and was merged into the draft; check it and save again |
| CIR-3019 | `save_in_progress` | 409 | someone is saving this draft; wait for it to finish |
| CIR-3020 | `doc_not_live` | 409 | the draft has no session in that epoch; rejoin it |
| CIR-3021 | `doc_path_taken` | 409 | a file already has that path; choose another name or folder |
| CIR-3022 | `doc_has_draft` | 409 | the document has unsaved changes; save them before moving or deleting it |
| CIR-3023 | `doc_not_markdown` | 422 | only Markdown files (.md or .markdown) open as documents |
| CIR-3024 | `pull_head_moved` | 409 | the pull request's head moved since you looked; review what changed, then try again with the new head |
| CIR-3025 | `thread_outdated` | 409 | the suggestion's lines changed since it was written; ask for a new suggestion on the current revision |
| CIR-3026 | `blob_too_large` | 413 | the file is over 10 MiB, which Circular never reads; comment on the file as a whole or view it on GitHub |
| CIR-3027 | `doc_needs_pull` | 409 | a document is edited only inside a pull request; press Edit to open one, then save there |

## GitHub and sync (4000–4999)

| Code | Name | HTTP | Help |
|---|---|---|---|
| CIR-4001 | `github_http` | 502 | GitHub returned an HTTP error; see the message, and GitHub's status page if it persists |
| CIR-4002 | `github_graphql` | 502 | a GitHub GraphQL query returned errors; see the message |
| CIR-4003 | `github_rate_limited` | 503 | GitHub's rate limit is exhausted; sync resumes when it resets |
| CIR-4004 | `github_auth` | 502 | GitHub refused the App's credentials; check app_id, the private key and that the App is installed |
| CIR-4005 | `github_private_key` | – | the GitHub App private key must be the PEM file GitHub generated |
| CIR-4006 | `webhook_signature_invalid` | 401 | the delivery's X-Hub-Signature-256 doesn't match the webhook secret |
| CIR-4007 | `github_unexpected` | 502 | GitHub returned a response Circular doesn't understand |
| CIR-4008 | `webhook_bad_payload` | 400 | the delivery is missing headers or isn't JSON |
| CIR-4009 | `github_config` | – | check [server.github]: set app_id and private_key_path, or token_path (D112), and make every file it names readable |
| CIR-4010 | `github_oauth` | 502 | GitHub refused an OAuth exchange or refresh; see the message |
| CIR-4011 | `app_not_installed` | 422 | install the GitHub App on the organization that owns the Project |
| CIR-4012 | `project_not_found` | 404 | check the owner and number; only organization Projects are supported (D65) |
| CIR-4013 | `github_forbidden` | 403 | GitHub refused the write: your account lacks access to that repository or Project; ask an org owner |
| CIR-4014 | `job_failed` | – | a queued write failed; see the job's failures and retry it |
| CIR-4015 | `github_token_rejected` | 502 | GitHub rejected the server token at [server.github] token_path: it is invalid, expired or revoked; put a new token in the file and restart the server |
| CIR-4016 | `docs_not_permitted` | 403 | the GitHub App lacks Contents or Pull requests access on this repository; an org owner must approve the App's new permissions |
| CIR-4017 | `reviews_not_permitted` | 403 | the GitHub App lacks the Checks, Commit statuses or Merge queues read permission review needs (D161); an org owner must approve the App's new permissions |
| CIR-4018 | `merge_refused` | 409 | GitHub refused to merge or queue the pull request; its message in the details says why, such as a required review, a failing check or a disallowed method |
| CIR-4019 | `head_not_writable` | 403 | the head branch is in a fork you can't push to; ask its author to apply the suggestions, or to allow edits by maintainers |

## Client (5000–5099)

| Code | Name | HTTP | Help |
|---|---|---|---|
| CIR-5010 | `client_unknown_code` | – | the server sent an error code this client does not know; upgrade Circular |
| CIR-5011 | `client_transport` | – | the server couldn't be reached; check the URL and network |
| CIR-5012 | `client_decode` | – | the server's response didn't parse; client and server versions may differ |
