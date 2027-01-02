use super::{
    ChunkLightData, ChunkLightLayerStorage, ChunkStatus, ChunkStorage, LightSection,
    LightSectionData, PersistentLightData, PersistentLightSection, homogeneous_packed_light_value,
};
use crate::chunk::light::MAX_LIGHT_LEVEL;

impl ChunkStorage {
    /// Converts chunk-owned light data to persistent format.
    pub(super) fn light_to_persistent(light: &ChunkLightData) -> PersistentLightData {
        PersistentLightData {
            block: Self::light_layer_to_persistent(&light.block),
            sky: Self::light_layer_to_persistent(&light.sky),
        }
    }

    pub(super) fn light_layer_to_persistent(
        layer: &ChunkLightLayerStorage,
    ) -> Vec<PersistentLightSection> {
        layer
            .sections()
            .iter()
            .enumerate()
            .filter_map(|(index, section)| {
                let Ok(section_index) = u16::try_from(index) else {
                    tracing::warn!(
                        index,
                        "Light section index does not fit in persistent format"
                    );
                    return None;
                };

                match section {
                    LightSection::Missing => None,
                    LightSection::Visible(data) => match data {
                        LightSectionData::Homogeneous(value) => {
                            Some(PersistentLightSection::VisibleHomogeneous {
                                section_index,
                                value: *value & MAX_LIGHT_LEVEL,
                            })
                        }
                        LightSectionData::Packed(bytes) => {
                            if let Some(value) = homogeneous_packed_light_value(bytes) {
                                Some(PersistentLightSection::VisibleHomogeneous {
                                    section_index,
                                    value,
                                })
                            } else {
                                Some(PersistentLightSection::VisiblePacked {
                                    section_index,
                                    data: Box::new(**bytes),
                                })
                            }
                        }
                    },
                    LightSection::Internal(data) => match data {
                        LightSectionData::Homogeneous(0) => None,
                        LightSectionData::Homogeneous(value) => {
                            Some(PersistentLightSection::InternalHomogeneous {
                                section_index,
                                value: *value & MAX_LIGHT_LEVEL,
                            })
                        }
                        LightSectionData::Packed(bytes) => {
                            if let Some(value) = homogeneous_packed_light_value(bytes) {
                                (value != 0).then_some(
                                    PersistentLightSection::InternalHomogeneous {
                                        section_index,
                                        value,
                                    },
                                )
                            } else {
                                Some(PersistentLightSection::InternalPacked {
                                    section_index,
                                    data: Box::new(**bytes),
                                })
                            }
                        }
                    },
                }
            })
            .collect()
    }

    pub(super) fn persistent_to_light(
        persistent: &PersistentLightData,
        min_y: i32,
        height: i32,
        status: ChunkStatus,
    ) -> ChunkLightData {
        let mut light = ChunkLightData::for_valid_world_height(min_y, height);
        Self::apply_persistent_light_layer(&mut light.block, &persistent.block, "block");
        Self::apply_persistent_light_layer(&mut light.sky, &persistent.sky, "sky");

        if status >= ChunkStatus::Light {
            light
                .sky
                .fill_loaded_missing_sky_sections_below_data_with_zero();
        }

        light
    }

    pub(super) fn apply_persistent_light_layer(
        layer: &mut ChunkLightLayerStorage,
        persistent: &[PersistentLightSection],
        layer_name: &str,
    ) {
        for section in persistent {
            let section_index = usize::from(section.section_index());

            let Some(target) = layer.sections_mut().get_mut(section_index) else {
                tracing::warn!(
                    layer = layer_name,
                    section_index,
                    "Persisted light section index is outside world light range"
                );
                continue;
            };

            let Some(restored) = Self::persistent_to_light_section(section) else {
                continue;
            };
            *target = restored;
        }
    }

    pub(super) fn persistent_to_light_section(
        persistent: &PersistentLightSection,
    ) -> Option<LightSection> {
        match persistent {
            PersistentLightSection::VisibleHomogeneous { value, .. } => {
                Some(LightSection::visible(LightSectionData::homogeneous(*value)))
            }
            PersistentLightSection::VisiblePacked { data, .. } => Some(LightSection::visible(
                Self::persistent_light_bytes_to_data(data),
            )),
            PersistentLightSection::InternalHomogeneous { value, .. } => {
                let value = *value & MAX_LIGHT_LEVEL;
                (value != 0).then(|| LightSection::internal(LightSectionData::homogeneous(value)))
            }
            PersistentLightSection::InternalPacked { data, .. } => {
                let restored = Self::persistent_light_bytes_to_data(data);
                if restored.is_all_zero() {
                    None
                } else {
                    Some(LightSection::internal(restored))
                }
            }
        }
    }

    pub(super) fn persistent_light_bytes_to_data(
        bytes: &[u8; super::DATA_LAYER_SIZE],
    ) -> LightSectionData {
        if let Some(value) = homogeneous_packed_light_value(bytes) {
            LightSectionData::homogeneous(value)
        } else {
            LightSectionData::Packed(Box::new(*bytes))
        }
    }
}
