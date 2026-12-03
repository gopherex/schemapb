//! `Validate`: a Rust type checked against the schema its definition
//! declares — the `validator`-crate workflow with the whole schemapb engine
//! behind it (CEL rules, defaults, normalization, computed fields).
//!
//! `#[derive(Validate)]` (feature `derive`) implements it together with
//! [`ReflectField`]; the schema is compiled once per type, on first use.

use std::any::TypeId;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};

use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::gen::schemapb::{ErrorCode, SchemaIdentity, ValidationResult};
use crate::native::{decode, encode, fit};
use crate::reflect::{reflect_schema, ReflectField};
use crate::validator::{Invalid, Report, Severity, Validator, Violation};
use crate::value::Native;
use crate::values::Values;

/// A type whose values are validated against the schema its definition
/// declares.
pub trait Validate: Sized + 'static {
    #[doc(hidden)]
    type Model: Model;

    /// The identity of the type's schema.
    #[must_use]
    fn schema_id() -> SchemaIdentity {
        Self::validator().schema().id.clone().unwrap_or_default()
    }

    /// The compiled schema, built once per type.
    fn validator() -> &'static Validator;

    #[doc(hidden)]
    fn model(&self) -> Result<Self::Model, Invalid>;

    /// The value as field values, shaped by the schema.
    fn values(&self) -> Result<Values, Invalid> {
        self.model()?.values().map(Values::from)
    }

    /// Every error and warning, with its schema identity and structured path.
    /// An error here means the value could not be projected, not that a rule failed.
    fn validation_result(&self) -> Result<ValidationResult, Invalid> {
        let mut model = self.model()?;
        let mut values = model.values()?;
        Ok(check_model(Self::validator(), &model, &mut values))
    }

    /// Every error and warning of this value.
    #[must_use]
    fn check(&self) -> Report {
        match self.validation_result() {
            Ok(result) => Report::from_result(&result),
            Err(invalid) => invalid.report,
        }
    }

    /// `Ok` with the warnings when the value is valid, `Err` otherwise.
    fn validate(&self) -> Result<Report, Invalid> {
        self.check().into_outcome()
    }

    /// The value completed by its schema — defaults for absent fields,
    /// normalization, computed fields — when valid. Does not mutate `self`.
    fn resolved(&self) -> Result<Self, Invalid>
    where
        Self::Model: Restore<Self>,
    {
        let mut model = self.model()?;
        let mut values = model.values()?;
        let result = check_model(Self::validator(), &model, &mut values);
        if result.blocking() {
            return Err(Invalid {
                report: Report::from_result(&result),
            });
        }
        model.restore(values)
    }
}

#[doc(hidden)]
pub trait Model {
    fn values(&mut self) -> Result<crate::value::NativeStruct, Invalid>;

    fn annotate(&self, _result: &mut ValidationResult) {}
}

#[doc(hidden)]
pub trait Restore<T> {
    fn restore(self, values: crate::value::NativeStruct) -> Result<T, Invalid>;
}

fn check_model(
    validator: &Validator,
    model: &impl Model,
    values: &mut crate::value::NativeStruct,
) -> ValidationResult {
    let mut result = validator.engine().validate(values);
    result.schema.clone_from(&validator.schema().id);
    model.annotate(&mut result);
    result
}

#[doc(hidden)]
pub struct SerdeModel(crate::value::NativeStruct);

impl SerdeModel {
    pub fn new<T: Validate + Serialize>(value: &T) -> Result<Self, Invalid> {
        let Native::Struct(mut m) = encode(value).map_err(|e| encoding(&e.0))? else {
            return Err(encoding("a Validate type serializes as an object"));
        };
        fit(T::validator().schema(), &mut m);
        Ok(Self(m))
    }
}

impl Model for SerdeModel {
    fn values(&mut self) -> Result<crate::value::NativeStruct, Invalid> {
        Ok(std::mem::take(&mut self.0))
    }
}

impl<T: DeserializeOwned> Restore<T> for SerdeModel {
    fn restore(self, values: crate::value::NativeStruct) -> Result<T, Invalid> {
        decode(Native::Struct(values)).map_err(|e| encoding(&e.0))
    }
}

pub(crate) fn encoding(message: &str) -> Invalid {
    Invalid {
        report: Report {
            violations: vec![Violation {
                path: String::new(),
                code: ErrorCode::TypeMismatch,
                constraint: String::new(),
                rule_id: None,
                severity: Severity::Error,
                expected: None,
                actual: None,
                message: format!("schemapb: {message}"),
            }],
        },
    }
}

/// One compiled validator per type, generic types included (a static in a
/// generic function would be shared by every instantiation).
#[doc(hidden)]
pub fn cached<T: Validate + ReflectField>() -> &'static Validator {
    static CACHE: OnceLock<Mutex<HashMap<TypeId, &'static Validator>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    let mut map = cache.lock().unwrap_or_else(PoisonError::into_inner);
    map.entry(TypeId::of::<T>()).or_insert_with(|| {
        let schema = reflect_schema::<T>(T::schema_id())
            .unwrap_or_else(|e| panic!("schemapb: {}: {e}", std::any::type_name::<T>()));
        let validator = Validator::new(schema)
            .unwrap_or_else(|e| panic!("schemapb: {}: {e}", std::any::type_name::<T>()));
        Box::leak(Box::new(validator))
    })
}
