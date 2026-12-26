//! The desktop's vendor model-catalog refresh request.
//!
//! Opening the model picker asks the ACP agent for a fresh provider
//! catalog. The reply carries rebuilt config selects, so the desktop's
//! cached model select and the picker rows update together.

use agent_client_protocol::v2::schema::SessionConfigOption;
use agent_client_protocol::{
    Error, JsonRpcMessage, JsonRpcRequest, JsonRpcResponse, UntypedMessage,
};
use serde::{Deserialize, Serialize};

pub const METHOD: &str = "_rs.rhema/catalog";

/// Params for `_rs.rhema/catalog`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    #[serde(rename = "sessionId")]
    pub session_id: String,
}

impl JsonRpcMessage for Request {
    fn matches_method(method: &str) -> bool {
        method == METHOD
    }

    fn method(&self) -> &'static str {
        METHOD
    }

    fn to_untyped_message(&self) -> Result<UntypedMessage, Error> {
        UntypedMessage::new(METHOD, self)
    }

    fn parse_message(method: &str, params: &serde_json::Value) -> Result<Self, Error> {
        if !Self::matches_method(method) {
            return Err(Error::method_not_found());
        }
        agent_client_protocol::util::json_cast_params(params)
    }
}

impl JsonRpcRequest for Request {
    type Response = Snapshot;
}

/// The refreshed session selects returned by `_rs.rhema/catalog`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub config_options: Vec<SessionConfigOption>,
}

impl JsonRpcResponse for Snapshot {
    fn into_json(self, _method: &str) -> Result<serde_json::Value, Error> {
        serde_json::to_value(self).map_err(Error::into_internal_error)
    }

    fn from_json(_method: &str, value: serde_json::Value) -> Result<Self, Error> {
        agent_client_protocol::util::json_cast(&value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_uses_the_vendor_method_and_camel_case_session_id() {
        let message = Request {
            session_id: "s-1".to_owned(),
        };
        let untyped = message.to_untyped_message().unwrap();
        assert_eq!(untyped.method(), METHOD);
        let params = serde_json::to_value(&message).unwrap();
        assert_eq!(params, serde_json::json!({ "sessionId": "s-1" }));
        let parsed = Request::parse_message(METHOD, &params).unwrap();
        assert_eq!(parsed.session_id, "s-1");
        assert!(Request::parse_message("other", &params).is_err());
    }
}
