//! Conversions between database integers and Rust unsigned types.

use crate::DbError;

pub(crate) fn to_db(value: u32, what: &'static str) -> Result<i32, DbError> {
    i32::try_from(value).map_err(|_| DbError::OutOfRange(what))
}

pub(crate) fn to_db_u8(value: u8) -> i32 {
    i32::from(value)
}

pub(crate) fn to_db_vec(values: &[u32], what: &'static str) -> Result<Vec<i32>, DbError> {
    values.iter().map(|&v| to_db(v, what)).collect()
}

pub(crate) fn from_db(value: i32, what: &'static str) -> Result<u32, DbError> {
    u32::try_from(value).map_err(|_| DbError::OutOfRange(what))
}

pub(crate) fn from_db_u8(value: i32, what: &'static str) -> Result<u8, DbError> {
    u8::try_from(value).map_err(|_| DbError::OutOfRange(what))
}

pub(crate) fn from_db_opt(value: Option<i32>, what: &'static str) -> Result<Option<u32>, DbError> {
    value.map(|v| from_db(v, what)).transpose()
}

pub(crate) fn from_db_vec(values: Vec<i32>, what: &'static str) -> Result<Vec<u32>, DbError> {
    values.into_iter().map(|v| from_db(v, what)).collect()
}
