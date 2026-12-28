use serde::Deserialize;

use super::list_operation::StandaloneList;
use crate::loot_tables::{
    Compiler, TokenStream,
    model::{CompileModifier, Condition, Holder},
    quote,
};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Shape {
    SmallBall,
    LargeBall,
    Star,
    Creeper,
    Burst,
}

impl Shape {
    fn compile(self) -> TokenStream {
        let shape = match self {
            Self::SmallBall => quote! { SmallBall },
            Self::LargeBall => quote! { LargeBall },
            Self::Star => quote! { Star },
            Self::Creeper => quote! { Creeper },
            Self::Burst => quote! { Burst },
        };
        quote! { steel_registry::data_components::vanilla_components::FireworkExplosionShape::#shape }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetFireworkExplosion {
    shape: Option<Shape>,
    colors: Option<Vec<i32>>,
    fade_colors: Option<Vec<i32>>,
    trail: Option<bool>,
    twinkle: Option<bool>,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetFireworkExplosion {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let shape = self
            .shape
            .map_or(quote! { original.shape() }, Shape::compile);
        let colors = self.colors.as_ref().map_or(
            quote! { original.colors().to_vec() },
            |colors| quote! { vec![#(#colors),*] },
        );
        let fade_colors = self.fade_colors.as_ref().map_or(
            quote! { original.fade_colors().to_vec() },
            |colors| quote! { vec![#(#colors),*] },
        );
        let trail = self
            .trail
            .map_or(quote! { original.has_trail() }, |trail| quote! { #trail });
        let twinkle = self.twinkle.map_or(
            quote! { original.has_twinkle() },
            |twinkle| quote! { #twinkle },
        );
        quote! {
            use steel_registry::data_components::vanilla_components::{FIREWORK_EXPLOSION, FireworkExplosion};
            let original = item.get_or_default(FIREWORK_EXPLOSION, FireworkExplosion::default());
            let _ = &original;
            item.set(FIREWORK_EXPLOSION, FireworkExplosion::new(#shape, #colors, #fade_colors, #trail, #twinkle));
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Explosion {
    shape: Shape,
    #[serde(default)]
    colors: Vec<i32>,
    #[serde(default)]
    fade_colors: Vec<i32>,
    #[serde(default)]
    has_trail: bool,
    #[serde(default)]
    has_twinkle: bool,
}

impl Explosion {
    fn compile(&self) -> TokenStream {
        let shape = self.shape.compile();
        let Self {
            colors,
            fade_colors,
            has_trail,
            has_twinkle,
            ..
        } = self;
        quote! { steel_registry::data_components::vanilla_components::FireworkExplosion::new(#shape, vec![#(#colors),*], vec![#(#fade_colors),*], #has_trail, #has_twinkle) }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetFireworks {
    explosions: Option<StandaloneList<Explosion>>,
    flight_duration: Option<u8>,
    pub condition: Option<Holder<Condition>>,
}

impl CompileModifier for SetFireworks {
    fn compile(&self, _compiler: &mut Compiler) -> TokenStream {
        let duration = self.flight_duration.map_or(
            quote! { original.map_or(0, Fireworks::flight_duration) },
            |value| {
                let value = i32::from(value);
                quote! { #value }
            },
        );
        let original =
            quote! { original.map_or_else(Vec::new, |value| value.explosions().to_vec()) };
        let explosions = match &self.explosions {
            Some(list) => {
                let values = list.values.iter().map(Explosion::compile);
                list.operation.compile(
                    original,
                    quote! { vec![#(#values),*] },
                    quote! { Fireworks::MAX_EXPLOSIONS },
                )
            }
            None => original,
        };
        quote! {
            use steel_registry::data_components::vanilla_components::{FIREWORKS, Fireworks};
            let original = item.get(FIREWORKS);
            let _ = original;
            match Fireworks::new(#duration, #explosions) {
                Ok(fireworks) => item.set(FIREWORKS, fireworks),
                Err(error) => log::error!("Invalid firework loot component: {error}"),
            }
        }
    }
}
