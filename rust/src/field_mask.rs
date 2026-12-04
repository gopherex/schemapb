//! Per-object field-mask projection; does not modify the input or the compiled schema.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use crate::compute::ref_def_key;
use crate::descriptor::join_path;
use crate::gen::schemapb::schema::field::{Json, Kind, Object, Severity};
use crate::gen::schemapb::{ErrorCode, Schema, ValidationError};
use crate::messages::render_message;
use crate::validate::read_map_key;
use crate::value::{Native, NativeStruct, SchemaField};

type Defs = HashMap<String, Schema>;

struct Segment {
    name: String,
    quoted: bool,
}

fn parse_path(mut input: &str) -> Option<Vec<Segment>> {
    let mut path = Vec::new();
    if input.is_empty() {
        return None;
    }
    loop {
        let segment = if let Some(body) = input.strip_prefix('`') {
            let mut end = None;
            let mut escaped = false;
            let mut name = String::new();
            for (offset, ch) in body.char_indices() {
                if escaped {
                    if ch != '\\' && ch != '`' {
                        return None;
                    }
                    name.push(ch);
                    escaped = false;
                } else if ch == '`' {
                    end = Some(offset + 1);
                    break;
                } else if ch == '\\' {
                    escaped = true;
                } else {
                    name.push(ch);
                }
            }
            input = &body[end?..];
            Segment { name, quoted: true }
        } else {
            let end = input.find('.').unwrap_or(input.len());
            let name = &input[..end];
            let mut bytes = name.bytes();
            if !bytes
                .next()
                .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
                || !bytes.all(|b| b == b'_' || b.is_ascii_alphanumeric())
            {
                return None;
            }
            input = &input[end..];
            Segment {
                name: name.to_owned(),
                quoted: false,
            }
        };
        if path.len() == 100 {
            return None;
        }
        path.push(segment);
        if input.is_empty() {
            return Some(path);
        }
        input = input.strip_prefix('.')?;
        if input.is_empty() {
            return None;
        }
    }
}

struct Node<'a> {
    field: Cow<'a, SchemaField>,
    whole: bool,
    children: BTreeMap<String, Self>,
}

impl<'a> Node<'a> {
    const fn new(field: Cow<'a, SchemaField>) -> Self {
        Self {
            field,
            whole: false,
            children: BTreeMap::new(),
        }
    }
}

fn object_schema<'a>(field: &'a SchemaField, defs: &'a Defs) -> Option<&'a Schema> {
    match field.kind.as_ref()? {
        Kind::Object(v) => v.schema.as_ref(),
        Kind::Ref(v) => defs.get(&ref_def_key(v)),
        _ => None,
    }
}

fn child_field<'a>(
    field: &'a SchemaField,
    segment: &Segment,
    defs: &'a Defs,
) -> Option<Cow<'a, SchemaField>> {
    if let Some(Kind::Map(map)) = field.kind.as_ref() {
        if let Some(key) = map.key_field.as_ref() {
            read_map_key(key, &segment.name)?;
        }
        return Some(map.value_field.as_ref().map_or_else(
            || {
                Cow::Owned(map.value_schema.as_ref().map_or_else(
                    || opaque(&segment.name),
                    |schema| object(&segment.name, schema.clone(), false, false),
                ))
            },
            |field| Cow::Borrowed(field.as_ref()),
        ));
    }
    if segment.quoted {
        return None;
    }
    object_schema(field, defs)?
        .fields
        .iter()
        .find(|f| f.name == segment.name)
        .map(Cow::Borrowed)
}

fn mask_for<'a>(
    field: &'a SchemaField,
    value: Option<&Native>,
    defs: &'a Defs,
) -> Option<Node<'a>> {
    let Native::List(paths) = value? else {
        return None;
    };
    if paths.is_empty() {
        return None;
    }
    let mut root = Node::new(Cow::Borrowed(field));
    if matches!(paths.as_slice(), [Native::Str(path)] if path == "*") {
        root.whole = true;
        return Some(root);
    }
    for path in paths {
        let Native::Str(path) = path else { return None };
        let mut node = &mut root;
        for segment in parse_path(path)? {
            // The map entry wrapper is owned. Descendants of wrappers (a map
            // value schema) borrow from the original map, not the trie.
            let f = match &node.field {
                Cow::Borrowed(original) => child_field(original, &segment, defs)?,
                Cow::Owned(wrapper) => {
                    Cow::Owned(child_field(wrapper, &segment, defs)?.into_owned())
                }
            };
            node = node
                .children
                .entry(segment.name)
                .or_insert_with(|| Node::new(f));
        }
        node.whole = true;
    }
    Some(root)
}

fn object(name: &str, schema: Schema, required: bool, secret: bool) -> SchemaField {
    SchemaField {
        name: name.to_owned(),
        required,
        secret,
        kind: Some(Kind::Object(Object {
            schema: Some(schema),
            default: None,
        })),
        ..Default::default()
    }
}

fn opaque(name: &str) -> SchemaField {
    SchemaField {
        name: name.to_owned(),
        nullable: true,
        kind: Some(Kind::Json(Json::default())),
        ..Default::default()
    }
}

fn failure(path: String, code: ErrorCode, constraint: &str) -> ValidationError {
    ValidationError {
        path,
        code: code.into(),
        constraint: constraint.to_owned(),
        message: render_message(code, None, None),
        severity: Severity::Error.into(),
        ..Default::default()
    }
}

struct Projection<'a> {
    defs: &'a Defs,
    errors: Vec<ValidationError>,
}

impl Projection<'_> {
    fn field(
        &mut self,
        node: &Node<'_>,
        name: &str,
        path: &str,
        value: Option<&Native>,
        resource: bool,
    ) -> SchemaField {
        if node.whole {
            if resource && value.and_then(Native::as_struct).is_none() {
                return object(
                    name,
                    Schema::default(),
                    node.field.required,
                    node.field.secret,
                );
            }
            if value.is_none() && !resource {
                if node.field.required {
                    self.errors.push(failure(
                        path.to_owned(),
                        ErrorCode::RequiredMissing,
                        "required",
                    ));
                }
                return opaque(name);
            }
            let mut field = node.field.as_ref().clone();
            name.clone_into(&mut field.name);
            return field;
        }
        let scope = value.and_then(Native::as_struct);
        let fields = if scope.is_some() || (!resource && value.is_none()) {
            node.children
                .iter()
                .map(|(key, child)| {
                    self.field(
                        child,
                        key,
                        &join_path(path, key),
                        scope.and_then(|v| v.get(key)),
                        false,
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        object(
            name,
            Schema {
                fields,
                coerce: object_schema(&node.field, self.defs).is_some_and(|s| s.coerce),
                ..Default::default()
            },
            resource && node.field.required,
            node.field.secret,
        )
    }
}

pub fn masked_fields<'a>(
    fields: &'a [SchemaField],
    scope: &NativeStruct,
    prefix: &str,
    defs: &Defs,
) -> (Cow<'a, [SchemaField]>, Vec<ValidationError>) {
    let mut projected = Cow::Borrowed(fields);
    let mut projection = Projection {
        defs,
        errors: Vec::new(),
    };
    for (i, mask) in fields.iter().enumerate() {
        let Some(target_name) = &mask.mask_of else {
            continue;
        };
        let Some((j, target)) = fields
            .iter()
            .enumerate()
            .find(|(_, f)| f.name == *target_name)
        else {
            continue;
        };
        if let Some(node) = mask_for(target, scope.get(&mask.name), defs) {
            projected.to_mut()[j] = projection.field(
                &node,
                target_name,
                &join_path(prefix, target_name),
                scope.get(target_name),
                true,
            );
        } else {
            projection.errors.push(failure(
                join_path(prefix, &mask.name),
                ErrorCode::InvalidFieldMask,
                "mask_of",
            ));
            let fields = projected.to_mut();
            fields[i] = opaque(&mask.name);
            fields[j] = opaque(target_name);
        }
    }
    (projected, projection.errors)
}
