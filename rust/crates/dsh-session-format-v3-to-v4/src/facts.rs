//! Historical child identity reduced to the fields a parent's catalog needs. Port of
//! `packages/session/session-format-v3-to-v4/src/facts.ts`.

use crate::migration::catalog_fact;
use dsh_session_format_v2_to_v3::value::{refuse, string, Check, Object};
use serde_json::Value;

/// Supplemental evidence of one historical child: its identity and its own descriptor.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildSource {
    /// Child Session id.
    pub child_id: String,
    /// Child creation time in epoch milliseconds.
    pub child_created_at: u64,
    /// Number of `subagent/descriptor` events after the child's inherited cut.
    pub descriptor_count: u64,
    /// The first such descriptor payload, or `null`.
    pub descriptor: Value,
    /// The child's stored generation, named in diagnostics.
    pub source_path: Option<String>,
}

impl ChildSource {
    /// Evidence for a child whose artifact could not be read or described.
    /// @param child_id - child Session id from its listed header.
    /// @param child_created_at - child creation time from its listed header.
    /// @param source_path - the child's stored generation.
    /// @returns evidence without a descriptor.
    pub fn unavailable(child_id: String, child_created_at: u64, source_path: String) -> Self {
        Self { child_id, child_created_at, descriptor_count: 0, descriptor: Value::Null, source_path: Some(source_path) }
    }

    /// `childCatalogSubject`: the child and its stored location in a diagnostic.
    /// @returns the subject text.
    pub fn subject(&self) -> String {
        match &self.source_path {
            Some(path) => format!("Session {} (raw log: {path})", self.child_id),
            None => format!("Session {}", self.child_id),
        }
    }
}

/// `historicalChildCatalogSource`: collect a child's own descriptor.
/// @param header - the restored child header fields (`origin`, `parentSession`, `id`, `createdAt`).
/// @param descriptors - payloads of the child's `subagent/descriptor` events after its inherited cut.
/// @param source_path - the child's stored generation.
/// @returns the evidence, or the refusal of invalid discovery fields.
pub fn historical_child_catalog_source(header: &Object, descriptors: &[Value], source_path: &str) -> Check<ChildSource> {
    if string(header.get("origin")) != Some("subagent") || !header.contains_key("parentSession") {
        return refuse("catalog migration requires a subagent child with a direct parent");
    }
    let source = ChildSource {
        child_id: string(header.get("id")).unwrap_or_default().to_owned(),
        child_created_at: header.get("createdAt").and_then(Value::as_u64).unwrap_or_default(),
        descriptor_count: descriptors.len() as u64,
        descriptor: descriptors.first().cloned().unwrap_or(Value::Null),
        source_path: Some(source_path.to_owned()),
    };
    child_catalog_fact(&source)?;
    Ok(source)
}

/// `childCatalogFact`: interpret only the discovery fields of known historical descriptors.
/// @param source - child evidence.
/// @returns a catalog fact, or `None` without exactly one supported own descriptor.
pub fn child_catalog_fact(source: &ChildSource) -> Check<Option<Object>> {
    let Some(descriptor) = source.descriptor.as_object() else { return Ok(None) };
    let version = descriptor.get("version").and_then(Value::as_f64);
    if source.descriptor_count != 1 || !matches!(version, Some(1.0 | 2.0 | 3.0)) {
        return Ok(None);
    }
    let subject = source.subject();
    if !descriptor.get("provider").is_some_and(Value::is_string) {
        return refuse(format!("{subject} has an invalid subagent descriptor provider"));
    }
    let mode = descriptor.get("mode");
    if version != Some(1.0) && !matches!(mode.and_then(Value::as_str), Some("continuable" | "one-shot")) {
        return refuse(format!("{subject} has an invalid subagent descriptor mode"));
    }
    let mut fact = Object::new();
    fact.insert("version".into(), Value::from(0));
    fact.insert("childId".into(), Value::from(source.child_id.clone()));
    fact.insert("childCreatedAt".into(), Value::from(source.child_created_at));
    // V1 described only continuable children and carried no mode field.
    let mode = if version == Some(1.0) { Value::from("continuable") } else { mode.cloned().unwrap_or(Value::Null) };
    fact.insert("mode".into(), mode);
    if let Some(label) = descriptor.get("label") {
        fact.insert("label".into(), label.clone());
    }
    let fact = Value::Object(fact);
    catalog_fact(Some(&fact), &subject)?;
    let Value::Object(fact) = fact else { return Ok(None) };
    Ok(Some(fact))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn source(descriptor: Value) -> ChildSource {
        ChildSource { child_id: "c".into(), child_created_at: 5, descriptor_count: 1, descriptor, source_path: None }
    }

    #[test]
    fn a_v1_descriptor_describes_a_continuable_child() {
        let fact = child_catalog_fact(&source(json!({"version":1,"provider":"p","label":"scout"}))).unwrap().unwrap();
        assert_eq!(Value::Object(fact), json!({"version":0,"childId":"c","childCreatedAt":5,"mode":"continuable","label":"scout"}));
    }

    #[test]
    fn unknown_descriptors_give_no_fact_and_bad_modes_refuse() {
        assert_eq!(child_catalog_fact(&source(json!({"version":9}))).unwrap(), None);
        let error = child_catalog_fact(&source(json!({"version":2,"provider":"p","mode":"x"}))).unwrap_err();
        assert_eq!(error.message, "Session c has an invalid subagent descriptor mode");
    }
}
