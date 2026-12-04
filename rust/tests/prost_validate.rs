//! Validate an ordinary prost type with no serde implementations.
#![cfg(feature = "prost")]

use std::sync::OnceLock;

use prost::Message;
use prost_reflect::prost_types::{DescriptorProto, FieldDescriptorProto, FileDescriptorProto};
use prost_reflect::{DescriptorPool, MessageDescriptor};
use schemapb::gen::schemapb::{ErrorCode, SchemaIdentity};
use schemapb::prost::ProstModel;
use schemapb::{Invalid, Validate, Validator};

#[derive(Clone, PartialEq, Message)]
struct UserId {
    #[prost(bytes = "bytes", tag = "1")]
    value: prost::bytes::Bytes,
}

fn descriptor() -> MessageDescriptor {
    use prost_reflect::prost_types::field_descriptor_proto::{Label, Type};
    static POOL: OnceLock<DescriptorPool> = OnceLock::new();
    POOL.get_or_init(|| {
        DescriptorPool::from_file_descriptor_set(prost_reflect::prost_types::FileDescriptorSet {
            file: vec![FileDescriptorProto {
                name: Some("identity.proto".into()),
                package: Some("identity".into()),
                syntax: Some("proto3".into()),
                message_type: vec![DescriptorProto {
                    name: Some("UserId".into()),
                    field: vec![FieldDescriptorProto {
                        name: Some("value".into()),
                        number: Some(1),
                        label: Some(Label::Optional.into()),
                        r#type: Some(Type::Bytes.into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        })
        .unwrap()
    })
    .get_message_by_name("identity.UserId")
    .unwrap()
}

impl Validate for UserId {
    type Model = ProstModel;

    fn validator() -> &'static Validator {
        static VALIDATOR: OnceLock<Validator> = OnceLock::new();
        VALIDATOR.get_or_init(|| {
            Validator::from_json(
                r#"{
            "id":{"namespace":"identity","name":"UserId"},
            "fields":[{"name":"value","bytes":{"len":"16"}}]
        }"#,
            )
            .unwrap()
        })
    }

    fn model(&self) -> Result<Self::Model, Invalid> {
        ProstModel::new(self, descriptor(), &[])
    }
}

#[test]
fn implicit_empty_bytes_are_checked_and_report_the_field_number() {
    let id = UserId::default();
    let result = id.validation_result().unwrap();
    assert_eq!(
        result.schema,
        Some(SchemaIdentity {
            namespace: "identity".into(),
            name: "UserId".into(),
            ..Default::default()
        })
    );
    assert_eq!(result.errors.len(), 1);
    let error = &result.errors[0];
    assert_eq!(error.code, ErrorCode::LenMismatch as i32);
    assert_eq!(error.path_segments[0].field_number, Some(1));
    assert!(id.validate().is_err());
    assert!(id.resolved().is_err());
}

#[test]
fn a_prost_value_can_resolve_without_serde() {
    let id = UserId {
        value: prost::bytes::Bytes::from_static(b"0123456789abcdef"),
    };
    assert!(id.validate().unwrap().is_valid());
    assert_eq!(id.resolved().unwrap(), id);
}

#[test]
fn the_catalog_links_only_reachable_recursive_definitions() {
    use schemapb::gen::schemapb::{
        schema::field::{r#ref::Target, Kind, Ref},
        schema::Field,
        Schema,
    };
    use std::collections::HashMap;

    let schema = |name: &str, target: &str| Schema {
        id: Some(SchemaIdentity {
            name: name.into(),
            ..Default::default()
        }),
        fields: vec![Field {
            name: "child".into(),
            kind: Some(Kind::Ref(Ref {
                target: Some(Target::Name(target.into())),
                ..Default::default()
            })),
            ..Default::default()
        }],
        ..Default::default()
    };
    let catalog = Schema {
        defs: HashMap::from([
            ("Root".into(), schema("Root", "Child")),
            ("Child".into(), schema("Child", "Child")),
            ("Unreachable".into(), schema("Unreachable", "Missing")),
        ]),
        ..Default::default()
    };
    let raw = catalog.encode_to_vec().leak();
    let validator = schemapb::prost::compile_catalog(raw, "Root");
    assert_eq!(validator.schema().defs.len(), 1);
    assert_eq!(validator.schema().defs["Child"], catalog.defs["Child"]);
}
