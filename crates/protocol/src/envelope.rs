use std::fmt;

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{ApiError, PROTOCOL_VERSION, RequestId};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, JsonSchema)]
#[serde(transparent)]
pub struct Method(String);

impl Method {
    /// Parses a canonical dotted RPC method name.
    ///
    /// # Errors
    ///
    /// Returns [`MethodError`] when a segment is empty, starts with a non-letter,
    /// contains unsupported characters, or the complete method is too long.
    pub fn parse(value: impl Into<String>) -> Result<Self, MethodError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 64
            && value.split('.').all(|segment| {
                !segment.is_empty()
                    && segment.bytes().enumerate().all(|(index, byte)| {
                        byte.is_ascii_lowercase()
                            || (index > 0 && (byte.is_ascii_digit() || byte == b'_'))
                    })
            });
        valid.then_some(Self(value)).ok_or(MethodError)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Method {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl<'de> Deserialize<'de> for Method {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Self::parse(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MethodError;

impl fmt::Display for MethodError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("invalid RPC method")
    }
}

impl std::error::Error for MethodError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Request<T> {
    pub protocol: u16,
    pub request_id: RequestId,
    pub method: Method,
    pub params: T,
}

impl<T> Request<T> {
    /// Creates a protocol-v1 request with a fresh request identity.
    ///
    /// # Errors
    ///
    /// Returns [`MethodError`] when `method` is not canonical.
    pub fn new(method: impl Into<String>, params: T) -> Result<Self, MethodError> {
        Ok(Self {
            protocol: PROTOCOL_VERSION,
            request_id: RequestId::new(),
            method: Method::parse(method)?,
            params,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SuccessResponse<T> {
    pub protocol: u16,
    pub request_id: RequestId,
    #[serde(deserialize_with = "deserialize_true")]
    pub ok: bool,
    pub result: T,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FailureResponse {
    pub protocol: u16,
    pub request_id: RequestId,
    #[serde(deserialize_with = "deserialize_false")]
    pub ok: bool,
    pub error: ApiError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Response<T> {
    Success(SuccessResponse<T>),
    Failure(FailureResponse),
}

impl<T> Response<T> {
    #[must_use]
    pub const fn success(request_id: RequestId, result: T) -> Self {
        Self::Success(SuccessResponse {
            protocol: PROTOCOL_VERSION,
            request_id,
            ok: true,
            result,
        })
    }

    #[must_use]
    pub fn failure(request_id: RequestId, error: ApiError) -> Self {
        Self::Failure(FailureResponse {
            protocol: PROTOCOL_VERSION,
            request_id,
            ok: false,
            error,
        })
    }
}

fn deserialize_true<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let value = bool::deserialize(deserializer)?;
    value
        .then_some(true)
        .ok_or_else(|| serde::de::Error::custom("success response must have ok=true"))
}

fn deserialize_false<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    let value = bool::deserialize(deserializer)?;
    (!value)
        .then_some(false)
        .ok_or_else(|| serde::de::Error::custom("failure response must have ok=false"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{ErrorCode, OperationId};

    #[test]
    fn request_and_both_response_shapes_round_trip() {
        let request = Request::new(
            "terminal.create",
            json!({"operation_id": OperationId::new()}),
        )
        .expect("valid request");
        let encoded = serde_json::to_string(&request).expect("serialize request");
        let decoded: Request<serde_json::Value> =
            serde_json::from_str(&encoded).expect("deserialize request");
        assert_eq!(decoded, request);

        let success = Response::success(request.request_id, json!({"accepted": true}));
        let failure: Response<serde_json::Value> = Response::failure(
            request.request_id,
            ApiError::new(ErrorCode::Conflict, "already exists", false),
        );
        for response in [success, failure] {
            let encoded = serde_json::to_string(&response).expect("serialize response");
            let decoded: Response<serde_json::Value> =
                serde_json::from_str(&encoded).expect("deserialize response");
            assert_eq!(decoded, response);
        }
    }

    #[test]
    fn invalid_methods_and_mismatched_ok_values_are_rejected() {
        for method in [
            "",
            "Terminal.create",
            ".create",
            "terminal..create",
            "terminal.create-",
        ] {
            assert!(Request::new(method, json!({})).is_err());
        }

        let id = RequestId::new();
        let invalid_success = json!({"protocol": 1, "request_id": id, "ok": false, "result": {}});
        let invalid_failure = json!({
            "protocol": 1,
            "request_id": id,
            "ok": true,
            "error": {"code": "internal", "message": "safe", "retryable": false}
        });
        assert!(
            serde_json::from_value::<SuccessResponse<serde_json::Value>>(invalid_success).is_err()
        );
        assert!(serde_json::from_value::<FailureResponse>(invalid_failure).is_err());
    }
}
