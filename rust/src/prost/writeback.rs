use std::collections::HashMap;

use ::prost::Message;
use num_traits::ToPrimitive;
use prost_reflect::{
    DynamicMessage, FieldDescriptor, Kind, MapKey, MessageDescriptor, ReflectMessage, Value,
};

use crate::value::{as_double, as_int, as_uint, Native, NativeStruct};

use super::{any_descriptor, project::text, wrapper, Mapping, ANY, ANY_KEY};

pub(super) fn object(
    msg: &mut DynamicMessage,
    mut values: NativeStruct,
    mapping: Mapping<'_>,
) -> Result<(), String> {
    for field in msg.descriptor().fields() {
        let Some(value) = values.remove(field.name()) else {
            continue;
        };
        if value.is_null() {
            msg.clear_field(&field);
            continue;
        }
        let previous = msg.get_field(&field);
        let value = field_value(&field, previous.as_ref(), value, mapping)
            .map_err(|error| format!("{}: {error}", field.full_name()))?;
        msg.try_set_field(&field, value).map_err(text)?;
    }
    Ok(())
}

fn field_value(
    field: &FieldDescriptor,
    previous: &Value,
    value: Native,
    mapping: Mapping<'_>,
) -> Result<Value, String> {
    let kind = field.kind();
    match (previous, value) {
        (Value::List(old), Native::List(list)) => list
            .into_iter()
            .enumerate()
            .map(|(i, value)| singular(&kind, old.get(i), value, mapping))
            .collect::<Result<_, _>>()
            .map(Value::List),
        (Value::Map(old), Native::Struct(map)) => {
            let Kind::Message(entry) = kind else {
                unreachable!("map field has an entry descriptor")
            };
            let key_kind = entry.map_entry_key_field().kind();
            let kind = entry.map_entry_value_field().kind();
            map.into_iter()
                .map(|(key, value)| {
                    let key = map_key(&key_kind, key)?;
                    let entry = singular(&kind, old.get(&key), value, mapping)?;
                    Ok((key, entry))
                })
                .collect::<Result<HashMap<_, _>, String>>()
                .map(Value::Map)
        }
        (_, value) => singular(&kind, Some(previous), value, mapping),
    }
}

fn map_key(kind: &Kind, value: String) -> Result<MapKey, String> {
    fn parse<T: std::str::FromStr>(value: &str) -> Result<T, String> {
        value
            .parse()
            .map_err(|_| format!("invalid map key {value:?}"))
    }
    Ok(match kind {
        Kind::Bool => MapKey::Bool(parse(&value)?),
        Kind::Int32 | Kind::Sint32 | Kind::Sfixed32 => MapKey::I32(parse(&value)?),
        Kind::Int64 | Kind::Sint64 | Kind::Sfixed64 => MapKey::I64(parse(&value)?),
        Kind::Uint32 | Kind::Fixed32 => MapKey::U32(parse(&value)?),
        Kind::Uint64 | Kind::Fixed64 => MapKey::U64(parse(&value)?),
        Kind::String => MapKey::String(value),
        _ => return Err(format!("invalid map key kind {kind:?}")),
    })
}

fn singular(
    kind: &Kind,
    previous: Option<&Value>,
    value: Native,
    mapping: Mapping<'_>,
) -> Result<Value, String> {
    let resolved = match (kind, value) {
        (Kind::Message(desc), value) => {
            return message(
                desc,
                previous.and_then(Value::as_message),
                value,
                mapping.nested()?,
            )
            .map(Value::Message)
        }
        (Kind::Bool, Native::Bool(v)) => Some(Value::Bool(v)),
        (Kind::String, Native::Str(v)) => Some(Value::String(v)),
        (Kind::Bytes, Native::Bytes(v)) => Some(Value::Bytes(v.into())),
        (Kind::Int32 | Kind::Sint32 | Kind::Sfixed32, v) => as_int(&v)
            .and_then(|n| i32::try_from(n).ok())
            .map(Value::I32),
        (Kind::Int64 | Kind::Sint64 | Kind::Sfixed64, v) => as_int(&v).map(Value::I64),
        (Kind::Uint32 | Kind::Fixed32, v) => as_uint(&v)
            .and_then(|n| u32::try_from(n).ok())
            .map(Value::U32),
        (Kind::Uint64 | Kind::Fixed64, v) => as_uint(&v).map(Value::U64),
        (Kind::Float, v) => as_double(&v).and_then(narrow_float).map(Value::F32),
        (Kind::Double, v) => as_double(&v).map(Value::F64),
        (Kind::Enum(en), Native::Str(name)) => en
            .get_value_by_name(&name)
            .map(|v| Value::EnumNumber(v.number())),
        (Kind::Enum(_), Native::Int(v)) => i32::try_from(v).ok().map(Value::EnumNumber),
        _ => None,
    };
    resolved.ok_or_else(|| format!("resolved value does not fit {kind:?}"))
}

// f64 is the validation representation even for floats. Narrow only when
// the value fits the proto field, with the same rounding as a proto float.
fn narrow_float(value: f64) -> Option<f32> {
    if value.is_finite() && value.abs() > f64::from(f32::MAX) {
        return None;
    }
    value.to_f32()
}

fn message(
    desc: &MessageDescriptor,
    previous: Option<&DynamicMessage>,
    value: Native,
    mapping: Mapping<'_>,
) -> Result<DynamicMessage, String> {
    let mut msg =
        if desc.parent_file().package_name() != "google.protobuf" || desc.full_name() == ANY {
            previous
                .cloned()
                .unwrap_or_else(|| DynamicMessage::new(desc.clone()))
        } else {
            DynamicMessage::new(desc.clone())
        };
    match (desc.full_name(), value) {
        ("google.protobuf.Timestamp", Native::Timestamp(v)) => {
            msg.transcode_from(&v).map_err(text)?;
        }
        ("google.protobuf.Duration", Native::Duration(v)) => {
            msg.transcode_from(&v).map_err(text)?;
        }
        ("google.protobuf.Struct", Native::Struct(v)) => {
            msg.transcode_from(&json_struct(v, mapping)?)
                .map_err(text)?;
        }
        ("google.protobuf.ListValue", Native::List(v)) => {
            msg.transcode_from(&json_list(v, mapping)?).map_err(text)?;
        }
        ("google.protobuf.Value", v) => {
            msg.transcode_from(&json_value(v, mapping)?).map_err(text)?;
        }
        ("google.protobuf.FieldMask", Native::List(v)) => {
            let paths = v
                .into_iter()
                .map(|v| match v {
                    Native::Str(s) => Ok(s),
                    _ => Err("expected FieldMask path string".to_owned()),
                })
                .collect::<Result<_, _>>()?;
            msg.transcode_from(&pbjson_types::FieldMask { paths })
                .map_err(text)?;
        }
        (ANY, Native::Struct(v)) => return any(msg, v, mapping),
        (name, v) if wrapper(name) => {
            let f = desc
                .get_field(1)
                .expect("well-known wrapper has a value field");
            let v = singular(&f.kind(), None, v, mapping)?;
            msg.try_set_field(&f, v).map_err(text)?;
        }
        (
            "google.protobuf.Timestamp"
            | "google.protobuf.Duration"
            | "google.protobuf.Struct"
            | "google.protobuf.ListValue"
            | "google.protobuf.FieldMask"
            | ANY,
            _,
        ) => {
            return Err(format!("resolved value does not fit {}", desc.full_name()));
        }
        (_, Native::Struct(v)) => object(&mut msg, v, mapping)?,
        _ => return Err(format!("resolved value does not fit {}", desc.full_name())),
    }
    Ok(msg)
}

fn any(
    msg: DynamicMessage,
    mut values: NativeStruct,
    mapping: Mapping<'_>,
) -> Result<DynamicMessage, String> {
    let mut any: pbjson_types::Any = msg.transcode_to().map_err(text)?;
    let url = match values.remove(ANY_KEY) {
        Some(Native::Str(url)) => url,
        _ => any.type_url.clone(),
    };
    let desc = msg.descriptor();
    let Some(inner) = any_descriptor(&desc, mapping.any_types, &url)? else {
        return Ok(msg);
    };
    let nested = mapping.nested()?;
    let mut inner = if url == any.type_url {
        DynamicMessage::decode(inner, std::mem::take(&mut any.value)).map_err(text)?
    } else {
        DynamicMessage::new(inner)
    };
    object(&mut inner, values, nested)?;
    any.type_url = url;
    any.value = inner.encode_to_vec().into();
    let mut result = DynamicMessage::new(desc);
    result.transcode_from(&any).map_err(text)?;
    Ok(result)
}

fn json_struct(value: NativeStruct, mapping: Mapping<'_>) -> Result<pbjson_types::Struct, String> {
    value
        .into_iter()
        .map(|(k, v)| json_value(v, mapping.nested()?).map(|v| (k, v)))
        .collect::<Result<_, _>>()
        .map(|fields| pbjson_types::Struct { fields })
}

fn json_list(value: Vec<Native>, mapping: Mapping<'_>) -> Result<pbjson_types::ListValue, String> {
    value
        .into_iter()
        .map(|v| json_value(v, mapping.nested()?))
        .collect::<Result<_, _>>()
        .map(|values| pbjson_types::ListValue { values })
}

fn json_value(value: Native, mapping: Mapping<'_>) -> Result<pbjson_types::Value, String> {
    use pbjson_types::value::Kind as J;
    let kind = match value {
        Native::Null => J::NullValue(0),
        Native::Bool(v) => J::BoolValue(v),
        Native::Str(v) => J::StringValue(v),
        Native::Struct(v) => J::StructValue(json_struct(v, mapping.nested()?)?),
        Native::List(v) => J::ListValue(json_list(v, mapping.nested()?)?),
        v => J::NumberValue(as_double(&v).ok_or_else(|| "expected JSON value".to_owned())?),
    };
    Ok(pbjson_types::Value { kind: Some(kind) })
}
