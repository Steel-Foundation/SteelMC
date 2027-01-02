use uuid::Uuid;

use steel_macros::{ClientPacket, WriteTo};
use steel_registry::GameProfile;
use steel_registry::packets::login::C_LOGIN_FINISHED;

use super::ConnectionOptions;

#[derive(ClientPacket, WriteTo, Clone, Debug)]
#[packet_id(Login = C_LOGIN_FINISHED)]
pub struct CLoginFinished<'a> {
    pub game_profile: &'a GameProfile,
    pub session_id: Uuid,
    /// Options that apply once the client acknowledges the login.
    pub options: ConnectionOptions,
}

impl<'a> CLoginFinished<'a> {
    #[must_use]
    pub const fn new(
        game_profile: &'a GameProfile,
        session_id: Uuid,
        options: ConnectionOptions,
    ) -> Self {
        Self {
            game_profile,
            session_id,
            options,
        }
    }
}
