use super::argument::parse_identifier;
use crate::command::brigadier::{CommandSyntaxError, CommandSyntaxErrorKind, StringReader};
use simdnbt::owned::NbtCompound;
use steel_registry::particle_type::{ParticleData, ParticleType, ParticleTypeRef};
use steel_registry::{REGISTRY, RegistryExt as _};
use steel_utils::nbt::parse_snbt_compound_argument;
use steel_utils::translations;
use steel_utils::translations::PARTICLE_INVALID_OPTIONS;

pub(super) fn parse_particle(
    reader: &mut StringReader<'_>,
) -> Result<ParticleTypeRef, CommandSyntaxError> {
    let start = reader.checkpoint();
    let result = parse_particle_inner(reader);
    if result.is_err() {
        reader.restore(start);
    }
    Ok(result?.particle_type())
}

fn parse_particle_inner(reader: &mut StringReader<'_>) -> Result<ParticleData, CommandSyntaxError> {
    let particle_start = reader.checkpoint();
    let particle_key = parse_identifier(reader)?;
    let Some(particle_type) = REGISTRY.particle_types.by_key(&particle_key) else {
        reader.restore(particle_start);
        let message = translations::PARTICLE_NOT_FOUND
            .message([particle_key.to_string()])
            .component();
        return Err(reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(message))));
    };

    let nbt = if reader.peek() == Some('{') {
        let (compound, consumed) =
            parse_snbt_compound_argument(reader.remaining()).map_err(|error| {
                reader.advance_bytes(error.cursor());
                reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(
                    PARTICLE_INVALID_OPTIONS
                        .message([error.component()])
                        .component(),
                )))
            })?;
        if !reader.advance_bytes(consumed) {
            return Err(reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(
                PARTICLE_INVALID_OPTIONS
                    .message(["SNBT ended at an invalid UTF-8 boundary".to_owned()])
                    .component(),
            ))));
        }
        compound
    } else {
        NbtCompound::new()
    };

    let particle_data = particle_type.parse_nbt(&nbt).map_err(|err| {
        reader.error(CommandSyntaxErrorKind::Dynamic(Box::new(
            PARTICLE_INVALID_OPTIONS
                .message([err.to_string()])
                .component(),
        )))
    })?;

    log::info!("Parsed particle: {:?}", particle_data);
    Ok(particle_data)
}
