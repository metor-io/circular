//! Raw SQL. Every statement is a `&'static str` constant, as sqlx 0.9's `SqlSafeStr` requires.

pub const ASSIGN_XID: &str = "SELECT pg_current_xact_id()::text::bigint";
pub const NEXTVAL: &str = "SELECT nextval('circular_version_seq')";
pub const NOTIFY_EVENTS: &str = "SELECT pg_notify('circular_events', $1)";

pub const INSERT_OBJECT: &str = "INSERT INTO objects (id, type, workspace, payload, version) \
     VALUES ($1, $2::object_type, $3, $4, $5) \
     RETURNING id, type::text AS type, workspace, version, payload, created_at, updated_at";
pub const UPDATE_OBJECT: &str = "UPDATE objects SET payload = $2, version = $3, updated_at = now() WHERE id = $1 \
     RETURNING id, type::text AS type, workspace, version, payload, created_at, updated_at";
pub const DELETE_OBJECT: &str = "DELETE FROM objects WHERE id = $1";
pub const INSERT_EVENT: &str = "INSERT INTO events (seq, object_type, object_id, workspace, op, payload) \
     VALUES ($1, $2::object_type, $3, $4, $5, $6)";
pub const INSERT_FIELD_EVENT: &str = "INSERT INTO field_events \
     (seq, object_type, object_id, workspace, field, old, new, actor, source, github_at) \
     VALUES ($1, $2::object_type, $3, $4, $5, $6, $7, $8, $9, $10)";

pub const FIND_OBJECT: &str = "SELECT id, type::text AS type, workspace, version, payload, created_at, updated_at \
     FROM objects WHERE id = $1 AND type = $2::object_type";
pub const LOCK_OBJECT_KEY_SHARE: &str = "SELECT id, type::text AS type, workspace, version, payload, created_at, updated_at \
     FROM objects WHERE id = $1 AND type = $2::object_type FOR KEY SHARE";
pub const LOCK_OBJECT_SHARE: &str = "SELECT id, type::text AS type, workspace, version, payload, created_at, updated_at \
     FROM objects WHERE id = $1 AND type = $2::object_type FOR SHARE";
pub const LOCK_OBJECT_NO_KEY_UPDATE: &str = "SELECT id, type::text AS type, workspace, version, payload, created_at, updated_at \
     FROM objects WHERE id = $1 AND type = $2::object_type FOR NO KEY UPDATE";
pub const LOCK_OBJECT_UPDATE: &str = "SELECT id, type::text AS type, workspace, version, payload, created_at, updated_at \
     FROM objects WHERE id = $1 AND type = $2::object_type FOR UPDATE";

pub const EVENTS_FOR_OBJECT: &str = "SELECT seq, object_type::text AS object_type, object_id, workspace, op, payload, created_at \
     FROM events WHERE object_id = $1 ORDER BY seq ASC";
pub const FIELD_EVENTS_FOR_OBJECT: &str = "SELECT id, seq, object_type::text AS object_type, object_id, workspace, field, \
     old, new, actor, source, observed_at, github_at FROM field_events WHERE object_id = $1 ORDER BY id ASC";
