use std::{marker::PhantomData, sync::Arc};

use rustc_hash::FxHashMap;

use steel_utils::{Downcast as _, DowncastType, DowncastTypeKey, ErasedType, Identifier};

use crate::advancement::registry::AdvancementIdx;

pub struct ImpossibleTrigger;

// SAFETY: This Steel-owned key uniquely identifies ImpossibleTrigger in the process.
unsafe impl DowncastType for ImpossibleTrigger {
    const TYPE_KEY: DowncastTypeKey =
        DowncastTypeKey::new("steel:advancement/criterion/impossible");
}

impl CriterionTriggerInstance for ImpossibleTrigger {
    type Context<'a> = ();

    fn matches(&self, _: &Self::Context<'_>) -> bool {
        false
    }
}

pub trait CriterionTriggerInstance: DowncastType + Send + Sync {
    type Context<'a>;
    fn matches(&self, ctx: &Self::Context<'_>) -> bool;
}

/// Object-safe erasure blanket-implemented for every [`DowncastType`].
pub trait ErasedCriterionInstance: ErasedType + Send + Sync {}

impl<T: CriterionTriggerInstance> ErasedCriterionInstance for T {}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct TriggerId(u32);

/// Placeholder trigger reserved for criteria whose predicate compiler is not yet implemented.
pub const IMPOSSIBLE_TRIGGER: TriggerType<ImpossibleTrigger> = TriggerType::new(TriggerId(0));

pub struct TriggerType<T> {
    id: TriggerId,
    _marker: PhantomData<fn() -> T>,
}

impl<T> TriggerType<T> {
    const fn new(id: TriggerId) -> Self {
        Self {
            id,
            _marker: PhantomData,
        }
    }
}

impl<T> Clone for TriggerType<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for TriggerType<T> {}

type ErasedInstance = Arc<dyn ErasedCriterionInstance>;

pub struct Criterion {
    trigger: TriggerId,
    instance: ErasedInstance,
}

impl Criterion {
    pub fn new<T: CriterionTriggerInstance>(ty: &TriggerType<T>, instance: T) -> Self {
        Self {
            trigger: ty.id,
            instance: Arc::new(instance),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TriggerInstanceKey {
    pub advancement: AdvancementIdx,
    pub criterion: u16,
}

/// Criterion instances grouped by trigger, downcast with deterministic type keys.
#[derive(Default)]
pub struct CriterionStore {
    instances: FxHashMap<TriggerId, FxHashMap<TriggerInstanceKey, ErasedInstance>>,
}

impl CriterionStore {
    pub fn insert(&mut self, criterion: Criterion, key: TriggerInstanceKey) {
        self.instances
            .entry(criterion.trigger)
            .or_default()
            .insert(key, criterion.instance);
    }

    pub fn remove(&mut self, trigger: TriggerId, key: &TriggerInstanceKey) {
        if let Some(bucket) = self.instances.get_mut(&trigger) {
            bucket.remove(key);
            if bucket.is_empty() {
                self.instances.remove(&trigger);
            }
        }
    }

    /// Evaluates every instance registered for `ty` against `ctx`.
    pub fn matches<'a, T: CriterionTriggerInstance>(
        &'a self,
        ty: TriggerType<T>,
        ctx: &'a T::Context<'_>,
    ) -> impl Iterator<Item = TriggerInstanceKey> + 'a {
        self.instances
            .get(&ty.id)
            .into_iter()
            .flat_map(|bucket| bucket.iter())
            .filter_map(move |(key, instance)| {
                instance
                    .downcast_ref::<T>()
                    .is_some_and(|typed| typed.matches(ctx))
                    .then_some(*key)
            })
    }
}

pub struct TriggerRegistry {
    ids: FxHashMap<Identifier, (TriggerId, DowncastTypeKey)>,
    next_id: u32,
}

impl Default for TriggerRegistry {
    fn default() -> Self {
        let mut ids = FxHashMap::default();
        ids.insert(
            Identifier::new_static("steel", "impossible"),
            (TriggerId(0), ImpossibleTrigger::TYPE_KEY),
        );
        Self { ids, next_id: 1 }
    }
}

impl TriggerRegistry {
    pub fn register<T: CriterionTriggerInstance>(
        &mut self,
        name: Identifier,
    ) -> Option<TriggerType<T>> {
        if self.ids.contains_key(&name) {
            return None;
        }
        let id = TriggerId(self.next_id);
        self.next_id += 1;
        self.ids.insert(name, (id, T::TYPE_KEY));
        Some(TriggerType {
            id,
            _marker: PhantomData,
        })
    }

    pub fn get<T: CriterionTriggerInstance>(&self, name: &Identifier) -> Option<TriggerType<T>> {
        let &(id, type_key) = self.ids.get(name)?;
        (type_key == T::TYPE_KEY).then(|| TriggerType {
            id,
            _marker: PhantomData,
        })
    }
}

#[cfg(test)]
mod tests {
    use steel_utils::Identifier;

    use super::*;

    struct Alpha {
        expected: i32,
    }
    struct Beta;

    // SAFETY: These test-only keys uniquely identify their respective concrete types.
    unsafe impl DowncastType for Alpha {
        const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:test/criterion/alpha");
    }
    // SAFETY: These test-only keys uniquely identify their respective concrete types.
    unsafe impl DowncastType for Beta {
        const TYPE_KEY: DowncastTypeKey = DowncastTypeKey::new("steel:test/criterion/beta");
    }

    impl CriterionTriggerInstance for Alpha {
        type Context<'a> = i32;

        fn matches(&self, ctx: &Self::Context<'_>) -> bool {
            *ctx == self.expected
        }
    }

    impl CriterionTriggerInstance for Beta {
        type Context<'a> = i32;

        fn matches(&self, _: &Self::Context<'_>) -> bool {
            true
        }
    }

    #[test]
    fn matches_dispatch_by_type_key_without_panicking_on_mismatch() {
        let mut registry = TriggerRegistry::default();
        let alpha = registry
            .register::<Alpha>(Identifier::new_static("steel", "test/alpha"))
            .expect("alpha trigger is unregistered");
        let beta = registry
            .register::<Beta>(Identifier::new_static("steel", "test/beta"))
            .expect("beta trigger is unregistered");
        assert!(
            registry
                .get::<Alpha>(&Identifier::new_static("steel", "test/beta"))
                .is_none()
        );

        let key = TriggerInstanceKey {
            advancement: AdvancementIdx::new(0),
            criterion: 1,
        };
        let mut store = CriterionStore::default();
        store.insert(Criterion::new(&alpha, Alpha { expected: 7 }), key);
        // Deliberately erased under alpha's trigger id to exercise key-based rejection.
        store.insert(
            Criterion {
                trigger: alpha.id,
                instance: Arc::new(Beta),
            },
            TriggerInstanceKey {
                advancement: AdvancementIdx::new(1),
                criterion: 0,
            },
        );
        store.insert(Criterion::new(&beta, Beta), key);

        assert_eq!(store.matches(alpha, &7).collect::<Vec<_>>(), vec![key]);
        assert!(store.matches(alpha, &8).next().is_none());
    }
}
