//! Moves recipe-book ingredients from the player inventory into a menu's input slots.
//!
//! Based on vanilla's `ServerPlaceRecipe`, `PlaceRecipeHelper` and `StackedContents`.

use steel_registry::data_components::vanilla_components::CUSTOM_NAME;
use steel_registry::item_stack::ItemStack;
use steel_registry::items::ItemRef;
use steel_registry::recipe::{
    CookingRecipe, CraftingInput, CraftingRecipe, Ingredient, PlacementInfo, RecipeMatches as _,
    RecipeTypeEntryRef, SingleItemRecipeInput, UntypedRecipeRef,
};

use crate::inventory::lock::{ContainerId, ContainerLockGuard};
use crate::inventory::menu::{MenuBehavior, Section};
use crate::player::Player;
use crate::player::player_inventory::{PlayerInventory, Prediction};

/// The slots a menu offers to the recipe book.
pub struct RecipeGrid {
    /// The recipe type this menu processes.
    pub station: RecipeTypeEntryRef,
    /// Input grid width.
    pub width: usize,
    /// Input grid height.
    pub height: usize,
    /// Input slots in row-major order.
    pub input: Section,
    /// Fuel and result slots, for furnace-family menus.
    pub furnace: Option<FurnaceSlots>,
}

/// The furnace slots outside the input grid.
pub struct FurnaceSlots {
    /// The fuel slot.
    pub fuel: Section,
    /// The result slot, emptied together with the input.
    pub result: Section,
}

/// What the client has to be told after a placement attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceOutcome {
    /// The regular slot sync covers everything.
    Done,
    /// Ingredients are missing, so the recipe is shown as a ghost.
    Ghost,
}

/// Places one set of ingredients for `recipe`, one more set when it is already
/// laid out, or as many as possible with `use_max_items`.
pub(crate) fn place_recipe(
    behavior: &MenuBehavior,
    grid: &RecipeGrid,
    guard: &mut ContainerLockGuard,
    recipe: UntypedRecipeRef,
    use_max_items: bool,
    player: &Player,
    allow_dropping: bool,
) -> PlaceOutcome {
    let Some(placement) = recipe
        .data()
        .properties()
        .and_then(|properties| properties.placement.as_ref())
        .filter(|placement| !placement.is_impossible_to_place())
    else {
        return PlaceOutcome::Done;
    };
    if recipe.recipe_type() != grid.station || !fits(recipe, grid) {
        return PlaceOutcome::Done;
    }

    Placer {
        behavior,
        grid,
        guard,
        player,
        inventory: ContainerId::from_arc(&player.inventory),
    }
    .place(recipe, placement, use_max_items, allow_dropping)
}

/// Width and height of the recipe inside the grid. Only shaped recipes are
/// smaller than the grid they are placed in.
fn recipe_size(recipe: UntypedRecipeRef, grid: &RecipeGrid) -> (usize, usize) {
    match recipe.downcast_data::<CraftingRecipe>() {
        Some(CraftingRecipe::Shaped(shaped)) => (shaped.width, shaped.height),
        _ => (grid.width, grid.height),
    }
}

/// Only shaped recipes are limited. Map cloning lists nine slots whatever the
/// number of copies, and vanilla places as many of them as the grid holds.
fn fits(recipe: UntypedRecipeRef, grid: &RecipeGrid) -> bool {
    let (width, height) = recipe_size(recipe, grid);
    width <= grid.width && height <= grid.height
}

fn is_usable_for_crafting(stack: &ItemStack) -> bool {
    !stack.is_damaged() && !stack.is_enchanted() && !stack.has(CUSTOM_NAME)
}

struct Placer<'a> {
    behavior: &'a MenuBehavior,
    grid: &'a RecipeGrid,
    guard: &'a mut ContainerLockGuard,
    player: &'a Player,
    inventory: ContainerId,
}

impl Placer<'_> {
    fn place(
        &mut self,
        recipe: UntypedRecipeRef,
        placement: &PlacementInfo,
        use_max_items: bool,
        allow_dropping: bool,
    ) -> PlaceOutcome {
        if !allow_dropping && !self.can_clear_grid() {
            return PlaceOutcome::Done;
        }

        let picker = Picker::new(&placement.ingredients, self.available_items());
        if picker.pick(1).is_none() {
            self.clear_grid();
            return PlaceOutcome::Ghost;
        }

        let biggest = picker.biggest_amount();
        let placed = self.input_stacks();
        let already_placed = self.matches_input(recipe, &placed);
        let occupied = placed.iter().filter(|stack| !stack.is_empty());
        if already_placed
            && occupied
                .clone()
                .any(|stack| biggest.min(stack.max_stack_size()) <= stack.count())
        {
            return PlaceOutcome::Done;
        }

        let mut amount = if use_max_items {
            biggest
        } else if already_placed {
            occupied
                .map(ItemStack::count)
                .min()
                .map_or(1, |smallest| smallest + 1)
        } else {
            1
        };
        // A smaller amount can select other items, with a smaller stack size.
        let items = loop {
            let Some(items) = picker.pick(amount) else {
                return PlaceOutcome::Done;
            };
            let capped = items
                .iter()
                .map(|&item| ItemStack::new(item).max_stack_size())
                .fold(amount, i32::min);
            if capped == amount {
                break items;
            }
            amount = capped;
        };

        self.clear_grid();
        let size = recipe_size(recipe, self.grid);
        let cells = grid_cells(
            (self.grid.width, self.grid.height),
            size,
            placement.slots_to_ingredient.len(),
        );
        for (cell, ingredient) in cells.into_iter().zip(&placement.slots_to_ingredient) {
            if let Some(ingredient) = *ingredient {
                self.fill_slot(self.grid.input.start() + cell, items[ingredient], amount);
            }
        }
        PlaceOutcome::Done
    }

    fn stack(&self, slot: usize) -> &ItemStack {
        self.behavior.slots()[slot].get_item(self.guard)
    }

    fn input_stacks(&self) -> Vec<ItemStack> {
        (self.grid.input.start()..self.grid.input.end())
            .map(|slot| self.stack(slot).clone())
            .collect()
    }

    /// The 36 main inventory slots.
    fn main_items(&self) -> &[ItemStack] {
        let Some(inventory) = self.guard.get(self.inventory) else {
            return &[];
        };
        &inventory.items()[..PlayerInventory::INVENTORY_SIZE]
    }

    fn matches_input(&self, recipe: UntypedRecipeRef, placed: &[ItemStack]) -> bool {
        if let Some(data) = recipe.downcast_data::<CraftingRecipe>() {
            let positioned =
                CraftingInput::positioned(self.grid.width, self.grid.height, placed.to_vec());
            return data.matches(&positioned.input);
        }
        recipe
            .downcast_data::<CookingRecipe>()
            .zip(placed.first())
            .is_some_and(|(data, stack)| data.matches(&SingleItemRecipeInput::new(stack.clone())))
    }

    /// Counts of every item that can be used, including those already in the menu.
    fn available_items(&self) -> Vec<(ItemRef, i32)> {
        let mut items: Vec<(ItemRef, i32)> = Vec::new();
        let mut account = |stack: &ItemStack| {
            if stack.is_empty() {
                return;
            }
            let count = stack.count().min(stack.max_stack_size());
            match items.iter_mut().find(|(item, _)| *item == stack.item) {
                Some((_, total)) => *total += count,
                None => items.push((stack.item, count)),
            }
        };

        self.main_items()
            .iter()
            .filter(|stack| is_usable_for_crafting(stack))
            .for_each(&mut account);
        // Vanilla counts all three furnace slots, without the usability check.
        let input = self.grid.input.start()..self.grid.input.end();
        if let Some(furnace) = &self.grid.furnace {
            for slot in input
                .chain(furnace.fuel.start()..furnace.fuel.end())
                .chain(furnace.result.start()..furnace.result.end())
            {
                account(self.stack(slot));
            }
        } else {
            for slot in input {
                let stack = self.stack(slot);
                if is_usable_for_crafting(stack) {
                    account(stack);
                }
            }
        }
        items
    }

    /// Vanilla `testClearGrid`: whether the input slots look returnable. It only
    /// asks for a matching stack with some room, so a remainder can still drop.
    fn can_clear_grid(&self) -> bool {
        let Some(inventory) = self.guard.get(self.inventory) else {
            return false;
        };
        let has_room_for = |stack: &ItemStack| {
            (0..PlayerInventory::INVENTORY_SIZE)
                .chain([PlayerInventory::SLOT_OFFHAND])
                .map(|slot| inventory.get_item(slot))
                .any(|existing| {
                    !existing.is_empty()
                        && existing.is_stackable()
                        && existing.count() < inventory.get_max_stack_size_for_item(existing)
                        && ItemStack::is_same_item_same_components(existing, stack)
                })
        };
        let free_slots = self
            .main_items()
            .iter()
            .filter(|stack| stack.is_empty())
            .count();

        let mut new_stacks: Vec<ItemStack> = Vec::new();
        for stack in self.input_stacks() {
            if stack.is_empty() || has_room_for(&stack) {
                continue;
            }
            if let Some(pending) = new_stacks.iter_mut().find(|pending| {
                ItemStack::is_same_item(pending, &stack)
                    && pending.count() + stack.count() <= pending.max_stack_size()
            }) {
                pending.grow(stack.count());
            } else if new_stacks.len() >= free_slots {
                return false;
            } else {
                new_stacks.push(stack);
            }
        }
        true
    }

    /// Returns the input slots, and a furnace's result, to the player.
    fn clear_grid(&mut self) {
        let result = self
            .grid
            .furnace
            .as_ref()
            .map_or(0..0, |furnace| furnace.result.start()..furnace.result.end());
        for slot in (self.grid.input.start()..self.grid.input.end()).chain(result) {
            let stack = self.stack(slot).clone();
            if stack.is_empty() {
                continue;
            }
            // Emptied first: returning the stack can release the container locks.
            self.behavior.slots()[slot].set_item(self.guard, ItemStack::empty());
            self.player
                .add_item_or_drop_with_guard(self.guard, stack, Prediction::ServerOnly);
        }
    }

    /// Moves up to `amount` of `item` from the inventory into one input slot.
    fn fill_slot(&mut self, slot: usize, item: ItemRef, amount: i32) {
        let mut remaining = amount;
        while remaining > 0 {
            let mut target = self.stack(slot).clone();
            let Some(source) = self.main_items().iter().position(|stack| {
                !stack.is_empty()
                    && stack.item == item
                    && is_usable_for_crafting(stack)
                    && (target.is_empty()
                        || ItemStack::is_same_item_same_components(&target, stack))
            }) else {
                return;
            };
            let Some(inventory) = self.guard.get_mut(self.inventory) else {
                return;
            };
            let taken = inventory.remove_item(source, remaining);
            inventory.set_changed();
            remaining -= taken.count();
            if target.is_empty() {
                target = taken;
            } else {
                target.grow(taken.count());
            }
            self.behavior.slots()[slot].set_item(self.guard, target);
        }
    }
}

/// Assigns available items to ingredients. Ingredients can accept overlapping
/// sets of items, so this is a bipartite matching and not a first fit.
struct Picker {
    items: Vec<(ItemRef, i32)>,
    /// For each ingredient, whether it accepts the item at the same index.
    accepts: Vec<Vec<bool>>,
}

impl Picker {
    fn new(ingredients: &[Ingredient], items: Vec<(ItemRef, i32)>) -> Self {
        let stacks: Vec<_> = items
            .iter()
            .map(|&(item, _)| ItemStack::new(item))
            .collect();
        let accepts = ingredients
            .iter()
            .map(|ingredient| stacks.iter().map(|stack| ingredient.test(stack)).collect())
            .collect();
        Self { items, accepts }
    }

    /// Picks one item per ingredient so that `amount` crafts are covered.
    fn pick(&self, amount: i32) -> Option<Vec<ItemRef>> {
        if amount <= 0 {
            return None;
        }
        let mut assigned = vec![None; self.accepts.len()];
        for ingredient in 0..self.accepts.len() {
            let mut visited = vec![false; self.items.len()];
            if !self.assign(ingredient, amount, &mut assigned, &mut visited) {
                return None;
            }
        }
        assigned
            .into_iter()
            .map(|item| item.map(|item: usize| self.items[item].0))
            .collect()
    }

    fn assign(
        &self,
        ingredient: usize,
        amount: i32,
        assigned: &mut [Option<usize>],
        visited: &mut [bool],
    ) -> bool {
        for item in 0..self.items.len() {
            if visited[item] || !self.accepts[ingredient][item] {
                continue;
            }
            visited[item] = true;
            let holders: Vec<usize> = (0..assigned.len())
                .filter(|&holder| assigned[holder] == Some(item))
                .collect();
            let capacity = (self.items[item].1 / amount) as usize;
            if holders.len() < capacity
                || holders
                    .into_iter()
                    .any(|holder| self.assign(holder, amount, assigned, visited))
            {
                assigned[ingredient] = Some(item);
                return true;
            }
        }
        false
    }

    /// The largest amount [`Self::pick`] can cover, or 0.
    fn biggest_amount(&self) -> i32 {
        let mut low = 0;
        let mut high = self
            .accepts
            .iter()
            .map(|accepts| {
                self.items
                    .iter()
                    .zip(accepts)
                    .filter(|(_, accepted)| **accepted)
                    .map(|((_, count), _)| *count)
                    .max()
                    .unwrap_or(0)
            })
            .min()
            .unwrap_or(0);
        while low < high {
            let middle = low + (high - low + 1) / 2;
            if self.pick(middle).is_some() {
                low = middle;
            } else {
                high = middle - 1;
            }
        }
        low
    }
}

/// Vanilla `PlaceRecipeHelper.placeRecipe`: the grid index of each recipe slot,
/// centering recipes smaller than half the grid.
fn grid_cells(grid: (usize, usize), recipe: (usize, usize), count: usize) -> Vec<usize> {
    let offset = |grid: usize, recipe: usize| {
        if recipe * 2 < grid {
            (grid - recipe) / 2
        } else {
            0
        }
    };
    let (left, top) = (offset(grid.0, recipe.0), offset(grid.1, recipe.1));
    (0..recipe.1)
        .flat_map(|y| (0..recipe.0).map(move |x| (x, y)))
        .map(|(x, y)| (top + y) * grid.0 + left + x)
        .take(count)
        .collect()
}

#[cfg(test)]
mod tests {
    use steel_registry::{init_vanilla_registry, vanilla_items};

    use super::*;

    #[test]
    fn picker_reassigns_overlapping_ingredients() {
        init_vanilla_registry();
        let oak: ItemRef = &vanilla_items::OAK_PLANKS;
        let birch: ItemRef = &vanilla_items::BIRCH_PLANKS;
        let either = Ingredient::Choice(Box::leak(Box::new([oak, birch])));
        let picker = Picker::new(&[either, Ingredient::Item(oak)], vec![(oak, 5), (birch, 3)]);

        assert_eq!(picker.pick(3), Some(vec![birch, oak]));
        assert_eq!(picker.biggest_amount(), 3);
        assert_eq!(picker.pick(4), None);
    }
}
