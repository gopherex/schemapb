use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use ::prost::Message;

use crate::gen::schemapb::schema::{
    field::{r#ref::Target, Kind},
    Field,
};
use crate::gen::schemapb::Schema;
use crate::Validator;

// An internal catalog record, never visible to the validator or a renderer.
const LINK_NAMESPACE: &str = "\0schemapb-catalog";

type Definitions = HashMap<String, Schema>;
type Catalogs = HashMap<(usize, usize), Arc<Definitions>>;

/// Compiles the root and its reachable definitions from the shared binary catalog.
/// Invalid data here is a generator/runtime mismatch, just as with `compile`.
#[doc(hidden)]
#[must_use]
pub fn compile_catalog(raw: &'static [u8], name: &str) -> Validator {
    let catalog = definitions(raw);
    let root = lookup(&catalog, name);
    let mut link = Link {
        catalog: &catalog,
        defs: HashMap::new(),
        inline: HashSet::new(),
    };
    let mut root = root.clone();
    let mut pending = Vec::new();
    link.expand_fields(&mut root.fields, &mut pending);
    while let Some(name) = pending.pop() {
        if !link.defs.contains_key(&name) {
            let mut definition = lookup(&catalog, &name).clone();
            link.expand_fields(&mut definition.fields, &mut pending);
            link.defs.insert(name, definition);
        }
    }
    root.defs = link.defs;
    Validator::new(root).expect("compile generated schemapb schema")
}

fn definitions(raw: &'static [u8]) -> Arc<Definitions> {
    static CATALOGS: OnceLock<Mutex<Catalogs>> = OnceLock::new();
    let catalogs = CATALOGS.get_or_init(Mutex::default);
    // The bytes have static lifetime; their address and length never change.
    let key = (raw.as_ptr() as usize, raw.len());
    if let Some(catalog) = catalogs
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&key)
    {
        return Arc::clone(catalog);
    }
    let decoded = Schema::decode(raw).expect("decode generated schemapb catalog");
    Arc::clone(
        catalogs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key)
            .or_insert_with(|| Arc::new(decoded.defs)),
    )
}

fn lookup<'a>(catalog: &'a Definitions, name: &str) -> &'a Schema {
    catalog
        .get(name)
        .unwrap_or_else(|| panic!("schemapb catalog has no definition for {name}"))
}

struct Link<'a> {
    catalog: &'a Definitions,
    defs: Definitions,
    inline: HashSet<String>,
}

impl Link<'_> {
    fn expand_fields(&mut self, fields: &mut [Field], pending: &mut Vec<String>) {
        for field in fields {
            match &mut field.kind {
                Some(Kind::Ref(reference)) => {
                    if let Some(Target::Name(name)) = &reference.target {
                        pending.push(name.clone());
                    }
                }
                Some(Kind::Object(object)) => {
                    if let Some(schema) = &mut object.schema {
                        self.expand_fields(&mut schema.fields, pending);
                    }
                }
                Some(Kind::OneOf(union)) => {
                    for schema in union.variants.values_mut() {
                        self.expand_variant(schema, pending);
                    }
                }
                Some(Kind::Map(map)) => {
                    if let Some(schema) = &mut map.value_schema {
                        self.expand_fields(&mut schema.fields, pending);
                    }
                    for child in [&mut map.key_field, &mut map.value_field]
                        .into_iter()
                        .flatten()
                    {
                        self.expand_fields(std::slice::from_mut(child.as_mut()), pending);
                    }
                }
                Some(Kind::List(list)) => self.expand_fields(&mut list.items, pending),
                _ => {}
            }
        }
    }

    fn expand_variant(&mut self, schema: &mut Schema, pending: &mut Vec<String>) {
        if let Some(id) = schema
            .id
            .as_ref()
            .filter(|id| id.namespace == LINK_NAMESPACE)
        {
            let name = id.name.clone();
            assert!(
                self.inline.insert(name.clone()),
                "recursive inline catalog variant {name}"
            );
            schema.clone_from(lookup(self.catalog, &name));
            self.expand_fields(&mut schema.fields, pending);
            self.inline.remove(&name);
        } else {
            self.expand_fields(&mut schema.fields, pending);
        }
    }
}
