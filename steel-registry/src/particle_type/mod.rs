pub mod options;
mod registry;

use std::fmt::{self, Debug, Formatter};
use std::io::{Cursor, Error, Result, Write};

use simdnbt::owned::NbtCompound;

use steel_utils::codec::VarInt;
use steel_utils::serial::{ReadFrom, WriteTo};
use steel_utils::{Downcast as _, DowncastType, DowncastTypeKey, ErasedType, Identifier};

use crate::{REGISTRY, RegistryExt};
pub use options::{
    BlockParticleOption, BubbleColumnUpParticleOptions, ColorParticleOption,
    DustColorTransitionOptions, DustParticleOptions, GeyserBaseParticleOptions,
    GeyserParticleOptions, ItemParticleOption, PowerParticleOption, SculkChargeParticleOptions,
    ShriekParticleOption, SimpleParticleOptions, SpellParticleOption, TrailParticleOption,
    VibrationParticleOption, WaterCurrentDownParticleOptions,
};
pub use registry::ParticleTypeRegistry;

/// Concrete network payload behavior for a registered particle type.
pub trait ParticleOptions:
    DowncastType + Clone + Debug + PartialEq + Send + Sync + 'static
{
    fn read_network(data: &mut Cursor<&[u8]>) -> Result<Self>;
    fn write_network(&self, writer: &mut Vec<u8>) -> Result<()>;
    fn from_nbt(nbt: &NbtCompound) -> std::result::Result<Self, String>;
}

trait ErasedParticleOptions: ErasedType + Debug + Send + Sync {
    fn clone_options(&self) -> Box<dyn ErasedParticleOptions>;
    fn options_eq(&self, other: &dyn ErasedParticleOptions) -> bool;
}

impl<T: ParticleOptions> ErasedParticleOptions for T {
    fn clone_options(&self) -> Box<dyn ErasedParticleOptions> {
        Box::new(self.clone())
    }

    fn options_eq(&self, other: &dyn ErasedParticleOptions) -> bool {
        other.downcast_ref::<T>() == Some(self)
    }
}

type NetworkReader = fn(&mut Cursor<&[u8]>) -> Result<Box<dyn ErasedParticleOptions>>;
type NetworkWriter = fn(&dyn ErasedParticleOptions, &mut Vec<u8>) -> Result<()>;
type NbtReader = fn(&NbtCompound) -> std::result::Result<Box<dyn ErasedParticleOptions>, String>;

/// A registered particle discriminator, limiter behavior, and payload codec.
pub struct ParticleType {
    pub key: Identifier,
    pub override_limiter: bool,
    expected_type_key: DowncastTypeKey,
    network_reader: NetworkReader,
    network_writer: NetworkWriter,
    nbt_reader: NbtReader,
}

impl ParticleType {
    #[must_use]
    pub const fn of<T: ParticleOptions>(key: Identifier, override_limiter: bool) -> Self {
        Self {
            key,
            override_limiter,
            expected_type_key: T::TYPE_KEY,
            network_reader: read_network::<T>,
            network_writer: write_network::<T>,
            nbt_reader: read_nbt::<T>,
        }
    }

    /// Returns `true` when this particle expects structured options rather than [`SimpleParticleOptions`].
    #[expect(
        clippy::missing_const_for_fn,
        reason = "DowncastTypeKey does not implement const PartialEq"
    )]
    #[must_use]
    pub fn expects_options(&self) -> bool {
        self.expected_type_key != SimpleParticleOptions::TYPE_KEY
    }

    /// Decodes a [`ParticleData`] payload from an SNBT compound for this particle type.
    pub fn parse_nbt(
        &'static self,
        nbt: &NbtCompound,
    ) -> std::result::Result<ParticleData, String> {
        let options = (self.nbt_reader)(nbt)?;
        Ok(ParticleData {
            particle_type: self,
            options,
        })
    }
}

impl Debug for ParticleType {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ParticleType")
            .field("key", &self.key)
            .field("override_limiter", &self.override_limiter)
            .field("expected_type_key", &self.expected_type_key)
            .finish_non_exhaustive()
    }
}

pub type ParticleTypeRef = &'static ParticleType;

/// One registry-dispatched particle value, including its concrete payload.
pub struct ParticleData {
    particle_type: ParticleTypeRef,
    options: Box<dyn ErasedParticleOptions>,
}

impl ParticleData {
    #[must_use]
    pub fn new<T: ParticleOptions>(particle_type: ParticleTypeRef, options: T) -> Self {
        assert_eq!(
            particle_type.expected_type_key,
            T::TYPE_KEY,
            "particle options do not match their registered type"
        );
        Self {
            particle_type,
            options: Box::new(options),
        }
    }

    #[must_use]
    pub fn simple(particle_type: ParticleTypeRef) -> Self {
        Self::new(particle_type, SimpleParticleOptions)
    }

    #[must_use]
    pub const fn particle_type(&self) -> ParticleTypeRef {
        self.particle_type
    }

    #[must_use]
    pub fn downcast_ref<T: DowncastType>(&self) -> Option<&T> {
        self.options.downcast_ref::<T>()
    }
}

impl Clone for ParticleData {
    fn clone(&self) -> Self {
        Self {
            particle_type: self.particle_type,
            options: self.options.clone_options(),
        }
    }
}

impl Debug for ParticleData {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ParticleData")
            .field("particle_type", &self.particle_type.key)
            .field("options", &self.options)
            .finish()
    }
}

impl PartialEq for ParticleData {
    fn eq(&self, other: &Self) -> bool {
        self.particle_type.key == other.particle_type.key
            && self.options.options_eq(other.options.as_ref())
    }
}

impl WriteTo for ParticleData {
    fn write(&self, writer: &mut impl Write) -> Result<()> {
        let (id, particle_type) = REGISTRY
            .particle_types
            .registered_entry_with_id(self.particle_type)
            .ok_or_else(|| {
                Error::other(format!(
                    "Particle type is not the registered value for key: {}",
                    self.particle_type.key
                ))
            })?;
        let id = i32::try_from(id)
            .map_err(|_| Error::other(format!("Particle type id out of range: {id}")))?;
        VarInt(id).write(writer)?;

        let mut payload = Vec::new();
        (particle_type.network_writer)(self.options.as_ref(), &mut payload)?;
        writer.write_all(&payload)
    }
}

impl ReadFrom for ParticleData {
    fn read(data: &mut Cursor<&[u8]>) -> Result<Self> {
        let id = VarInt::read(data)?.0;
        let id = usize::try_from(id)
            .map_err(|_| Error::other(format!("Negative particle type id: {id}")))?;
        let particle_type = REGISTRY
            .particle_types
            .by_id(id)
            .ok_or_else(|| Error::other(format!("Unknown particle type id: {id}")))?;
        let options = (particle_type.network_reader)(data)?;
        Ok(Self {
            particle_type,
            options,
        })
    }
}

fn read_network<T: ParticleOptions>(
    data: &mut Cursor<&[u8]>,
) -> Result<Box<dyn ErasedParticleOptions>> {
    Ok(Box::new(T::read_network(data)?))
}

fn write_network<T: ParticleOptions>(
    options: &dyn ErasedParticleOptions,
    writer: &mut Vec<u8>,
) -> Result<()> {
    let options = options.downcast_ref::<T>().ok_or_else(|| {
        Error::other(format!(
            "Particle options payload does not match {}",
            T::TYPE_KEY
        ))
    })?;
    options.write_network(writer)
}

fn read_nbt<T: ParticleOptions>(
    nbt: &NbtCompound,
) -> std::result::Result<Box<dyn ErasedParticleOptions>, String> {
    Ok(Box::new(T::from_nbt(nbt)?))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use glam::DVec3;
    use simdnbt::owned::NbtCompound;

    use steel_utils::codec::VarInt;
    use steel_utils::serial::{ReadFrom, WriteTo};
    use steel_utils::{ArgbColor, BlockPos, BlockStateId, Identifier, RgbColor};

    use super::{
        BlockParticleOption, BubbleColumnUpParticleOptions, ColorParticleOption,
        DustColorTransitionOptions, DustParticleOptions, GeyserBaseParticleOptions,
        GeyserParticleOptions, ItemParticleOption, ParticleData, ParticleOptions, ParticleType,
        ParticleTypeRegistry, PowerParticleOption, SculkChargeParticleOptions,
        ShriekParticleOption, SpellParticleOption, TrailParticleOption, VibrationParticleOption,
        WaterCurrentDownParticleOptions,
    };
    use crate::item_stack_template::ItemStackTemplate;
    use crate::position_source::{BlockPositionSource, EntityPositionSource, PositionSource};
    use crate::{
        REGISTRY, init_vanilla_registry, vanilla_items, vanilla_particle_types,
        vanilla_position_source_types,
    };

    static FORGED_FLAME: ParticleType =
        ParticleType::of::<BlockParticleOption>(Identifier::vanilla_static("flame"), false);

    fn assert_round_trip(particle: ParticleData) {
        let expected = particle.clone();
        let mut encoded = Vec::new();
        let result = particle.write(&mut encoded);
        assert!(result.is_ok(), "{result:?}");

        let mut cursor = Cursor::new(encoded.as_slice());
        let decoded = ParticleData::read(&mut cursor);
        let Ok(decoded) = decoded else {
            panic!("failed to decode particle: {decoded:?}");
        };
        assert_eq!(cursor.position() as usize, encoded.len());
        assert_eq!(decoded, expected);
    }

    #[test]
    fn bubble_column_options_apply_vanilla_defaults_and_bounds() {
        let empty = NbtCompound::new();
        assert!(WaterCurrentDownParticleOptions::from_nbt(&empty).is_err());
        assert_eq!(
            BubbleColumnUpParticleOptions::from_nbt(&empty),
            Ok(BubbleColumnUpParticleOptions::new(0.0))
        );

        let mut options = NbtCompound::new();
        options.insert("radius", -0.0_f32);
        options.insert("pop_chance", 1.01_f32);
        assert!(WaterCurrentDownParticleOptions::from_nbt(&options).is_err());
        assert!(BubbleColumnUpParticleOptions::from_nbt(&options).is_err());
    }

    #[test]
    fn every_vanilla_particle_payload_family_round_trips() {
        init_vanilla_registry();

        assert_round_trip(ParticleData::simple(&vanilla_particle_types::FLAME));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::BLOCK,
            BlockParticleOption::new(BlockStateId(321)),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::ENTITY_EFFECT,
            ColorParticleOption::new(ArgbColor::new(i32::from_be_bytes([0xAA, 0xBB, 0xCC, 0xDD]))),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::DUST,
            DustParticleOptions::new(RgbColor::new(0x123456), 1.25),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::DUST_COLOR_TRANSITION,
            DustColorTransitionOptions::new(RgbColor::new(0x123456), RgbColor::new(0x654321), 2.5),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::GEYSER,
            GeyserParticleOptions::new(4),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::GEYSER_BASE,
            GeyserBaseParticleOptions::new(7, 0.75),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::CURRENT_DOWN,
            WaterCurrentDownParticleOptions::new(0.5),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::BUBBLE_COLUMN_UP,
            BubbleColumnUpParticleOptions::new(0.25),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::DRAGON_BREATH,
            PowerParticleOption::new(0.4),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::EFFECT,
            SpellParticleOption::new(RgbColor::new(0xABCDEF), 0.8),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::ITEM,
            ItemParticleOption::new(ItemStackTemplate::new(&vanilla_items::STONE)),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::SCULK_CHARGE,
            SculkChargeParticleOptions::new(0.25),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::SHRIEK,
            ShriekParticleOption::new(17),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::TRAIL,
            TrailParticleOption::new(DVec3::new(1.25, -2.5, 3.75), RgbColor::new(0x345678), 40),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::VIBRATION,
            VibrationParticleOption::new(
                PositionSource::new(
                    &vanilla_position_source_types::BLOCK,
                    BlockPositionSource::new(BlockPos::new(12, -34, 56)),
                ),
                9,
            ),
        ));
        assert_round_trip(ParticleData::new(
            &vanilla_particle_types::VIBRATION,
            VibrationParticleOption::new(
                PositionSource::new(
                    &vanilla_position_source_types::ENTITY,
                    EntityPositionSource::new(1234, 1.5),
                ),
                22,
            ),
        ));
    }

    #[test]
    fn particle_write_rejects_noncanonical_same_key_codec() {
        init_vanilla_registry();

        let particle = ParticleData::new(
            &FORGED_FLAME,
            BlockParticleOption::new(BlockStateId::default()),
        );
        let mut encoded = Vec::new();
        let result = particle.write(&mut encoded);

        assert!(result.is_err());
        assert_eq!(encoded.len(), 0);
    }

    #[test]
    #[should_panic(expected = "Cannot register duplicate particle type key")]
    fn particle_type_registry_rejects_duplicate_keys() {
        let mut registry = ParticleTypeRegistry::new();
        registry.register(&vanilla_particle_types::FLAME);
        registry.register(&FORGED_FLAME);
    }

    #[test]
    fn block_particle_network_codec_rejects_invalid_state_ids() {
        init_vanilla_registry();

        for id in [-1, i32::from(u16::MAX) + 1, i32::from(u16::MAX)] {
            let mut encoded = Vec::new();
            let encoded_result = VarInt(id).write(&mut encoded);
            assert!(encoded_result.is_ok());

            let mut cursor = Cursor::new(encoded.as_slice());
            let decoded = BlockParticleOption::read_network(&mut cursor);
            assert!(decoded.is_err(), "accepted invalid block state id {id}");
        }

        let invalid_state = BlockStateId(u16::MAX);
        assert!(REGISTRY.blocks.by_state_id(invalid_state).is_none());

        let mut encoded = Vec::new();
        let result = BlockParticleOption::new(invalid_state).write_network(&mut encoded);
        assert!(result.is_err());
        assert_eq!(encoded.len(), 0);
    }

    #[test]
    fn dust_scale_matches_vanilla_constructor_clamping() {
        assert_eq!(
            DustParticleOptions::new(RgbColor::new(0), 0.0).scale(),
            0.01
        );
        assert_eq!(DustParticleOptions::new(RgbColor::new(0), 5.0).scale(), 4.0);
        assert_eq!(
            DustColorTransitionOptions::new(RgbColor::new(0), RgbColor::new(0), -1.0).scale(),
            0.01
        );
    }
}
