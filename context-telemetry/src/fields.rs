//! Shared field names and flat, owned tracing values.

use std::{
    collections::BTreeMap,
    fmt,
};

use serde::Serialize;
use tracing::field::{
    Field as TracingField,
    Value,
    Visit,
};

pub const HOST: &str = "host";
pub const REQUEST: &str = "request";
pub const TENANT: &str = "tenant";
pub const GRAPH: &str = "graph";
pub const COMMAND: &str = "command";
pub const SEQUENCE: &str = "sequence";
pub const SEQUENCES: &str = "sequences";
pub const CHARS: &str = "chars";
pub const WIDTH: &str = "width";
pub const BYTES: &str = "bytes";
pub const MS: &str = "ms";
pub const OK: &str = "ok";
pub const GENERATION: &str = "generation";
pub const POSITION: &str = "position";
pub const DECISION: &str = "decision";
pub const REASON: &str = "reason";
pub const ETA_MS: &str = "eta_ms";
pub const ACTION: &str = "action";
pub const MODE: &str = "mode";
pub const PHASE: &str = "phase";
pub const PID: &str = "pid";
pub const VERSION: &str = "version";
pub const ATTEMPT: &str = "attempt";
pub const SOCKET: &str = "socket";
pub const PATH: &str = "path";
pub const ERROR: &str = "error";

pub type Fields = BTreeMap<&'static str, Field>;

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Field {
    U64(u64),
    I64(i64),
    U128(u128),
    I128(i128),
    F64(f64),
    Bool(bool),
    Str(String),
    Debug(String),
}

impl Field {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(value) => Some(value),
            _ => None,
        }
    }
}

/// A flat signal field. Encode enums as strings and parse them from `Field::as_str`.
pub trait FieldValue: Sized {
    fn as_value(&self) -> impl Value + '_;
    fn parse(field: &Field) -> Option<Self>;

    /// Decode a field that may not have been recorded.
    fn decode(field: Option<&Field>) -> Option<Self> {
        Self::parse(field?)
    }
}

impl<T: FieldValue> FieldValue for Option<T> {
    fn as_value(&self) -> impl Value + '_ {
        self.as_ref().map(T::as_value)
    }

    fn parse(field: &Field) -> Option<Self> {
        T::parse(field).map(Some)
    }

    fn decode(field: Option<&Field>) -> Option<Self> {
        match field {
            Some(field) => Self::parse(field),
            None => Some(None),
        }
    }
}

macro_rules! direct_value {
    ($ty:ty, $variant:ident) => {
        impl FieldValue for $ty {
            fn as_value(&self) -> impl Value {
                *self
            }

            fn parse(field: &Field) -> Option<Self> {
                match field {
                    Field::$variant(value) => Some(*value),
                    _ => None,
                }
            }
        }
    };
}

direct_value!(u64, U64);
direct_value!(i64, I64);
direct_value!(u128, U128);
direct_value!(i128, I128);
direct_value!(f64, F64);
direct_value!(bool, Bool);

macro_rules! narrow_value {
    ($ty:ty, $variant:ident) => {
        impl FieldValue for $ty {
            fn as_value(&self) -> impl Value {
                *self
            }

            fn parse(field: &Field) -> Option<Self> {
                match field {
                    Field::$variant(value) => Self::try_from(*value).ok(),
                    _ => None,
                }
            }
        }
    };
}

narrow_value!(usize, U64);
narrow_value!(u32, U64);
narrow_value!(u16, U64);
narrow_value!(u8, U64);
narrow_value!(isize, I64);
narrow_value!(i32, I64);
narrow_value!(i16, I64);
narrow_value!(i8, I64);

impl FieldValue for String {
    fn as_value(&self) -> impl Value + '_ {
        self.as_str()
    }

    fn parse(field: &Field) -> Option<Self> {
        Some(field.as_str()?.to_owned())
    }
}

#[derive(Default)]
pub(crate) struct FieldVisitor(pub Fields);

macro_rules! visit_value {
    ($method:ident, $ty:ty, $variant:ident) => {
        fn $method(
            &mut self,
            field: &TracingField,
            value: $ty,
        ) {
            self.0.insert(field.name(), Field::$variant(value));
        }
    };
}

impl Visit for FieldVisitor {
    visit_value!(record_u64, u64, U64);
    visit_value!(record_i64, i64, I64);
    visit_value!(record_u128, u128, U128);
    visit_value!(record_i128, i128, I128);
    visit_value!(record_f64, f64, F64);
    visit_value!(record_bool, bool, Bool);

    fn record_str(
        &mut self,
        field: &TracingField,
        value: &str,
    ) {
        self.0.insert(field.name(), Field::Str(value.to_owned()));
    }

    fn record_debug(
        &mut self,
        field: &TracingField,
        value: &dyn fmt::Debug,
    ) {
        self.0.insert(field.name(), Field::Debug(format!("{value:?}")));
    }
}
