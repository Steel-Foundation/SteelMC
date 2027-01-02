use steel_registry::{REGISTRY, init_vanilla_registry, vanilla_blocks};
use steel_utils::BlockStateId;
use steel_utils::random::legacy_random::LegacyRandom;
use steel_worldgen::density_functions::overworld::OverworldNoiseSettings;

use super::*;

struct SpawnRuleLevel {
    below_pos: BlockPos,
    below_state: BlockStateId,
    raw_brightness: u8,
}

impl LevelReader for SpawnRuleLevel {
    fn get_block_state(&self, pos: BlockPos) -> BlockStateId {
        if pos == self.below_pos {
            return self.below_state;
        }

        REGISTRY.blocks.get_default_state_id(&vanilla_blocks::AIR)
    }

    fn raw_brightness(&self, _pos: BlockPos, _sky_darkening: u8) -> u8 {
        self.raw_brightness
    }

    fn min_y(&self) -> i32 {
        OverworldNoiseSettings::MIN_Y
    }

    fn height(&self) -> i32 {
        OverworldNoiseSettings::HEIGHT
    }

    fn sea_level(&self) -> i32 {
        OverworldNoiseSettings::SEA_LEVEL
    }
}

fn spawn_rule_level(block_below: BlockStateId, raw_brightness: u8) -> SpawnRuleLevel {
    SpawnRuleLevel {
        below_pos: BlockPos::new(0, 63, 0),
        below_state: block_below,
        raw_brightness,
    }
}

fn natural_spawn(level: &SpawnRuleLevel, reason: EntitySpawnReason) -> bool {
    check_animal_spawn_rules(
        &vanilla_entities::PIG,
        level,
        reason,
        BlockPos::new(0, 64, 0),
        &mut RandomSource::Legacy(LegacyRandom::from_seed(0)),
    )
}

#[test]
fn animal_spawn_rules_require_spawnable_block_tag() {
    init_vanilla_registry();
    let level = spawn_rule_level(vanilla_blocks::STONE.default_state(), 15);
    assert!(!natural_spawn(&level, EntitySpawnReason::Natural));
}

#[test]
fn animal_spawn_rules_require_raw_brightness_above_eight() {
    init_vanilla_registry();
    let dark = spawn_rule_level(vanilla_blocks::GRASS_BLOCK.default_state(), 8);
    assert!(!natural_spawn(&dark, EntitySpawnReason::Natural));

    let lit = spawn_rule_level(vanilla_blocks::GRASS_BLOCK.default_state(), 9);
    assert!(natural_spawn(&lit, EntitySpawnReason::Natural));
}

#[test]
fn animal_spawn_rules_trial_spawner_ignores_light() {
    init_vanilla_registry();
    let level = spawn_rule_level(vanilla_blocks::GRASS_BLOCK.default_state(), 0);
    assert!(natural_spawn(&level, EntitySpawnReason::TrialSpawner));
}
