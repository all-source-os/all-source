//! Tolerant reading of a projected task row (ADR-024 §3).

use std::fmt;

use serde_json::Value;

use super::{
    error::ChronError,
    task::{Confidence, Level, LinkKind, Task, TaskType},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReadField {
    TaskType,
    Level,
    Confidence,
    LinkKind,
}

/// An enum value this build does not know, read as a fallback.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReadWarning {
    pub field: ReadField,
    pub raw: String,
}

impl fmt::Display for ReadWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, fallback) = match self.field {
            ReadField::TaskType => ("task_type", "epic"),
            ReadField::Level => ("level", "absent"),
            ReadField::Confidence => ("confidence", "absent"),
            ReadField::LinkKind => ("link kind", "other"),
        };
        write!(
            f,
            "unknown {name} {:?} read as {fallback}; a newer cn wrote it",
            self.raw
        )
    }
}

/// Reads one projected row. Unknown `task_type`, `level`, `confidence` and link
/// `kind` strings fall back and produce a warning; anything else that does not
/// deserialize fails with the row's id.
pub fn read_task(row: &Value) -> Result<(Task, Vec<ReadWarning>), ChronError> {
    let id = row
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("<no id>")
        .to_string();
    let malformed = |reason: String| ChronError::MalformedRow {
        id: id.clone(),
        reason,
    };

    let mut row = row.clone();
    let obj = row
        .as_object_mut()
        .ok_or_else(|| malformed("not a JSON object".to_string()))?;
    let mut warnings = Vec::new();

    for raw_key in ["task_type_raw", "level_raw", "confidence_raw"] {
        obj.remove(raw_key);
    }

    if let Some(Value::String(s)) = obj.get("task_type") {
        let raw = s.clone();
        let resolved = match raw.parse::<TaskType>() {
            Ok(known) => known,
            Err(_) => {
                obj.insert("task_type_raw".into(), Value::String(raw.clone()));
                warnings.push(ReadWarning {
                    field: ReadField::TaskType,
                    raw,
                });
                TaskType::Epic
            }
        };
        obj.insert("task_type".into(), Value::String(resolved.to_string()));
    }

    absent_if_unknown(obj, ReadField::Level, &mut warnings, |s| {
        Level::parse(s).is_some()
    });
    absent_if_unknown(obj, ReadField::Confidence, &mut warnings, |s| {
        Confidence::parse(s).is_some()
    });

    let task = serde_json::from_value::<Task>(row).map_err(|e| malformed(e.to_string()))?;

    warnings.extend(task.links.iter().filter_map(|link| match &link.kind {
        LinkKind::Other(raw) => Some(ReadWarning {
            field: ReadField::LinkKind,
            raw: raw.clone(),
        }),
        _ => None,
    }));

    Ok((task, warnings))
}

fn absent_if_unknown(
    obj: &mut serde_json::Map<String, Value>,
    field: ReadField,
    warnings: &mut Vec<ReadWarning>,
    known: impl Fn(&str) -> bool,
) {
    let (key, raw_key) = match field {
        ReadField::Level => ("level", "level_raw"),
        ReadField::Confidence => ("confidence", "confidence_raw"),
        ReadField::TaskType | ReadField::LinkKind => return,
    };
    if let Some(Value::String(s)) = obj.get(key)
        && !known(s)
    {
        let raw = s.clone();
        obj.insert(key.into(), Value::Null);
        obj.insert(raw_key.into(), Value::String(raw.clone()));
        warnings.push(ReadWarning { field, raw });
    }
}

#[cfg(test)]
#[path = "tolerant_tests.rs"]
mod tests;
