//! Typed columns: a segment's keys and the values of each field a search filters or orders by,
//! stored by type instead of as one JSON value per slot, and the values a search compares.

use std::cmp::Ordering;

use serde_json::Value as Json;

/// A value that a search reads, borrowed from a column or a memtable document.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Value<'a> {
    Null,
    Bool(bool),
    Int(i64),
    /// An integer too large for `i64`.
    Uint(u64),
    Float(f64),
    Str(&'a str),
    /// An array or object.
    Json(&'a Json),
}

impl<'a> Value<'a> {
    pub(crate) fn of(value: &'a Json) -> Self {
        match value {
            Json::Null => Self::Null,
            Json::Bool(value) => Self::Bool(*value),
            Json::Number(number) => number
                .as_i64()
                .map(Self::Int)
                .or_else(|| number.as_u64().map(Self::Uint))
                .unwrap_or_else(|| Self::Float(number.as_f64().unwrap_or(f64::NAN))),
            Json::String(text) => Self::Str(text),
            other => Self::Json(other),
        }
    }

    pub(crate) fn to_json(self) -> Json {
        match self {
            Self::Null => Json::Null,
            Self::Bool(value) => value.into(),
            Self::Int(value) => value.into(),
            Self::Uint(value) => value.into(),
            Self::Float(value) => value.into(),
            Self::Str(text) => text.into(),
            Self::Json(value) => value.clone(),
        }
    }

    pub(crate) const fn is_null(self) -> bool {
        matches!(self, Self::Null)
    }

    /// Order values: `null` first, then booleans, numbers, and text, each by value. Numbers
    /// compare by value whatever their representation, so `5` equals `5.0`.
    pub(crate) fn cmp(self, other: Self) -> Ordering {
        const fn rank(value: Value<'_>) -> u8 {
            match value {
                Value::Null => 0,
                Value::Bool(_) => 1,
                Value::Int(_) | Value::Uint(_) | Value::Float(_) => 2,
                Value::Str(_) => 3,
                Value::Json(Json::Array(_)) => 4,
                Value::Json(_) => 5,
            }
        }
        let float = |value: Self| match value {
            Self::Int(value) => value as f64,
            Self::Uint(value) => value as f64,
            Self::Float(value) => value,
            _ => f64::NAN,
        };

        match (self, other) {
            (Self::Bool(left), Self::Bool(right)) => left.cmp(&right),
            (Self::Int(left), Self::Int(right)) => left.cmp(&right),
            (Self::Uint(left), Self::Uint(right)) => left.cmp(&right),
            // A `Uint` is larger than every `i64`...
            (Self::Int(_), Self::Uint(_)) => Ordering::Less,
            (Self::Uint(_), Self::Int(_)) => Ordering::Greater,
            (Self::Str(left), Self::Str(right)) => left.cmp(right),
            (left, right) if rank(left) == 2 && rank(right) == 2 => {
                float(left).total_cmp(&float(right))
            }
            (left, right) => rank(left).cmp(&rank(right)),
        }
    }
}

/// One value per slot, stored by the type every value has.
pub(crate) enum Column {
    Int {
        values: Vec<i64>,
        nulls: Vec<bool>,
    },
    Float {
        values: Vec<f64>,
        nulls: Vec<bool>,
    },
    /// `0` is false, `1` true, and `2` null.
    Bool(Vec<u8>),
    /// Each distinct text once, in order, and each slot's code; `u32::MAX` is null.
    Text {
        texts: Vec<Box<str>>,
        codes: Vec<u32>,
    },
    /// Values of mixed types, arrays, or objects.
    Json(Vec<Json>),
}

const NULL_CODE: u32 = u32::MAX;

impl Column {
    /// A column of `values`, in the narrowest type that holds every one.
    pub(crate) fn new(values: Vec<Json>) -> Self {
        let present = || values.iter().filter(|value| !value.is_null());
        let nulls = || values.iter().map(Json::is_null).collect();
        if present().all(Json::is_i64) {
            return Self::Int {
                values: values
                    .iter()
                    .map(|value| value.as_i64().unwrap_or_default())
                    .collect(),
                nulls: nulls(),
            };
        }
        if present().all(|value| value.as_number().is_some_and(serde_json::Number::is_f64)) {
            return Self::Float {
                values: values
                    .iter()
                    .map(|value| value.as_f64().unwrap_or_default())
                    .collect(),
                nulls: nulls(),
            };
        }
        if present().all(Json::is_boolean) {
            return Self::Bool(
                values
                    .iter()
                    .map(|value| value.as_bool().map_or(2, u8::from))
                    .collect(),
            );
        }
        if present().all(Json::is_string) {
            let mut texts: Vec<&str> = present().filter_map(Json::as_str).collect();
            texts.sort_unstable();
            texts.dedup();
            let codes = values
                .iter()
                .map(|value| {
                    value.as_str().map_or(NULL_CODE, |text| {
                        texts.binary_search(&text).unwrap_or_default() as u32
                    })
                })
                .collect();
            return Self::Text {
                texts: texts.into_iter().map(Box::from).collect(),
                codes,
            };
        }

        Self::Json(values)
    }

    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Int { values, .. } => values.len(),
            Self::Float { values, .. } => values.len(),
            Self::Bool(values) => values.len(),
            Self::Text { codes, .. } => codes.len(),
            Self::Json(values) => values.len(),
        }
    }

    /// Pass each value at `slots` to `count` with how many of them hold it, or once per slot for
    /// a column that isn't text.
    pub(crate) fn count<'a>(
        &'a self,
        slots: impl Iterator<Item = usize>,
        mut count: impl FnMut(Value<'a>, u64),
    ) {
        if let Self::Text { texts, codes } = self {
            let mut tally = vec![0_u64; texts.len()];
            for slot in slots {
                if let Some(seen) = tally.get_mut(codes[slot] as usize) {
                    *seen += 1;
                }
            }
            for (text, seen) in texts.iter().zip(tally) {
                if seen > 0 {
                    count(Value::Str(text), seen);
                }
            }
            return;
        }
        for slot in slots {
            count(self.get(slot), 1);
        }
    }

    pub(crate) fn get(&self, slot: usize) -> Value<'_> {
        match self {
            Self::Int { values, nulls } if !nulls[slot] => Value::Int(values[slot]),
            Self::Float { values, nulls } if !nulls[slot] => Value::Float(values[slot]),
            Self::Bool(values) if values[slot] < 2 => Value::Bool(values[slot] == 1),
            Self::Text { texts, codes } if codes[slot] != NULL_CODE => {
                Value::Str(&texts[codes[slot] as usize])
            }
            Self::Json(values) => Value::of(&values[slot]),
            _ => Value::Null,
        }
    }
}
