//! Mojang authentication implementation.
//!
//! Handles authentication with Mojang's session servers for online mode.

use reqwest::{StatusCode, Url};
use thiserror::Error;

use steel_core::player::GameProfile;

const DEFAULT_AUTH_SERVER: &str = "https://sessionserver.mojang.com/session/minecraft/hasJoined";

/// An error that can occur during Mojang authentication.
#[derive(Error, Debug)]
pub enum AuthError {
    /// Authentication servers are down.
    #[error("Authentication servers are down")]
    FailedResponse,
    /// Failed to verify username.
    #[error("Failed to verify username")]
    UnverifiedUsername,
    /// You are banned from Authentication servers.
    #[error("You are banned from Authentication servers")]
    Banned,
    /// An error occurred with textures.
    #[error("Texture Error {0}")]
    TextureError(TextureError),
    /// You have disallowed actions from Authentication servers.
    #[error("You have disallowed actions from Authentication servers")]
    DisallowedAction,
    /// Failed to parse JSON into Game Profile.
    #[error("Failed to parse JSON into Game Profile")]
    FailedParse,
    /// Authentication server URL is invalid.
    #[error("Invalid authentication server URL")]
    InvalidAuthServer(String),
    /// An unknown status code was returned.
    #[error("Unknown Status Code {0}")]
    UnknownStatusCode(StatusCode),
}

/// An error that can occur with textures.
#[derive(Error, Debug)]
pub enum TextureError {
    /// Invalid URL.
    #[error("Invalid URL")]
    InvalidURL,
    /// Invalid URL scheme for player texture.
    #[error("Invalid URL scheme for player texture: {0}")]
    DisallowedUrlScheme(String),
    /// Invalid URL domain for player texture.
    #[error("Invalid URL domain for player texture: {0}")]
    DisallowedUrlDomain(String),
    /// Failed to decode base64 player texture.
    #[error("Failed to decode base64 player texture: {0}")]
    DecodeError(String),
    /// Failed to parse JSON from player texture.
    #[error("Failed to parse JSON from player texture: {0}")]
    JSONError(String),
}

const MAX_RETRIES: u32 = 3;

/// Authenticates a player with the configured session server.
pub async fn mojang_authenticate(
    username: &str,
    server_id: &str,
    auth_server: Option<&str>,
) -> Result<GameProfile, AuthError> {
    let auth_url = build_auth_url(auth_server, username, server_id)?;

    let mut last_error = AuthError::FailedResponse;

    for _ in 0..MAX_RETRIES {
        let Ok(response) = reqwest::get(auth_url.clone()).await else {
            last_error = AuthError::FailedResponse;
            continue;
        };

        match response.status() {
            StatusCode::OK => {
                return response.json().await.map_err(|_| AuthError::FailedParse);
            }
            StatusCode::NO_CONTENT => last_error = AuthError::UnverifiedUsername,
            other => last_error = AuthError::UnknownStatusCode(other),
        }
    }

    log::warn!("Player {username} auth failed");

    Err(last_error)
}

fn build_auth_url(
    auth_server: Option<&str>,
    username: &str,
    server_id: &str,
) -> Result<Url, AuthError> {
    let endpoint = auth_server.unwrap_or(DEFAULT_AUTH_SERVER);
    let mut url =
        Url::parse(endpoint).map_err(|_| AuthError::InvalidAuthServer(endpoint.to_string()))?;
    url.query_pairs_mut()
        .append_pair("username", username)
        .append_pair("serverId", server_id);
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_url_defaults_to_mojang_session_server() {
        let url = build_auth_url(None, "Steve", "abc123").expect("auth URL builds");

        assert_eq!(
            url.as_str(),
            "https://sessionserver.mojang.com/session/minecraft/hasJoined?username=Steve&serverId=abc123"
        );
    }

    #[test]
    fn auth_url_uses_configured_endpoint() {
        let url = build_auth_url(
            Some("https://auth.example.com/session/minecraft/hasJoined"),
            "Steve",
            "abc123",
        )
        .expect("auth URL builds");

        assert_eq!(
            url.as_str(),
            "https://auth.example.com/session/minecraft/hasJoined?username=Steve&serverId=abc123"
        );
    }
}
