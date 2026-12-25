use simdnbt::owned::NbtCompound;
use text_components::TextComponent;

use steel_registry::particle_type::ParticleData;
use steel_registry::{REGISTRY, RegistryExt as _};
use steel_utils::translations::{PARTICLE_INVALID_OPTIONS, PARTICLE_NOT_FOUND};

use super::argument::parse_identifier;
use super::compound_tag::parse_compound_tag;
use crate::command::brigadier::{CommandSyntaxError, CommandSyntaxErrorKind, StringReader};

pub(super) fn parse_particle(
    reader: &mut StringReader<'_>,
) -> Result<ParticleData, CommandSyntaxError> {
    let start = reader.checkpoint();
    let result = parse_particle_inner(reader);
    if result.is_err() {
        reader.restore(start);
    }
    result
}

fn parse_particle_inner(reader: &mut StringReader<'_>) -> Result<ParticleData, CommandSyntaxError> {
    let particle_key = parse_identifier(reader)?;

    let Some(particle_type) = REGISTRY.particle_types.by_key(&particle_key) else {
        let message = PARTICLE_NOT_FOUND
            .message([particle_key.to_string()])
            .component();

        return Err(reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(message))));
    };

    let nbt = if reader.peek() == Some('{') {
        parse_compound_tag(reader)
            .map_err(|error| invalid_particle_options(reader, error.message_component()))?
    } else {
        NbtCompound::new()
    };

    particle_type
        .parse_nbt(&nbt)
        .map_err(|error| invalid_particle_options(reader, error))
}

fn invalid_particle_options(
    reader: &StringReader<'_>,
    reason: impl Into<TextComponent>,
) -> CommandSyntaxError {
    reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(
        PARTICLE_INVALID_OPTIONS
            .message([reason.into()])
            .component(),
    )))
}
