use serde::Serialize;

use steel_macros::{ClientPacket, WriteTo};
use steel_registry::packets::status::C_STATUS_RESPONSE;

#[derive(Serialize, Clone, Debug)]
pub struct Sample {
    /// The player's UUID.
    pub id: String,
    /// The player's name
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Players {
    pub max: i32,
    pub online: i32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sample: Vec<Sample>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Version {
    pub name: &'static str,
    pub protocol: i32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub players: Option<Players>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<Version>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub favicon: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub enforces_secure_chat: bool,
}

#[derive(ClientPacket, WriteTo, Clone, Debug)]
#[packet_id(Status = C_STATUS_RESPONSE)]
pub struct CStatusResponse {
    #[write(as = Json)]
    status: Status,
}

impl CStatusResponse {
    #[must_use]
    pub const fn new(status: Status) -> Self {
        Self { status }
    }
}

#[cfg(test)]
mod tests {
    use super::Status;

    #[test]
    fn secure_chat_enforcement_uses_vanilla_json_name() {
        let status = Status {
            description: String::new(),
            players: None,
            version: None,
            favicon: None,
            enforces_secure_chat: true,
        };
        let json = serde_json::to_value(status).expect("status should serialize");

        assert_eq!(json, serde_json::json!({"enforcesSecureChat": true}));
    }
}
