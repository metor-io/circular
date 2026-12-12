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
| CIR-4009 | `github_config` | – | check the paths in [server.github]: the App's private key and webhook secret must be readable files |

## Client (5000–5099)

| Code | Name | HTTP | Help |
|---|---|---|---|
| CIR-5010 | `client_unknown_code` | – | the server sent an error code this client does not know; upgrade Circular |
