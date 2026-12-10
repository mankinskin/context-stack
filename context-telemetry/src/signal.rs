//! Typed events with stable tracing metadata and flat fields.

use tracing::{
    Level,
    field::Value,
};

use crate::{
    FieldValue,
    Record,
};

pub trait Signal: Sized {
    const NAME: &'static str;
    const TARGET: &'static str;
    const LEVEL: Level;
    /// Field names in declaration order.
    const FIELDS: &'static [&'static str] = &[];

    fn decode(record: &Record) -> Option<Self>;
}

#[doc(hidden)]
pub fn field_value<'a, S, T: FieldValue>(
    _: fn(&S) -> &T,
    value: &'a T,
) -> impl Value + 'a {
    value.as_value()
}

/// Declare one or more typed signals. Fields must implement `FieldValue`.
///
/// With the `ts` feature, each signal also derives `ts_rs::TS`.
#[macro_export]
macro_rules! signals {
    (
        @signal $attrs:tt $cfg:tt
        #[signal(name = $name:literal, target = $target:literal, level = $level:ident)]
        $($rest:tt)*
    ) => {
        $crate::signals!(@header $attrs $cfg [$name $target $level] $($rest)*);
    };
    (@signal $attrs:tt [$($cfg:tt)*] #[cfg($($cond:tt)*)] $($rest:tt)*) => {
        $crate::signals!(@signal $attrs [$($cfg)* #[cfg($($cond)*)]] $($rest)*);
    };
    (@signal [$($attrs:tt)*] $cfg:tt #[$attr:meta] $($rest:tt)*) => {
        $crate::signals!(@signal [$($attrs)* #[$attr]] $cfg $($rest)*);
    };
    (@signal $attrs:tt $cfg:tt $($rest:tt)*) => {
        compile_error!("expected #[signal(name = ..., target = ..., level = ...)] and a struct");
    };
    (@header $attrs:tt [$($cfg:tt)*] $meta:tt #[cfg($($cond:tt)*)] $($rest:tt)*) => {
        $crate::signals!(@header $attrs [$($cfg)* #[cfg($($cond)*)]] $meta $($rest)*);
    };
    (@header [$($attrs:tt)*] $cfg:tt $meta:tt #[$attr:meta] $($rest:tt)*) => {
        $crate::signals!(@header [$($attrs)* #[$attr]] $cfg $meta $($rest)*);
    };
    (
        @header $attrs:tt $cfg:tt $meta:tt
        $vis:vis struct $signal:ident { $($fields:tt)* }
        $($rest:tt)*
    ) => {
        $crate::signals!(@fields [$attrs $cfg $meta $vis $signal] [] [] [] $($fields)*);
        $crate::signals!($($rest)*);
    };
    (@fields $head:tt $fields:tt $attrs:tt [$($cfg:tt)*] #[cfg($($cond:tt)*)] $($rest:tt)*) => {
        $crate::signals!(@fields $head $fields $attrs [$($cfg)* #[cfg($($cond)*)]] $($rest)*);
    };
    (@fields $head:tt $fields:tt [$($attrs:tt)*] $cfg:tt #[$attr:meta] $($rest:tt)*) => {
        $crate::signals!(@fields $head $fields [$($attrs)* #[$attr]] $cfg $($rest)*);
    };
    // Keep Option visible to the TS derive: a forwarded `ty` is opaque.
    (
        @fields $head:tt [$($fields:tt)*] $attrs:tt $cfg:tt
        $vis:vis $field:ident : Option<$inner:ty> $(, $($rest:tt)*)?
    ) => {
        $crate::signals!(@fields $head [$($fields)* $attrs $cfg $vis $field : [Option<$inner>],] [] [] $($($rest)*)?);
    };
    (
        @fields $head:tt [$($fields:tt)*] $attrs:tt $cfg:tt
        $vis:vis $field:ident : $ty:ty $(, $($rest:tt)*)?
    ) => {
        $crate::signals!(@fields $head [$($fields)* $attrs $cfg $vis $field : [$ty],] [] [] $($($rest)*)?);
    };
    (@fields $head:tt $fields:tt [] []) => {
        $crate::signals!(@expand $head $fields);
    };
    (
        @expand [[$($attrs:tt)*] [$($cfg:tt)*] [$name:literal $target:literal $level:ident] $vis:vis $signal:ident]
        [$([$($field_attrs:tt)*] [$($field_cfg:tt)*] $field_vis:vis $field:ident : [$($ty:tt)*],)*]
    ) => {
        $crate::__signal_struct! {
            $($cfg)*
            $($attrs)*
            $vis struct $signal {
                $($($field_cfg)* $($field_attrs)* $field_vis $field: $($ty)*,)*
            }
        }

        $($cfg)*
        impl $crate::Signal for $signal {
            const NAME: &'static str = $name;
            const TARGET: &'static str = $target;
            const LEVEL: $crate::__tracing::Level = $crate::__tracing::Level::$level;
            const FIELDS: &'static [&'static str] = &[$($($field_cfg)* stringify!($field),)*];

            fn decode(record: &$crate::Record) -> Option<Self> {
                if record.kind != $crate::RecordKind::Event
                    || record.name != Self::NAME
                    || record.target != Self::TARGET
                    || record.level != Self::LEVEL
                {
                    return None;
                }
                Some(Self {
                    $(
                        $($field_cfg)*
                        $field: <$($ty)* as $crate::FieldValue>::decode(
                            record.fields.get(stringify!($field)),
                        )?,
                    )*
                })
            }
        }
    };
    () => {};
    (#[$($first:tt)*] $($input:tt)*) => {
        $crate::signals!(@signal [] [] #[$($first)*] $($input)*);
    };
}

#[cfg(not(feature = "ts"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __signal_struct {
    ($item:item) => { $item };
}

#[cfg(feature = "ts")]
#[doc(hidden)]
#[macro_export]
macro_rules! __signal_struct {
    ($item:item) => {
        #[derive($crate::__ts_rs::TS)]
        #[ts(crate = "context_telemetry::__ts_rs")]
        $item
    };
}

/// Emit a typed signal as one tracing event at the invocation site.
///
/// Field expressions are not evaluated when the callsite is disabled.
#[macro_export]
macro_rules! emit {
    (deferred: $($signal:tt)+) => {
        $crate::__with_deferred(|| $crate::emit!($($signal)+))
    };
    (parent: $parent:expr, $($signal:ident)::+ { $($field:ident $(: $value:expr)?),* $(,)? }) => {{
        let _ = |$($signal)::+ { $($field: _,)* }| {};
        $crate::emit!(@event [$($signal)::+] [parent: $parent,] [$($field $(: $value)?),*]);
    }};
    ($($signal:ident)::+ { $($field:ident $(: $value:expr)?),* $(,)? }) => {{
        let _ = |$($signal)::+ { $($field: _,)* }| {};
        $crate::emit!(@event [$($signal)::+] [] [$($field $(: $value)?),*]);
    }};
    (@event [$signal:path] [$($parent:tt)*] [$($field:ident $(: $value:expr)?),*]) => {
        $crate::__tracing::event!(
            name: <$signal as $crate::Signal>::NAME,
            target: <$signal as $crate::Signal>::TARGET,
            $($parent)*
            <$signal as $crate::Signal>::LEVEL,
            {$(
                $field = $crate::__field_value(
                    |signal: &$signal| &signal.$field,
                    &$crate::emit!(@value $field $($value)?),
                ),
            )*}
        )
    };
    (@value $field:ident $value:expr) => { $value };
    (@value $field:ident) => { $field };
}
