//! Steel domain switch command.

use std::{mem, ops::Range, sync::Arc};

use text_components::TextComponent;

use steel_registry::{
    data_components::vanilla_components::{CUSTOM_NAME, ENCHANTMENT_GLINT_OVERRIDE},
    vanilla_dimension_types, vanilla_items, vanilla_menu_types,
};
use steel_utils::Identifier;

use super::position::{ensure_spawnable_position, finite_rotation, wrap_rotation};
use crate::command::{
    brigadier::{CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime, argument,
        literal,
    },
    registration::CommandRegistration,
};
use crate::permission::GAMEMASTERS_COLLECTION;
use crate::{
    entity::Entity as _,
    inventory::{menu::GRID_WIDTH, prelude::*},
    portal::{PreparedSpawn, WorldEntry},
    server::Server,
    world::World,
};

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::from_steel("domain"), |_| command())
        .permission_collection(GAMEMASTERS_COLLECTION)
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("domain")
        .executes(|ctx: &SteelCommandContext<CommandSource>| {
            let Some(player) = ctx.source().player() else {
                return Err(CommandSyntaxError::dynamic(
                    "you cannot use this command from the console",
                ));
            };
            let server = Arc::clone(ctx.source().server());
            let player = Arc::clone(player);
            let menu_player = Arc::clone(&player);

            player.open_menu("Domains", move |context| {
                domain_menu(
                    context.container_id,
                    menu_player,
                    context.world,
                    &server,
                    DomainMenuState::default(),
                )
            });

            Ok(1)
        })
        .then(
            argument("world", SteelArgumentType::world())
                .executes(switch_world)
                .then(
                    argument("location", SteelArgumentType::vec3(true))
                        .executes(switch_world_to_location)
                        .then(
                            argument("rotation", SteelArgumentType::rotation())
                                .executes(switch_world_to_location_with_rotation),
                        ),
                )
                .then(
                    argument("rotation", SteelArgumentType::rotation())
                        .executes(switch_world_with_rotation),
                ),
        )
}

fn switch_world(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    switch_world_to(context, WorldEntry::Usual)
}

fn switch_world_to_location(
    context: &SteelCommandContext<CommandSource>,
) -> Result<i32, CommandSyntaxError> {
    switch_world_at_location(context, None)
}

fn switch_world_to_location_with_rotation(
    context: &SteelCommandContext<CommandSource>,
) -> Result<i32, CommandSyntaxError> {
    let rotation = context.coordinates("rotation")?.rotation(context.source());
    switch_world_at_location(context, Some(rotation))
}

/// Enters the world as usual, then faces the given rotation.
fn switch_world_with_rotation(
    context: &SteelCommandContext<CommandSource>,
) -> Result<i32, CommandSyntaxError> {
    let player = command_player(context.source())?;
    let rotation = context.coordinates("rotation")?.rotation(context.source());
    let rotation = finite_rotation(rotation, player.rotation());
    switch_world_to(context, WorldEntry::Rotation(wrap_rotation(rotation)))
}

/// Resolves the location like `/teleport`, keeping the player's own rotation if none is given.
fn switch_world_at_location(
    context: &SteelCommandContext<CommandSource>,
    rotation: Option<(f32, f32)>,
) -> Result<i32, CommandSyntaxError> {
    let source = context.source();
    let player = command_player(source)?;
    let position = context.coordinates("location")?.position(source);
    ensure_spawnable_position(position)?;
    let destination = PreparedSpawn {
        position,
        rotation: wrap_rotation(rotation.map_or_else(
            || player.rotation(),
            |rotation| finite_rotation(rotation, player.rotation()),
        )),
    };
    switch_world_to(context, WorldEntry::Exact(destination))
}

fn command_player(source: &CommandSource) -> Result<&Arc<Player>, CommandSyntaxError> {
    source
        .player()
        .ok_or_else(|| CommandSyntaxError::dynamic("This command can only be used by a player"))
}

fn switch_world_to(
    context: &SteelCommandContext<CommandSource>,
    entry: WorldEntry,
) -> Result<i32, CommandSyntaxError> {
    let source = context.source();
    let player = command_player(source)?;
    let world = context.world_argument("world")?;
    let world = world.resolve(source)?;
    source
        .server()
        .queue_player_world_selection(Arc::clone(player), &world, entry)
        .map_err(CommandSyntaxError::dynamic)?;

    let message = match entry {
        WorldEntry::Exact(PreparedSpawn { position, .. }) => format!(
            "Switching to world {} at {:.2} {:.2} {:.2}",
            world.key, position.x, position.y, position.z
        ),
        WorldEntry::Rotation((yaw, pitch)) => format!(
            "Switching to world {} facing {yaw:.1} {pitch:.1}",
            world.key
        ),
        WorldEntry::Usual => format!("Switching to world {}", world.key),
    };
    source.send_success(&TextComponent::plain(message), true);
    Ok(1)
}

const DOMAINS_PER_PAGE: usize = 4;
const WORLDS_PER_PAGE: usize = 5;
const DOMAIN_NAVIGATION_ROW: usize = 5;
const PREVIOUS_PAGE_COLUMN: usize = 6;
const NEXT_PAGE_COLUMN: usize = 7;

#[derive(Default)]
struct DomainMenuState {
    domain_page: usize,
    world_pages: Vec<usize>,
}

#[derive(Clone, Copy)]
enum MenuNavigation {
    PreviousDomain,
    NextDomain,
    PreviousWorld(usize),
    NextWorld(usize),
}

fn page_range(page: &mut usize, item_count: usize, per_page: usize) -> Range<usize> {
    let page_count = item_count.div_ceil(per_page);
    *page = (*page).min(page_count.saturating_sub(1));
    let start = (*page * per_page).min(item_count);
    let end = (start + per_page).min(item_count);
    start..end
}

const fn menu_slot(column: usize, row: usize) -> usize {
    row * GRID_WIDTH + column
}

fn navigation_icon(label: &'static str) -> ItemStack {
    let mut icon = ItemStack::new(&vanilla_items::ARROW);
    icon.set(CUSTOM_NAME, TextComponent::plain(label));
    icon
}

fn paint_domain_navigation(
    g: &mut GridPlacer<'_>,
    navigation: &mut Vec<(usize, MenuNavigation)>,
    domain_page: usize,
    has_next_page: bool,
) {
    if domain_page > 0 {
        g.paint(
            Rect::cell(PREVIOUS_PAGE_COLUMN, DOMAIN_NAVIGATION_ROW),
            navigation_icon("Previous domain page"),
        );
        navigation.push((
            menu_slot(PREVIOUS_PAGE_COLUMN, DOMAIN_NAVIGATION_ROW),
            MenuNavigation::PreviousDomain,
        ));
    }
    if has_next_page {
        g.paint(
            Rect::cell(NEXT_PAGE_COLUMN, DOMAIN_NAVIGATION_ROW),
            navigation_icon("Next domain page"),
        );
        navigation.push((
            menu_slot(NEXT_PAGE_COLUMN, DOMAIN_NAVIGATION_ROW),
            MenuNavigation::NextDomain,
        ));
    }
}

fn domain_menu(
    container_id: u8,
    player: Arc<Player>,
    current_world: &Arc<World>,
    server: &Arc<Server>,
    mut state: DomainMenuState,
) -> Menu {
    let mut b = MenuBuilder::new(&vanilla_menu_types::GENERIC_9X6, container_id);

    let mut domain_names: Vec<String> = server
        .worlds
        .domain_names()
        .map(ToOwned::to_owned)
        .collect();
    domain_names.sort_unstable();
    state.world_pages.resize(domain_names.len(), 0);
    let domain_range = page_range(&mut state.domain_page, domain_names.len(), DOMAINS_PER_PAGE);
    let domain_page = state.domain_page;
    let mut navigation = Vec::new();

    let map: Vec<(Section, Vec<Arc<World>>)> = b.grid(6, |g| {
        g.paint_all(ItemStack::empty());
        g.paint(
            Rect::cols(..).rows(0),
            &vanilla_items::GRAY_STAINED_GLASS_PANE,
        );
        g.paint(
            Rect::cols(..).rows(5),
            &vanilla_items::GRAY_STAINED_GLASS_PANE,
        );
        g.paint(
            Rect::cols(8).rows(..),
            &vanilla_items::GRAY_STAINED_GLASS_PANE,
        );
        g.paint(
            Rect::cols(0).rows(1..5),
            &vanilla_items::GRAY_STAINED_GLASS_PANE,
        );

        paint_domain_navigation(
            g,
            &mut navigation,
            domain_page,
            domain_range.end < domain_names.len(),
        );

        domain_names[domain_range.clone()]
            .iter()
            .zip(domain_range.clone())
            .enumerate()
            .map(|(row, (domain_name, domain_index))| {
                g.subgrid(Rect::cols(..8).rows(row + 1), |g| {
                    g.paint_all(ItemStack::empty());

                    let mut sign = ItemStack::new(&vanilla_items::OAK_SIGN);
                    sign.set(CUSTOM_NAME, domain_name.clone().into());

                    g.paint(Rect::cell(0, 0), sign);

                    let worlds = sorted_worlds(server, domain_name);
                    let world_range = page_range(
                        &mut state.world_pages[domain_index],
                        worlds.len(),
                        WORLDS_PER_PAGE,
                    );
                    let visible_worlds = worlds[world_range.clone()].to_vec();

                    if world_range.start > 0 {
                        g.paint(
                            Rect::cell(PREVIOUS_PAGE_COLUMN, 0),
                            navigation_icon("Previous world page"),
                        );
                        navigation.push((
                            menu_slot(PREVIOUS_PAGE_COLUMN, row + 1),
                            MenuNavigation::PreviousWorld(domain_index),
                        ));
                    }
                    if world_range.end < worlds.len() {
                        g.paint(
                            Rect::cell(NEXT_PAGE_COLUMN, 0),
                            navigation_icon("Next world page"),
                        );
                        navigation.push((
                            menu_slot(NEXT_PAGE_COLUMN, row + 1),
                            MenuNavigation::NextWorld(domain_index),
                        ));
                    }

                    let icons: Vec<ItemStack> = visible_worlds
                        .iter()
                        .map(|world| icon(world, current_world))
                        .collect();
                    let len = icons.len();
                    let container = SimpleContainer::from_items(icons).into_shared();

                    (
                        g.place(Rect::cols(1..(len + 1)).rows(0), container)
                            .display()
                            .section(),
                        visible_worlds,
                    )
                })
            })
            .collect()
    });
    b.player_inventory(&player.inventory);

    b.build(DomainMenuKind {
        map,
        navigation,
        server: Arc::clone(server),
        player,
        state,
    })
}

/// Returns the domain's worlds by dimension type, then by name.
fn sorted_worlds(server: &Server, domain_name: &str) -> Vec<Arc<World>> {
    let order = [
        &vanilla_dimension_types::OVERWORLD,
        &vanilla_dimension_types::OVERWORLD_CAVES,
        &vanilla_dimension_types::THE_NETHER,
        &vanilla_dimension_types::THE_END,
    ];
    let rank = |world: &World| {
        order
            .iter()
            .position(|dimension_type| *dimension_type == world.dimension_type)
            .unwrap_or(order.len())
    };

    let mut worlds = server.worlds.worlds_in_domain(domain_name);
    worlds.sort_unstable_by(|a, b| {
        rank(a)
            .cmp(&rank(b))
            .then_with(|| a.key.path.cmp(&b.key.path))
    });
    worlds
}

fn icon(world: &Arc<World>, current_world: &Arc<World>) -> ItemStack {
    let item = match world.dimension_type {
        b if b == &vanilla_dimension_types::OVERWORLD
            || b == &vanilla_dimension_types::OVERWORLD_CAVES =>
        {
            &vanilla_items::GRASS_BLOCK
        }
        b if b == &vanilla_dimension_types::THE_NETHER => &vanilla_items::NETHERRACK,
        b if b == &vanilla_dimension_types::THE_END => &vanilla_items::END_STONE,
        _ => &vanilla_items::BEDROCK,
    };
    let mut icon = ItemStack::new(item);
    icon.set(CUSTOM_NAME, world.key.path.to_string().into());
    if world.key == current_world.key {
        icon.set(ENCHANTMENT_GLINT_OVERRIDE, true);
    }
    icon
}

struct DomainMenuKind {
    map: Vec<(Section, Vec<Arc<World>>)>,
    navigation: Vec<(usize, MenuNavigation)>,
    server: Arc<Server>,
    player: Arc<Player>,
    state: DomainMenuState,
}

// SAFETY: This Steel-owned key uniquely identifies the concrete menu kind
// within the process.
unsafe impl steel_utils::DowncastType for DomainMenuKind {
    const TYPE_KEY: steel_utils::DowncastTypeKey =
        steel_utils::DowncastTypeKey::new("steel:menu/domain");
}

impl DomainMenuKind {
    fn navigate(&mut self, navigation: MenuNavigation) {
        match navigation {
            MenuNavigation::PreviousDomain => {
                self.state.domain_page = self.state.domain_page.saturating_sub(1);
            }
            MenuNavigation::NextDomain => self.state.domain_page += 1,
            MenuNavigation::PreviousWorld(domain_index) => {
                if let Some(page) = self.state.world_pages.get_mut(domain_index) {
                    *page = page.saturating_sub(1);
                }
            }
            MenuNavigation::NextWorld(domain_index) => {
                if let Some(page) = self.state.world_pages.get_mut(domain_index) {
                    *page += 1;
                }
            }
        }
    }

    fn reopen(&mut self) {
        let state = mem::take(&mut self.state);
        let menu_player = Arc::clone(&self.player);
        let server = Arc::clone(&self.server);
        self.player.open_menu("Domains", move |context| {
            domain_menu(
                context.container_id,
                menu_player,
                context.world,
                &server,
                state,
            )
        });
    }
}

impl MenuKind for DomainMenuKind {
    fn on_slot_clicked(
        &mut self,
        _behavior: &mut MenuBehavior,
        _guard: &mut ContainerLockGuard,
        click: Click,
        _player: &Player,
    ) -> ClickOutcome {
        let Some(index) = click.slot() else {
            return ClickOutcome::Fallthrough;
        };

        if let Some((_, navigation)) = self.navigation.iter().find(|(slot, _)| *slot == index) {
            let navigation = *navigation;
            if !matches!(click, Click::Pickup { .. }) {
                return ClickOutcome::Consume;
            }
            self.navigate(navigation);
            self.reopen();
            return ClickOutcome::Consume;
        }

        let Some((section, worlds)) = self
            .map
            .iter()
            .find(|(section, _worlds)| section.contains(index))
        else {
            return ClickOutcome::Fallthrough;
        };

        if worlds.is_empty() {
            return ClickOutcome::Consume;
        }

        let Some(world) = worlds.get(index - section.start()) else {
            return ClickOutcome::Consume;
        };

        if !matches!(click, Click::Pickup { .. }) {
            return ClickOutcome::Consume;
        }

        if let Err(error) = self.server.queue_player_world_selection(
            Arc::clone(&self.player),
            world,
            WorldEntry::Usual,
        ) {
            tracing::debug!(%error, target_world = %world.key, "domain menu selection was rejected");
        }
        self.player.close_container();
        ClickOutcome::Consume
    }
}

#[cfg(test)]
mod tests {
    use steel_registry::init_vanilla_registry;

    use super::{DOMAINS_PER_PAGE, WORLDS_PER_PAGE, page_range};
    use crate::command::builtins::create_dispatcher;
    use crate::command::{
        brigadier::{CommandDispatcher, NodeId},
        execution::{CommandSource, SteelArgumentType, SteelCommandRuntime},
    };

    type Dispatcher = CommandDispatcher<CommandSource, SteelCommandRuntime>;

    fn child(dispatcher: &Dispatcher, parent: NodeId, name: &str) -> NodeId {
        let Some(children) = dispatcher.children(parent) else {
            panic!("parent node should exist");
        };
        let Some(child) = children.iter().copied().find(|child| {
            dispatcher
                .node(*child)
                .is_some_and(|node| node.name() == name)
        }) else {
            panic!("child {name} should exist");
        };
        child
    }

    #[test]
    fn pagination_clamps_pages_to_the_available_items() {
        let mut page = 1;
        assert_eq!(page_range(&mut page, 12, WORLDS_PER_PAGE), 5..10);

        page = 99;
        assert_eq!(page_range(&mut page, 9, DOMAINS_PER_PAGE), 8..9);
        assert_eq!(page, 2);

        page = 3;
        assert_eq!(page_range(&mut page, 0, DOMAINS_PER_PAGE), 0..0);
        assert_eq!(page, 0);
    }

    #[test]
    fn domain_graph_uses_the_loaded_world_argument() {
        init_vanilla_registry();
        let Ok(dispatcher) = create_dispatcher() else {
            panic!("built-in commands should register");
        };
        let root = child(&dispatcher, dispatcher.root(), "domain");
        let world = child(&dispatcher, root, "world");
        assert_eq!(
            dispatcher.node(world).and_then(|node| node.argument_type()),
            Some(&SteelArgumentType::world())
        );
        let Some(world) = dispatcher.node(world) else {
            panic!("world argument should exist");
        };
        assert!(world.is_executable());
    }
}
