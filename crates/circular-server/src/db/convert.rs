//! Conversions between Postgres rows and the typed objects and events of `circular-types`.

use chrono::{DateTime, Utc};
use circular_types::codes::Code;
use circular_types::{
    Event, FieldEvent, FieldSource, Object, ObjectType, Spec, UserId, WorkspaceId, coded_diagnostic,
};
use serde_json::Value;

/// A row from the `objects` table.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct ObjectRow {
    pub id: String,
    #[sqlx(rename = "type")]
    pub ty: String,
    /// Set exactly for workspace-scoped kinds.
    pub workspace: Option<String>,
    pub version: i64,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// A row from the `events` table.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct EventRow {
    pub seq: i64,
    pub object_type: String,
    pub object_id: String,
    pub workspace: Option<String>,
    pub op: String,
    /// `None` for deletes and for private kinds.
    pub payload: Option<Value>,
    pub created_at: DateTime<Utc>,
}

/// A row from the `field_events` table.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct FieldEventRow {
    pub id: i64,
    pub seq: i64,
    pub object_type: String,
    pub object_id: String,
    pub workspace: Option<String>,
    pub field: String,
    pub old: Option<Value>,
    pub new: Option<Value>,
    pub actor: Option<String>,
    pub source: String,
    pub observed_at: DateTime<Utc>,
    pub github_at: Option<DateTime<Utc>>,
}

/// A row that cannot be read as the requested type.
#[derive(Debug, thiserror::Error)]
pub enum ConvertError {
    #[error("expected {expected:?}, row is {actual:?}")]
    WrongType {
        expected: ObjectType,
        actual: ObjectType,
    },
    #[error("unknown object type {0:?}")]
    UnknownType(String),
    #[error(transparent)]
    Payload(#[from] serde_json::Error),
    #[error("bad event op {0}")]
    BadOp(String),
    /// A private kind's event, which carries no payload and is never delivered.
    #[error("{0} events carry no payload")]
    Private(ObjectType),
    #[error("unknown field event source {0:?}")]
    BadSource(String),
    /// A `sync_targets` row sync can't read; only sync writes them.
    #[error("bad sync target: {0}")]
    BadTarget(String),
}

coded_diagnostic!(ConvertError, |e| match e {
    ConvertError::WrongType { .. } | ConvertError::UnknownType(_) => Code::DbWrongObjectType,
    ConvertError::Payload(_)
    | ConvertError::Private(_)
    | ConvertError::BadSource(_)
    | ConvertError::BadTarget(_) => {
        Code::DbCorruptPayload
    }
    ConvertError::BadOp(_) => Code::DbBadEventOp,
});

/// Parses the database representation of `object_type`.
pub fn parse_object_type(s: &str) -> Result<ObjectType, ConvertError> {
    ObjectType::parse(s).ok_or_else(|| ConvertError::UnknownType(s.to_owned()))
}

fn check_type<T: Spec>(actual: &str) -> Result<(), ConvertError> {
    let actual = parse_object_type(actual)?;
    if actual == T::TYPE {
        Ok(())
    } else {
        Err(ConvertError::WrongType {
            expected: T::TYPE,
            actual,
        })
    }
}

/// `derived` is left at its default; the caller runs [`Object::with_derived`].
impl<T: Spec> TryFrom<ObjectRow> for Object<T> {
    type Error = ConvertError;

    fn try_from(m: ObjectRow) -> Result<Self, ConvertError> {
        check_type::<T>(&m.ty)?;
        Ok(Object {
            id: m.id.into(),
            version: m.version,
            created_at: m.created_at,
            updated_at: m.updated_at,
            derived: Default::default(),
            spec: serde_json::from_value(m.payload)?,
        })
    }
}

impl<T: Spec> TryFrom<EventRow> for Event<T> {
    type Error = ConvertError;

    fn try_from(r: EventRow) -> Result<Self, ConvertError> {
        check_type::<T>(&r.object_type)?;
        if T::TYPE.is_private() {
            return Err(ConvertError::Private(T::TYPE));
        }
        let seq = r.seq;
        let object = |p: Option<Value>| serde_json::from_value(p.unwrap_or(Value::Null));
        Ok(match r.op.as_str() {
            "create" => Event::Create {
                seq,
                object: object(r.payload)?,
            },
            "update" => Event::Update {
                seq,
                object: object(r.payload)?,
            },
            "delete" => Event::Delete {
                seq,
                id: r.object_id.into(),
            },
            _ => return Err(ConvertError::BadOp(r.op)),
        })
    }
}

impl TryFrom<FieldEventRow> for FieldEvent {
    type Error = ConvertError;

    fn try_from(r: FieldEventRow) -> Result<Self, ConvertError> {
        Ok(FieldEvent {
            id: r.id,
            seq: r.seq,
            object_type: parse_object_type(&r.object_type)?,
            object_id: r.object_id,
            workspace: r.workspace.map(WorkspaceId::from),
            field: r.field,
            old: r.old,
            new: r.new,
            actor: r.actor.map(UserId::from),
            source: FieldSource::parse(&r.source).ok_or(ConvertError::BadSource(r.source))?,
            observed_at: r.observed_at,
            github_at: r.github_at,
        })
    }
}

/// Builds `events.payload` for a row: the object envelope plus spec, without `derived`. `None`
/// for private kinds, whose events carry nothing.
pub fn event_payload(row: &ObjectRow) -> Option<Value> {
    if parse_object_type(&row.ty).is_ok_and(ObjectType::is_private) {
        return None;
    }
    let mut m = match &row.payload {
        Value::Object(m) => m.clone(),
        _ => serde_json::Map::new(),
    };
    m.insert("id".into(), row.id.clone().into());
    m.insert("version".into(), row.version.into());
    m.insert(
        "created_at".into(),
        serde_json::to_value(row.created_at).unwrap_or(Value::Null),
    );
    m.insert(
        "updated_at".into(),
        serde_json::to_value(row.updated_at).unwrap_or(Value::Null),
    );
    Some(Value::Object(m))
}
