//! `#[derive(Entity)]`: the `Entity` impl and component access for a struct of components.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Expr, Fields, Ident, Path, Type, parse2, spanned::Spanned};

#[derive(Default)]
struct StructOptions {
    entity_type: Option<Expr>,
    save: Option<Path>,
    load: Option<Path>,
    /// Vanilla saves nothing for the type beyond the base entity data, even
    /// for its components (an empty `addAdditionalSaveData`).
    no_save_data: bool,
}

struct ComponentField {
    ident: Ident,
    ty: Type,
}

struct ParsedFields {
    /// The `#[entity(component)]` fields, in declaration order.
    components: Vec<ComponentField>,
    /// The other fields, which take their role from their name.
    plain: Vec<Ident>,
}

pub fn derive(input: TokenStream) -> TokenStream {
    match expand(input) {
        Ok(tokens) => tokens,
        Err(error) => error.to_compile_error(),
    }
}

fn expand(input: TokenStream) -> syn::Result<TokenStream> {
    let input: DeriveInput = parse2(input)?;
    let name = &input.ident;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(
            name.span(),
            "`#[derive(Entity)]` needs a non-generic entity type",
        ));
    }

    let options = struct_options(&input)?;
    let parsed = parse_fields(&input)?;

    let plain_field = |field_name: &str| -> Option<&Ident> {
        parsed.plain.iter().find(|ident| *ident == field_name)
    };

    let base_ident =
        plain_field("base").ok_or_else(|| syn::Error::new(name.span(), "missing `base` field"))?;
    let entity_type = entity_type_tokens(&input, &options, plain_field("entity_type"))?;
    let synced_ident = plain_field("entity_data");
    let components = &parsed.components;

    let synced_data = synced_ident.map(|ident| {
        quote! {
            fn synced_data(&self) -> ::core::option::Option<&dyn crate::entity::EntitySyncedData> {
                ::core::option::Option::Some(&self.#ident)
            }
        }
    });

    let erased_component = erased_component_tokens(components);
    let persistence = persistence_tokens(&options, components);

    let has_impls = components.iter().map(|field| {
        let ident = &field.ident;
        let ty = &field.ty;
        quote! {
            impl crate::entity::component::Has<#ty> for #name {
                fn component(&self) -> &#ty {
                    &self.#ident
                }
            }
        }
    });

    let downcast = downcast_tokens(name);

    Ok(quote! {
        #downcast

        impl crate::entity::Entity for #name {
            fn base(&self) -> &crate::entity::EntityBase {
                &self.#base_ident
            }

            fn entity_type(&self) -> ::steel_registry::entity_type::EntityTypeRef {
                #entity_type
            }

            #synced_data
            #erased_component
            #persistence
        }

        #(#has_impls)*
    })
}

fn downcast_tokens(name: &Ident) -> TokenStream {
    quote! {
        // SAFETY: The key is owned by Steel and uniquely identifies this entity type.
        unsafe impl ::steel_utils::DowncastType for #name {
            const TYPE_KEY: ::steel_utils::DowncastTypeKey =
                ::steel_utils::DowncastTypeKey::new(::core::concat!(
                    "steel:entity/",
                    ::core::module_path!(),
                    "::",
                    ::core::stringify!(#name),
                ));
        }
    }
}

fn entity_type_tokens(
    input: &DeriveInput,
    options: &StructOptions,
    field: Option<&Ident>,
) -> syn::Result<TokenStream> {
    match (&options.entity_type, field) {
        (Some(entity_type), None) => Ok(quote! { #entity_type }),
        (None, Some(ident)) => Ok(quote! { self.#ident }),
        (Some(_), Some(ident)) => Err(syn::Error::new(
            ident.span(),
            "the entity type is both a field and a struct option",
        )),
        (None, None) => Err(syn::Error::new(
            input.ident.span(),
            "missing `entity_type` field or `#[entity(entity_type = ..)]` option",
        )),
    }
}

fn erased_component_tokens(components: &[ComponentField]) -> Option<TokenStream> {
    if components.is_empty() {
        return None;
    }
    let idents: Vec<&Ident> = components.iter().map(|field| &field.ident).collect();
    let types = components.iter().map(|field| &field.ty);
    Some(quote! {
        fn for_each_component<'a>(
            &'a self,
            visit: &mut dyn FnMut(&'a dyn crate::entity::component::Component),
        ) {
            #(
                visit(&self.#idents);
            )*
        }

        fn erased_component(
            &self,
            key: ::steel_utils::DowncastTypeKey,
        ) -> ::core::option::Option<&dyn ::steel_utils::ErasedType> {
            #(
                if key == <#types as ::steel_utils::DowncastType>::TYPE_KEY {
                    return ::core::option::Option::Some(&self.#idents);
                }
            )*
            ::core::option::Option::None
        }
    })
}

fn persistence_tokens(
    options: &StructOptions,
    components: &[ComponentField],
) -> Option<TokenStream> {
    if options.no_save_data {
        return Some(quote! {
            fn save_additional(&self, _nbt: &mut ::simdnbt::owned::NbtCompound) {}

            fn load_additional(&self, _nbt: ::simdnbt::borrow::NbtCompound<'_, '_>) {}
        });
    }
    if components.is_empty() && options.save.is_none() && options.load.is_none() {
        return None;
    }
    let idents: Vec<&Ident> = components.iter().map(|field| &field.ident).collect();
    let save_extra = options
        .save
        .as_ref()
        .map(|save| quote! { #save(self, nbt); });
    let load_extra = options
        .load
        .as_ref()
        .map(|load| quote! { #load(self, nbt); });
    Some(quote! {
        fn save_additional(&self, nbt: &mut ::simdnbt::owned::NbtCompound) {
            #(
                crate::entity::component::Component::save(&self.#idents, self, nbt);
            )*
            #save_extra
        }

        fn load_additional(&self, nbt: ::simdnbt::borrow::NbtCompound<'_, '_>) {
            #(
                crate::entity::component::Component::load(&self.#idents, self, nbt);
            )*
            #load_extra
        }
    })
}

fn struct_options(input: &DeriveInput) -> syn::Result<StructOptions> {
    let mut options = StructOptions::default();
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("entity"))
    {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("entity_type") {
                options.entity_type = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("save") {
                options.save = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("load") {
                options.load = Some(meta.value()?.parse()?);
            } else if meta.path.is_ident("no_save_data") {
                options.no_save_data = true;
            } else {
                return Err(meta.error("expected `entity_type`, `save`, `load` or `no_save_data`"));
            }
            Ok(())
        })?;
    }
    if options.no_save_data && (options.save.is_some() || options.load.is_some()) {
        return Err(syn::Error::new(
            input.ident.span(),
            "`no_save_data` cannot be combined with `save` or `load`",
        ));
    }
    if options.save.is_some() != options.load.is_some() {
        return Err(syn::Error::new(
            input.ident.span(),
            "`save` and `load` must be specified together",
        ));
    }
    Ok(options)
}

fn parse_fields(input: &DeriveInput) -> syn::Result<ParsedFields> {
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new(
            input.span(),
            "`Entity` can only be derived for structs",
        ));
    };
    let Fields::Named(named) = &data.fields else {
        return Err(syn::Error::new(
            data.fields.span(),
            "`Entity` needs named fields",
        ));
    };

    let mut components = Vec::new();
    let mut plain = Vec::new();
    for field in &named.named {
        let mut is_component = false;
        for attr in field
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("entity"))
        {
            attr.parse_nested_meta(|meta| {
                if !meta.path.is_ident("component") {
                    return Err(meta.error("expected `component`"));
                }
                is_component = true;
                Ok(())
            })?;
        }
        let Some(ident) = &field.ident else {
            continue;
        };
        if is_component {
            components.push(ComponentField {
                ident: ident.clone(),
                ty: field.ty.clone(),
            });
        } else {
            plain.push(ident.clone());
        }
    }
    Ok(ParsedFields { components, plain })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_load_must_be_paired() {
        let save_only = expand(quote! {
            #[entity(save = Self::save_it)]
            struct MyEntity {
                base: EntityBase,
                entity_type: EntityTypeRef,
            }
        });
        assert_eq!(
            save_only
                .expect_err("save without load should fail")
                .to_string(),
            "`save` and `load` must be specified together"
        );

        let load_only = expand(quote! {
            #[entity(load = Self::load_it)]
            struct MyEntity {
                base: EntityBase,
                entity_type: EntityTypeRef,
            }
        });
        assert_eq!(
            load_only
                .expect_err("load without save should fail")
                .to_string(),
            "`save` and `load` must be specified together"
        );
    }

    #[test]
    fn infers_standard_fields_and_generates_downcast_type() {
        let tokens = expand(quote! {
            struct MyEntity {
                base: EntityBase,
                entity_type: EntityTypeRef,
                entity_data: SyncMutex<MyEntityData>,
            }
        })
        .expect("standard field names should expand")
        .to_string();

        assert!(tokens.contains("unsafe impl :: steel_utils :: DowncastType for MyEntity"));
        assert!(tokens.contains("module_path ! ()"));
        assert!(tokens.contains("& self . base"));
        assert!(tokens.contains("self . entity_type"));
        assert!(tokens.contains("Some (& self . entity_data)"));
    }

    #[test]
    fn entity_type_option_conflicts_with_inferred_entity_type_field() {
        let result = expand(quote! {
            #[entity(entity_type = MY_TYPE)]
            struct MyEntity {
                base: EntityBase,
                entity_type: EntityTypeRef,
            }
        });
        assert_eq!(
            result
                .expect_err("conflicting entity_type should fail")
                .to_string(),
            "the entity type is both a field and a struct option"
        );
    }
}
