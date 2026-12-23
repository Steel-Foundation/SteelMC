use heck::ToShoutySnakeCase;
use proc_macro2::{Ident, Span, TokenStream};
use quote::quote;
use serde::Deserialize;

use crate::generator_functions::{
    SoundEventHolderJson, generate_option, generate_sound_event_holder, read_sorted_from_dir,
};

const fn default_multiplier() -> f32 {
    1.0
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BlockSoundSetJson {
    #[serde(default = "default_multiplier")]
    volume: f32,
    #[serde(default = "default_multiplier")]
    pitch: f32,
    break_sound: Option<SoundEventHolderJson>,
    step_sound: Option<SoundEventHolderJson>,
    place_sound: Option<SoundEventHolderJson>,
    hit_sound: Option<SoundEventHolderJson>,
    fall_sound: Option<SoundEventHolderJson>,
}

pub(crate) fn build() -> TokenStream {
    let mut stream = quote! {
        use crate::block_sound_set::{BlockSoundSet, BlockSoundSetRegistry};
        use steel_utils::Identifier;
    };

    let mut register_stream = TokenStream::new();
    for (name, sound_set) in read_sorted_from_dir::<BlockSoundSetJson>("block_sound_set") {
        let ident = Ident::new(&name.to_shouty_snake_case(), Span::call_site());
        let volume = sound_set.volume;
        let pitch = sound_set.pitch;
        let break_sound = generate_option(&sound_set.break_sound, generate_sound_event_holder);
        let step_sound = generate_option(&sound_set.step_sound, generate_sound_event_holder);
        let place_sound = generate_option(&sound_set.place_sound, generate_sound_event_holder);
        let hit_sound = generate_option(&sound_set.hit_sound, generate_sound_event_holder);
        let fall_sound = generate_option(&sound_set.fall_sound, generate_sound_event_holder);

        stream.extend(quote! {
            pub static #ident: BlockSoundSet = BlockSoundSet {
                key: Identifier::vanilla_static(#name),
                volume: #volume,
                pitch: #pitch,
                break_sound: #break_sound,
                step_sound: #step_sound,
                place_sound: #place_sound,
                hit_sound: #hit_sound,
                fall_sound: #fall_sound,
            };
        });
        register_stream.extend(quote! {
            registry.register(&#ident);
        });
    }

    stream.extend(quote! {
        pub fn register_block_sound_sets(registry: &mut BlockSoundSetRegistry) {
            #register_stream
        }
    });

    stream
}
