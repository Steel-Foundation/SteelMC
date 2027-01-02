use steel_utils::random::{RandomSource, legacy_random::LegacyRandom};

use super::{LootTable, OperationError, OperationResult};
use crate::world::World;

impl World {
    /// Selects the saved seed, domain sequence, or live world stream in vanilla order.
    /// Generation and container placement must both complete inside the callback.
    /// `None` represents vanilla's unregistered empty fallback table.
    pub fn with_loot_random<T>(
        &self,
        table: Option<&LootTable>,
        seed: i64,
        use_random: impl FnOnce(&mut RandomSource) -> OperationResult<T>,
    ) -> OperationResult<T> {
        if seed != 0 {
            return use_random(&mut RandomSource::Legacy(LegacyRandom::from_seed(
                seed as u64,
            )));
        }
        if let Some(key) = table.and_then(|table| table.random_sequence.as_ref()) {
            let sequences = self.random_sequences.read().as_ref().cloned().ok_or(
                OperationError::RandomUnavailable("world is not bound to its domain sequences"),
            )?;
            return sequences.with_random(key, use_random);
        }
        self.loot_random.with_random(use_random)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, Barrier},
        thread,
    };

    use steel_utils::random::Random as _;

    use crate::{
        loot::{random_sequences::RandomSequences, vanilla_loot_tables},
        test_support::test_domain,
    };

    #[test]
    fn worlds_ticking_in_parallel_draw_whole_evaluations_from_their_shared_sequence() {
        const EVALUATIONS: usize = 200;
        const DRAWS: usize = 8;

        let worlds = test_domain("shared_loot", &["overworld", "nether"]);
        let overworld = worlds.default_world("shared_loot").expect("primary world");
        let sequences = Arc::new(RandomSequences::new_for_test(overworld.seed()));
        let table = &vanilla_loot_tables::CHESTS_SPAWN_BONUS_CHEST;
        let key = table.random_sequence.as_ref().expect("named sequence");
        let start = Barrier::new(2);
        let mut drawn = thread::scope(|scope| {
            let workers = worlds
                .values()
                .map(|world| {
                    *world.random_sequences.write() = Some(Arc::clone(&sequences));
                    let start = &start;
                    scope.spawn(move || {
                        start.wait();
                        (0..EVALUATIONS)
                            .map(|_| {
                                world
                                    .with_loot_random(Some(table), 0, |random| {
                                        Ok([(); DRAWS].map(|()| random.next_i64()))
                                    })
                                    .expect("contention must wait instead of failing")
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect::<Vec<_>>();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().expect("world worker"))
                .collect::<Vec<_>>()
        });

        let reference = RandomSequences::new_for_test(overworld.seed());
        let mut expected = (0..EVALUATIONS * 2)
            .map(|_| {
                reference
                    .with_random(key, |random| Ok([(); DRAWS].map(|()| random.next_i64())))
                    .expect("reference draws")
            })
            .collect::<Vec<_>>();
        drawn.sort_unstable();
        expected.sort_unstable();
        assert_eq!(drawn, expected);
    }
}
