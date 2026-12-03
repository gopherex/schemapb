use prost_reflect::{DynamicMessage, FieldDescriptor, Kind, MapKey, ReflectMessage, Value};

use crate::value::{Native, NativeStruct};

use super::{any_descriptor, wrapper, ANY, ANY_KEY};

pub(super) fn object(msg: &DynamicMessage, types: &[&str]) -> Result<NativeStruct, String> {
    msg.descriptor()
        .fields()
        .filter(|f| !f.supports_presence() || msg.has_field(f))
        .map(|f| {
            let value = field(&f, msg.get_field(&f).as_ref(), types)?;
            Ok((f.name().to_owned(), value))
        })
        .collect()
}

fn field(f: &FieldDescriptor, value: &Value, types: &[&str]) -> Result<Native, String> {
    match value {
        Value::List(values) => values
            .iter()
            .map(|v| singular(&f.kind(), v, types))
            .collect::<Result<_, _>>()
            .map(Native::List),
        Value::Map(values) => {
            let Kind::Message(entry) = f.kind() else {
                unreachable!("map field has an entry descriptor")
            };
            let kind = entry.map_entry_value_field().kind();
            values
                .iter()
                .map(|(k, v)| singular(&kind, v, types).map(|v| (key(k), v)))
                .collect::<Result<_, _>>()
                .map(Native::Struct)
        }
        _ => singular(&f.kind(), value, types),
    }
}

fn key(value: &MapKey) -> String {
    match value {
        MapKey::Bool(v) => v.to_string(),
        MapKey::I32(v) => v.to_string(),
        MapKey::I64(v) => v.to_string(),
        MapKey::U32(v) => v.to_string(),
        MapKey::U64(v) => v.to_string(),
        MapKey::String(v) => v.clone(),
    }
}

fn singular(kind: &Kind, value: &Value, types: &[&str]) -> Result<Native, String> {
    Ok(match value {
        Value::Bool(v) => Native::Bool(*v),
        Value::I32(v) => Native::Int(i64::from(*v)),
        Value::I64(v) => Native::Int(*v),
        Value::U32(v) => Native::Uint(u64::from(*v)),
        Value::U64(v) => Native::Uint(*v),
        Value::F32(v) => Native::Double(f64::from(*v)),
        Value::F64(v) => Native::Double(*v),
        Value::String(v) => Native::Str(v.clone()),
        Value::Bytes(v) => Native::Bytes(v.to_vec()),
        Value::EnumNumber(v) => kind.as_enum().and_then(|e| e.get_value(*v)).map_or_else(
            || Native::Int(i64::from(*v)),
            |ev| Native::Str(ev.name().into()),
        ),
        Value::Message(v) => return message(v, types),
        Value::List(_) | Value::Map(_) => {
            unreachable!("collection values use their field descriptor")
        }
    })
}

fn message(msg: &DynamicMessage, types: &[&str]) -> Result<Native, String> {
    let descriptor = msg.descriptor();
    let value = match descriptor.full_name() {
        "google.protobuf.Timestamp" => {
            let v: prost_reflect::prost_types::Timestamp = msg.transcode_to().map_err(text)?;
            let v = v
                .try_normalize()
                .map_err(|_| "timestamp normalization overflow")?;
            Native::Timestamp(pbjson_types::Timestamp {
                seconds: v.seconds,
                nanos: v.nanos,
            })
        }
        "google.protobuf.Duration" => {
            let v: pbjson_types::Duration = msg.transcode_to().map_err(text)?;
            let nanos = i64::from(v.nanos);
            if !(-1_000_000_000..1_000_000_000).contains(&nanos)
                || (v.seconds != 0 && nanos != 0 && v.seconds.signum() != nanos.signum())
                || v.seconds
                    .checked_mul(1_000_000_000)
                    .and_then(|s| s.checked_add(nanos))
                    .is_none()
            {
                return Err("Duration outside the schemapb nanosecond range".into());
            }
            Native::Duration(v)
        }
        "google.protobuf.Struct" => {
            let v: pbjson_types::Struct = msg.transcode_to().map_err(text)?;
            json_struct(v)
        }
        "google.protobuf.Value" => json_value(msg.transcode_to().map_err(text)?),
        "google.protobuf.ListValue" => {
            let v: pbjson_types::ListValue = msg.transcode_to().map_err(text)?;
            json_list(v)
        }
        "google.protobuf.FieldMask" => {
            let mask: pbjson_types::FieldMask = msg.transcode_to().map_err(text)?;
            Native::List(mask.paths.into_iter().map(Native::Str).collect())
        }
        ANY => {
            let packed: pbjson_types::Any = msg.transcode_to().map_err(text)?;
            let mut fields =
                if let Some(inner) = any_descriptor(&descriptor, types, &packed.type_url)? {
                    object(
                        &DynamicMessage::decode(inner, packed.value).map_err(text)?,
                        types,
                    )?
                } else {
                    NativeStruct::new()
                };
            fields.insert(ANY_KEY.into(), Native::Str(packed.type_url));
            Native::Struct(fields)
        }
        name if wrapper(name) => {
            let f = descriptor
                .get_field(1)
                .expect("well-known wrapper has a value field");
            return singular(&f.kind(), &msg.get_field(&f), types);
        }
        _ => Native::Struct(object(msg, types)?),
    };
    Ok(value)
}

fn json_struct(value: pbjson_types::Struct) -> Native {
    Native::Struct(
        value
            .fields
            .into_iter()
            .map(|(k, v)| (k, json_value(v)))
            .collect(),
    )
}

fn json_list(value: pbjson_types::ListValue) -> Native {
    Native::List(value.values.into_iter().map(json_value).collect())
}

fn json_value(value: pbjson_types::Value) -> Native {
    use pbjson_types::value::Kind as J;
    match value.kind {
        None | Some(J::NullValue(_)) => Native::Null,
        Some(J::NumberValue(v)) => Native::Double(v),
        Some(J::StringValue(v)) => Native::Str(v),
        Some(J::BoolValue(v)) => Native::Bool(v),
        Some(J::StructValue(v)) => json_struct(v),
        Some(J::ListValue(v)) => json_list(v),
    }
}

pub(super) fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}
