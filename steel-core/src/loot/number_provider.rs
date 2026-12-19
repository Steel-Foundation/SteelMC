use steel_registry::{ResolvableFloat, ResolvableInt};

use super::{LootContext, vanilla};

/// A compiled provider whose constant form requires no loot context or random stream.
#[derive(Clone, Copy)]
pub enum ContextNumberProvider<T> {
    /// A fixed value shared by all contexts.
    Constant(T),
    /// A compiled function that can read context and draw randomness.
    Contextual(fn(&mut LootContext<'_>) -> T),
}

impl ContextNumberProvider<i32> {
    /// Resolves an integer literal or provider key, using `default` for a missing key.
    #[must_use]
    pub fn for_int(value: &ResolvableInt, default: i32) -> Self {
        match value {
            ResolvableInt::Constant(value) => Self::Constant(*value),
            ResolvableInt::Reference(key) => {
                vanilla::context_int_provider(key).unwrap_or(Self::Constant(default))
            }
        }
    }

    /// Gets the provider's integer value in this loot context.
    pub fn evaluate(self, context: &mut LootContext<'_>) -> i32 {
        match self {
            Self::Constant(value) => value,
            Self::Contextual(evaluate) => evaluate(context),
        }
    }
}

impl ContextNumberProvider<f32> {
    /// Resolves a float literal or provider key, using `default` for a missing key.
    #[must_use]
    pub fn for_float(value: &ResolvableFloat, default: f32) -> Self {
        match value {
            ResolvableFloat::Constant(value) => Self::Constant(*value),
            ResolvableFloat::Reference(key) => {
                vanilla::context_float_provider(key).unwrap_or(Self::Constant(default))
            }
        }
    }

    /// Gets the float value, returning zero for a non-finite contextual result.
    pub fn evaluate(self, context: &mut LootContext<'_>) -> f32 {
        match self {
            Self::Constant(value) => value,
            Self::Contextual(evaluate) => {
                let value = evaluate(context);
                if value.is_finite() { value } else { 0.0 }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::{init_vanilla_registry, vanilla_blocks};
    use steel_utils::{Identifier, random::Random as _, random::legacy_random::LegacyRandom};

    use super::*;

    #[test]
    fn number_provider_cooking_uses_the_block_context() {
        init_vanilla_registry();
        let burn_time = ResolvableInt::reference(Identifier::vanilla_static("cooking/time_bamboo"));
        let speed = ResolvableFloat::reference(Identifier::vanilla_static("cooking/speed_default"));
        let mut random = LegacyRandom::from_seed(1);

        for (block, expected_burn_time, expected_speed) in [
            (&vanilla_blocks::FURNACE, 50, 1.0),
            (&vanilla_blocks::BLAST_FURNACE, 25, 2.0),
            (&vanilla_blocks::SMOKER, 25, 2.0),
        ] {
            let mut context = LootContext::new(&mut random).with_block_state(block.default_state());
            assert_eq!(
                ContextNumberProvider::for_int(&burn_time, 0).evaluate(&mut context),
                expected_burn_time
            );
            assert_eq!(
                ContextNumberProvider::for_float(&speed, 1.0).evaluate(&mut context),
                expected_speed
            );
        }
    }

    #[test]
    fn number_provider_dispatcher_draws_only_when_the_default_is_selected() {
        init_vanilla_registry();
        let uses = ResolvableInt::reference(Identifier::vanilla_static("compostable/low"));
        let provider = ContextNumberProvider::for_int(&uses, 0);
        let mut random = LegacyRandom::from_seed(1);
        let mut expected = LegacyRandom::from_seed(1);

        let mut context = LootContext::new(&mut random)
            .with_block_state(vanilla_blocks::COMPOSTER.default_state());
        assert_eq!(provider.evaluate(&mut context), 1);
        assert_eq!(random.get_seed(), expected.get_seed());

        let expected_result = i32::from(expected.next_i32_bounded(100) < 30);
        let mut context =
            LootContext::new(&mut random).with_block_state(vanilla_blocks::FURNACE.default_state());
        assert_eq!(provider.evaluate(&mut context), expected_result);
        assert_eq!(random.get_seed(), expected.get_seed());
    }
}
