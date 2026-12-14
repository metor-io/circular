//! The field-level change log (D44, D63): which fields are logged, and how a write's changes are
//! found.
//!
//! The server diffs every write's old and new payloads with [`FieldChange::diff`] and stores one
//! `field_events` row per change. Diffing JSON payloads, not typed specs, lets `Tx` stay generic
//! over kinds.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{UserId, WorkspaceId};
use crate::object::ObjectType;

/// Where a change was observed.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum FieldSource {
    /// A GitHub webhook delivery.
    Webhook,
    /// A poll of a Project that sends no webhooks, or of polling-only dev mode (D31, D46).
    Poll,
    /// An edit made through Circular.
    Circular,
    /// A periodic full reconciliation that found drift.
    Reconcile,
}

impl FieldSource {
    /// The database value, such as `"webhook"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Webhook => "webhook",
            Self::Poll => "poll",
            Self::Circular => "circular",
            Self::Reconcile => "reconcile",
        }
    }

    /// The source whose [`as_str`](Self::as_str) is `s`.
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Webhook, Self::Poll, Self::Circular, Self::Reconcile]
            .into_iter()
            .find(|x| x.as_str() == s)
    }
}

/// Who and what caused a write, recorded with its field changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Provenance {
    pub source: FieldSource,
    /// The GitHub user GitHub or Circular says made the change, if any.
    pub actor: Option<UserId>,
    /// When GitHub says the change happened, if it says.
    pub github_at: Option<DateTime<Utc>>,
}

impl Provenance {
    /// A change with no actor or GitHub time, such as one found by reconciliation.
    pub fn new(source: FieldSource) -> Self {
        Self {
            source,
            actor: None,
            github_at: None,
        }
    }
}

/// One changed field of one write. `None` stands for an absent or null value.
#[derive(Clone, Debug, PartialEq)]
pub struct FieldChange {
    pub field: &'static str,
    pub old: Option<Value>,
    pub new: Option<Value>,
}

/// A stored `field_events` row.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FieldEvent {
    pub id: i64,
    /// The object version the change produced.
    pub seq: i64,
    pub object_type: ObjectType,
    pub object_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceId>,
    pub field: String,
    pub old: Option<Value>,
    pub new: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<UserId>,
    pub source: FieldSource,
    pub observed_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_at: Option<DateTime<Utc>>,
}

/// The issue field whose changes are logged as a bare marker, without the text.
const BODY: &str = "body";
/// Fields holding sets that GitHub may report in any order.
const SET_FIELDS: &[&str] = &["assignees", "labels", "blocked_by", "requests"];

impl FieldChange {
    /// The fields logged for `ty` (plan 01 §5.2). Other kinds log nothing.
    pub const fn logged_fields(ty: ObjectType) -> &'static [&'static str] {
        match ty {
            ObjectType::ProjectItem => &[
                "status", "priority", "estimate", "start", "target", "cycle", "archived",
            ],
            ObjectType::PullRequest => &["state", "draft", "review_decision", "requests"],
            ObjectType::Issue => &[
                "state",
                "title",
                "assignees",
                "labels",
                "milestone",
                "parent",
                "blocked_by",
                "meta",
                BODY,
            ],
            _ => &[],
        }
    }

    /// The logged fields that differ between two payloads of `ty`. `old` is `None` for a create
    /// and `new` is `None` for a delete.
    ///
    /// Set-like fields compare without order. `meta` compares only the predecessors of a valid
    /// block; an invalid one logs as null. A `body` change is logged with both values null.
    pub fn diff(ty: ObjectType, old: Option<&Value>, new: Option<&Value>) -> Vec<FieldChange> {
        Self::logged_fields(ty)
            .iter()
            .filter_map(|&field| {
                let before = old.and_then(|p| extract(field, p));
                let after = new.and_then(|p| extract(field, p));
                if before == after {
                    return None;
                }
                Some(if field == BODY {
                    FieldChange {
                        field,
                        old: None,
                        new: None,
                    }
                } else {
                    FieldChange {
                        field,
                        old: before,
                        new: after,
                    }
                })
            })
            .collect()
    }
}

/// A field's comparable value in a payload, or `None` when absent, null or empty.
fn extract(field: &str, payload: &Value) -> Option<Value> {
    let value = match field {
        BODY => payload.get("prose")?.clone(),
        "meta" => {
            let meta = payload.get("meta")?;
            if meta.get("state")?.as_str()? != "valid" {
                return None;
            }
            meta.get("predecessors")?.clone()
        }
        _ => payload.get(field)?.clone(),
    };
    match value {
        Value::Null => None,
        Value::Array(a) if a.is_empty() => None,
        Value::Array(mut a) if SET_FIELDS.contains(&field) => {
            a.sort_by_cached_key(Value::to_string);
            Some(Value::Array(a))
        }
        v => Some(v),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn fields(changes: &[FieldChange]) -> Vec<&'static str> {
        changes.iter().map(|c| c.field).collect()
    }

    #[test]
    fn item_status_change() {
        let old = json!({"status": "a", "priority": "high", "position": "a0"});
        let new = json!({"status": "b", "priority": "high", "position": "a1"});
        let d = FieldChange::diff(ObjectType::ProjectItem, Some(&old), Some(&new));
        assert_eq!(
            d,
            [FieldChange {
                field: "status",
                old: Some(json!("a")),
                new: Some(json!("b"))
            }]
        );
    }

    #[test]
    fn unlogged_fields_and_kinds_are_ignored() {
        let old = json!({"position": "a0", "fields": {}});
        let new = json!({"position": "b0", "fields": {"x": 1}});
        assert!(FieldChange::diff(ObjectType::ProjectItem, Some(&old), Some(&new)).is_empty());
        let a = json!({"name": "x"});
        let b = json!({"name": "y"});
        assert!(FieldChange::diff(ObjectType::Workspace, Some(&a), Some(&b)).is_empty());
    }

    #[test]
    fn sets_compare_without_order() {
        let old = json!({"assignees": ["U_a", "U_b"]});
        let new = json!({"assignees": ["U_b", "U_a"]});
        assert!(FieldChange::diff(ObjectType::Issue, Some(&old), Some(&new)).is_empty());
    }

    #[test]
    fn body_is_a_bare_marker() {
        let old = json!({"prose": "secret one"});
        let new = json!({"prose": "secret two"});
        let d = FieldChange::diff(ObjectType::Issue, Some(&old), Some(&new));
        assert_eq!(
            d,
            [FieldChange {
                field: "body",
                old: None,
                new: None
            }]
        );
    }

    #[test]
    fn meta_logs_valid_predecessors_only() {
        let preds = json!([{"issue": "o/r#1", "kind": "ss", "lag_days": 0}]);
        let valid = json!({"meta": {"state": "valid", "predecessors": preds}});
        let invalid = json!({"meta": {"state": "invalid", "raw": "x", "error": {"reason": "unterminated_block"}}});
        let absent = json!({"meta": {"state": "absent"}});
        let empty = json!({"meta": {"state": "valid", "predecessors": []}});
        let d = FieldChange::diff(ObjectType::Issue, Some(&invalid), Some(&valid));
        assert_eq!(d[0].new, Some(preds));
        assert!(FieldChange::diff(ObjectType::Issue, Some(&absent), Some(&empty)).is_empty());
        assert!(FieldChange::diff(ObjectType::Issue, Some(&absent), Some(&invalid)).is_empty());
    }

    #[test]
    fn create_and_delete_log_set_fields() {
        let item = json!({"status": "a", "start": "2027-01-04", "archived": false});
        let created = FieldChange::diff(ObjectType::ProjectItem, None, Some(&item));
        assert_eq!(fields(&created), ["status", "start", "archived"]);
        assert!(created.iter().all(|c| c.old.is_none()));
        let deleted = FieldChange::diff(ObjectType::ProjectItem, Some(&item), None);
        assert_eq!(fields(&deleted), ["status", "start", "archived"]);
        assert!(deleted.iter().all(|c| c.new.is_none()));
    }

    #[test]
    fn source_round_trips() {
        for s in [
            FieldSource::Webhook,
            FieldSource::Poll,
            FieldSource::Circular,
            FieldSource::Reconcile,
        ] {
            assert_eq!(FieldSource::parse(s.as_str()), Some(s));
        }
    }
}
