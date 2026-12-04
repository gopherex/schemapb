//! Schema DESCRIPTOR validation, mirroring the Go reference descriptor.go.

use crate::gen::schemapb::schema::field::Kind as K;
use crate::gen::schemapb::{ErrorCode, Schema, ValidationError, ValidationResult};
use crate::value::SchemaField;

/// A malformed schema descriptor (programmatic failure, principle 5).
#[derive(Debug)]
pub struct SchemaError {
    pub result: ValidationResult,
}

impl std::fmt::Display for SchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "schemapb: invalid schema")?;
        for e in &self.result.errors {
            if e.path.is_empty() {
                write!(f, "; {}", e.message)?;
            } else {
                write!(f, "; {}: {}", e.path, e.message)?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for SchemaError {}

#[must_use]
pub fn schema_err(path: &str, msg: &str) -> ValidationError {
    ValidationError {
        path: path.to_owned(),
        code: ErrorCode::InvalidSchema.into(),
        severity: crate::gen::schemapb::schema::field::Severity::Error.into(),
        message: msg.to_owned(),
        ..Default::default()
    }
}

/// Field names are referenced by CEL expressions (when/computed/rules) and
/// by schema paths (lookup): both require identifier names. A CEL reserved
/// word is a valid name: `this` is a map, so an expression reaches the field
/// by index (`this["in"]`, `"in" in this`).
fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[must_use]
pub fn join_path(prefix: &str, name: &str) -> String {
    if !name.is_empty() && !name.contains(['.', '[', ']', '"', '\\']) {
        if prefix.is_empty() {
            name.into()
        } else {
            format!("{prefix}.{name}")
        }
    } else {
        format!(
            "{prefix}[{}]",
            serde_json::to_string(name).unwrap_or_default()
        )
    }
}

/// The schemas directly embedded in a field (not Refs).
#[must_use]
pub fn nested_schemas(f: &SchemaField) -> Vec<std::borrow::Cow<'_, Schema>> {
    use std::borrow::Cow;
    let mut out: Vec<Cow<'_, Schema>> = Vec::new();
    match f.kind.as_ref() {
        Some(K::Object(o)) => {
            if let Some(s) = o.schema.as_ref() {
                out.push(Cow::Borrowed(s));
            }
        }
        Some(K::OneOf(oo)) => out.extend(oo.variants.values().map(Cow::Borrowed)),
        Some(K::Map(mp)) => {
            if let Some(s) = mp.value_schema.as_ref() {
                out.push(Cow::Borrowed(s));
            }
            // A map value_field walks as a synthetic one-field schema, so
            // every generic traversal (descriptor checks, expression/
            // pattern/ref walkers, def hoisting) sees inside it.
            if let Some(vf) = mp.value_field.as_ref() {
                out.push(Cow::Owned(Schema {
                    fields: vec![vf.as_ref().clone()],
                    ..Default::default()
                }));
            }
            // The key_field walks the same way: its patterns and rules compile.
            if let Some(kf) = mp.key_field.as_ref() {
                out.push(Cow::Owned(Schema {
                    fields: vec![kf.as_ref().clone()],
                    ..Default::default()
                }));
            }
        }
        Some(K::List(l)) => {
            for it in &l.items {
                out.extend(nested_schemas(it));
            }
        }
        _ => {}
    }
    out
}

/// Structural well-formedness of the descriptor (empty = fine).
#[must_use]
pub fn check_descriptor(s: &Schema) -> Vec<ValidationError> {
    let mut errs = Vec::new();
    if s.id.as_ref().is_none_or(|id| id.name.is_empty()) {
        errs.push(schema_err("id.name", "schema identity name is required"));
    }
    errs.extend(check_fields(&s.fields, ""));
    for (name, def) in &s.defs {
        errs.extend(check_fields(&def.fields, &format!("$defs.{name}")));
    }
    errs.extend(check_ref_targets(&s.fields, s, ""));
    for (name, def) in &s.defs {
        errs.extend(check_ref_targets(&def.fields, s, &format!("$defs.{name}")));
    }
    errs
}

#[allow(clippy::too_many_lines)] // flat exhaustive descriptor checks per kind
fn check_fields(fields: &[SchemaField], prefix: &str) -> Vec<ValidationError> {
    let mut errs = check_mask_links(fields, prefix);
    let mut seen = std::collections::HashSet::new();
    for f in fields {
        let path = join_path(prefix, &f.name);
        let object_default = match f.kind.as_ref() {
            Some(K::Object(o)) => o.default.as_ref(),
            Some(K::Ref(r)) => r.default.as_ref(),
            _ => None,
        };
        if let Some(default) = object_default {
            if !default.fields.is_empty() {
                errs.push(schema_err(&path, "object default must be empty"));
            }
            if f.immutable {
                errs.push(schema_err(&path, "object default cannot be immutable"));
            }
        }

        if f.name.is_empty() {
            errs.push(schema_err(prefix, "field name is required"));
            continue;
        }
        if !is_identifier(&f.name) {
            errs.push(schema_err(
                &path,
                "field name must be an identifier ([A-Za-z_][A-Za-z0-9_]*)",
            ));
        }
        if !seen.insert(f.name.clone()) {
            errs.push(schema_err(&path, "duplicate field name"));
        }
        let Some(kind) = f.kind.as_ref() else {
            errs.push(schema_err(&path, "field kind is required"));
            continue;
        };
        for (i, r) in f.rules.iter().enumerate() {
            if r.expr.is_empty() {
                errs.push(schema_err(&path, &format!("rule[{i}]: empty expression")));
            }
        }
        match kind {
            K::Computed(c) if c.expr.is_empty() => {
                errs.push(schema_err(&path, "computed field: empty expression"));
            }
            K::OneOf(oo) => {
                if oo.discriminator.is_empty() {
                    errs.push(schema_err(&path, "oneof field: discriminator is required"));
                }
                if oo.variants.is_empty() {
                    errs.push(schema_err(
                        &path,
                        "oneof field: at least one variant is required",
                    ));
                }
            }
            K::Ref(r) if r.target.is_none() => {
                errs.push(schema_err(&path, "ref field: target is required"));
            }
            K::List(l) => {
                if l.items.is_empty() {
                    errs.push(schema_err(
                        &path,
                        "list field: at least one item definition is required",
                    ));
                }
                if l.items.len() > 1
                    && (l.min_items.is_some()
                        || l.max_items.is_some()
                        || l.unique
                        || l.count_expr.as_deref().is_some_and(|s| !s.is_empty()))
                {
                    errs.push(schema_err(
                        &path,
                        "tuple list (multiple item definitions) cannot combine with min_items/max_items/unique/count_expr",
                    ));
                }
            }
            K::Choice(ch) => {
                if !ch.open
                    && ch.options.is_empty()
                    && ch.options_expr.as_deref().unwrap_or("").is_empty()
                {
                    errs.push(schema_err(
                        &path,
                        "choice field: a closed choice requires options or options_expr",
                    ));
                }
                for (i, o) in ch.options.iter().enumerate() {
                    if o.value.is_none() {
                        errs.push(schema_err(
                            &path,
                            &format!("choice option[{i}]: value is required"),
                        ));
                    }
                }
            }
            K::Map(mp) => {
                if let (Some(min), Some(max)) = (mp.min_entries, mp.max_entries) {
                    if min > max {
                        errs.push(schema_err(
                            &path,
                            "map field: min_entries must be <= max_entries",
                        ));
                    }
                }
                if mp.value_schema.is_some() && mp.value_field.is_some() {
                    errs.push(schema_err(
                        &path,
                        "map field: value_schema and value_field are mutually exclusive",
                    ));
                }
                if let Some(kf) = mp.key_field.as_ref() {
                    if !matches!(
                        kf.kind,
                        Some(
                            K::String(_)
                                | K::Choice(_)
                                | K::Int32(_)
                                | K::Int64(_)
                                | K::Uint32(_)
                                | K::Uint64(_)
                                | K::Bool(_)
                        )
                    ) {
                        errs.push(schema_err(
                            &path,
                            "map field: key_field kind must be string, choice, int32, int64, \
                             uint32, uint64 or bool",
                        ));
                    }
                }
            }
            _ => {}
        }
        for child in nested_schemas(f) {
            errs.extend(check_fields(&child.fields, &path));
        }
    }
    errs
}

fn check_ref_targets(fields: &[SchemaField], root: &Schema, prefix: &str) -> Vec<ValidationError> {
    use crate::gen::schemapb::schema::field::r#ref::Target;
    let mut errs = Vec::new();
    for f in fields {
        let path = join_path(prefix, &f.name);
        if let Some(K::Ref(r)) = f.kind.as_ref() {
            if let Some(Target::Name(name)) = r.target.as_ref() {
                if !name.is_empty() && !root.defs.contains_key(name) {
                    errs.push(schema_err(
                        &path,
                        &format!("ref {name:?} is not defined in schema defs"),
                    ));
                }
            }
        }
        if let Some(K::List(l)) = f.kind.as_ref() {
            errs.extend(check_ref_targets(&l.items, root, &format!("{path}[]")));
            continue;
        }
        for child in nested_schemas(f) {
            errs.extend(check_ref_targets(&child.fields, root, &path));
        }
    }
    errs
}

fn mutates_mask(f: &SchemaField) -> bool {
    f.when.as_ref().is_some_and(|s| !s.is_empty())
        || f.normalize.as_ref().is_some_and(|s| !s.is_empty())
        || matches!(f.kind, Some(K::Computed(_)))
        || f.immutable
}

fn check_mask_links(fields: &[SchemaField], prefix: &str) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    let mut targets = std::collections::HashSet::new();
    for mask in fields {
        let Some(name) = &mask.mask_of else { continue };
        let path = join_path(prefix, &mask.name);
        let target = fields.iter().find(|other| other.name == *name);
        let items = match &mask.kind {
            Some(K::List(list)) => list.items.as_slice(),
            _ => &[],
        };
        if !matches!(items, [item] if matches!(item.kind, Some(K::String(_))) && !mutates_mask(item))
            || mutates_mask(mask)
        {
            errors.push(schema_err(
                &path,
                "mask_of requires a stable list of strings",
            ));
        } else if !target.is_some_and(|f| matches!(f.kind, Some(K::Object(_) | K::Ref(_)))) {
            errors.push(schema_err(&path, "mask_of must name a sibling object"));
        } else if !targets.insert(name) {
            errors.push(schema_err(&path, "only one mask may name a target"));
        }
    }
    errors
}
