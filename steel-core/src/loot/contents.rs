use std::io;

use steel_registry::{
    ItemStackTemplate,
    data_components::vanilla_components::{
        BUNDLE_CONTENTS, BundleContents, CHARGED_PROJECTILES, CONTAINER, ChargedProjectiles,
        ItemContainerContents,
    },
    item_stack::ItemStack,
};

use super::OperationError;
use crate::behavior::ITEM_BEHAVIORS;

/// Item components with Vanilla's container-content operations.
pub(super) enum ContainerComponent {
    Container,
    BundleContents,
    ChargedProjectiles,
}

impl ContainerComponent {
    pub(super) fn item_copies(&self, item: &ItemStack) -> Option<Vec<ItemStack>> {
        match self {
            Self::Container => item.get(CONTAINER).map(|contents| {
                contents
                    .items()
                    .iter()
                    .map(|slot| {
                        slot.as_ref()
                            .map_or_else(ItemStack::empty, ItemStackTemplate::create)
                    })
                    .collect()
            }),
            Self::BundleContents => item.get(BUNDLE_CONTENTS).map(|contents| {
                contents
                    .items()
                    .iter()
                    .map(ItemStackTemplate::create)
                    .collect()
            }),
            Self::ChargedProjectiles => item.get(CHARGED_PROJECTILES).map(|contents| {
                contents
                    .items()
                    .iter()
                    .map(ItemStackTemplate::create)
                    .collect()
            }),
        }
    }

    pub(super) fn set_contents(
        &self,
        item: &mut ItemStack,
        contents: Vec<ItemStack>,
    ) -> Result<(), OperationError> {
        self.try_set_contents(item, contents)
            .map_err(|error| OperationError::InvalidContents(error.to_string()))
    }

    fn try_set_contents(&self, item: &mut ItemStack, contents: Vec<ItemStack>) -> io::Result<()> {
        match self {
            Self::Container => item.set(CONTAINER, ItemContainerContents::from_items(&contents)?),
            Self::BundleContents => {
                let eligible = contents.into_iter().filter(|stack| {
                    !stack.is_empty()
                        && ITEM_BEHAVIORS
                            .get_behavior(stack.item())
                            .can_fit_inside_container_items()
                });
                item.set(BUNDLE_CONTENTS, BundleContents::from_items(eligible)?);
            }
            Self::ChargedProjectiles => {
                let templates = contents
                    .iter()
                    .filter(|stack| !stack.is_empty())
                    .map(ItemStackTemplate::from_stack)
                    .collect::<io::Result<_>>()?;
                item.set(CHARGED_PROJECTILES, ChargedProjectiles::new(templates)?);
            }
        }
        Ok(())
    }
}
