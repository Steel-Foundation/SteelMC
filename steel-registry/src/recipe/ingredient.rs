//! Ingredient matching for recipes.

use crate::{
    REGISTRY, RegistryHolderSet, TagRef, TaggedRegistryExt,
    item_stack::ItemStack,
    items::{Item, ItemRef, ItemRegistry},
};

/// Represents what items can satisfy a recipe slot.
/// Matches Java's `Ingredient` class.
#[derive(Debug, Clone)]
pub enum Ingredient {
    /// Matches nothing (empty slot required).
    Empty,
    /// Matches a single specific item.
    Item(ItemRef),
    /// Matches any item in a tag.
    Tag(TagRef<Item>),
    /// Matches any of the listed items (OR).
    Choice(&'static [ItemRef]),
}

impl Ingredient {
    /// Tests if the given item stack satisfies this ingredient.
    #[must_use]
    pub fn test(&self, stack: &ItemStack) -> bool {
        match self {
            Self::Empty => stack.is_empty(),
            Self::Item(item) => !stack.is_empty() && *item == stack.item,
            Self::Tag(tag) => {
                if stack.is_empty() {
                    return false;
                }
                REGISTRY.items.is_in_tag(stack.item, *tag)
            }
            Self::Choice(items) => {
                if stack.is_empty() {
                    return false;
                }
                items.contains(&stack.item)
            }
        }
    }

    /// Returns true if this ingredient matches an empty slot.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    /// Returns all items that could satisfy this ingredient (for recipe book display).
    #[must_use]
    pub fn get_items(&self) -> Vec<ItemRef> {
        self.collect_items(|tag| REGISTRY.items.get_tag(tag).unwrap_or_default())
    }

    pub(super) fn items_in(&self, items: &ItemRegistry) -> Vec<ItemRef> {
        self.collect_items(|tag| items.get_tag(tag).unwrap_or_default())
    }

    #[must_use]
    pub fn to_holder_set(&self) -> RegistryHolderSet<Item> {
        match self {
            Self::Empty => RegistryHolderSet::Direct(Vec::new()),
            Self::Item(item) => RegistryHolderSet::Direct(vec![*item]),
            Self::Tag(tag) => RegistryHolderSet::from_tag(*tag),
            Self::Choice(items) => RegistryHolderSet::Direct(items.to_vec()),
        }
    }

    fn collect_items(&self, tag_items: impl FnOnce(TagRef<Item>) -> Vec<ItemRef>) -> Vec<ItemRef> {
        match self {
            Self::Empty => Vec::new(),
            Self::Item(item) => vec![*item],
            Self::Tag(tag) => tag_items(tag),
            Self::Choice(items) => items.to_vec(),
        }
    }

    /// Compares two ingredients for equality (used for symmetry detection).
    #[must_use]
    pub fn eq_ingredient(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Empty, Self::Empty) => true,
            (Self::Item(a), Self::Item(b)) => a == b,
            (Self::Tag(a), Self::Tag(b)) => a == b,
            (Self::Choice(a), Self::Choice(b)) => {
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x == y)
            }
            _ => false,
        }
    }
}
