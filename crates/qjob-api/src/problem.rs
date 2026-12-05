//! Error body in the RFC 9457 problem details format.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

fn about_blank() -> String {
    "about:blank".into()
}

/// RFC 9457 problem details; `detail` carries the human-readable message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Problem {
    /// URI identifying the problem type.
    #[serde(rename = "type", default = "about_blank")]
    #[schema(rename = "type")]
    pub type_: String,
    /// Short summary of the problem type.
    #[serde(default)]
    pub title: String,
    /// HTTP status code.
    #[serde(default)]
    pub status: u16,
    /// Human-readable explanation of this occurrence.
    pub detail: String,
}
