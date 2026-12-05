//! `#[derive(Entity)]`: the `Entity` impl and component access for a struct of components.

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Expr, Fields, Ident, LitStr, Path, Type, parse2, spanned::Spanned};

#[derive(Default)]
struct StructOptions {
    entity_type: Option<Expr>,
    save: Option<Path>,
    load: Option<Path>,
    /// Vanilla saves nothing for the type beyond the base entity data, even
    /// for its components (an empty `addAdditionalSaveData`).
    no_save_data: bool,
    /// Optional explicit owner-scoped downcast key; defaults to
    /// `steel:entity/<module_path>::<StructName>`.
    key: Option<LitStr>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldRole {
    Base,
    EntityType,
    Component,
    Synced,
}

struct RoleField {
    role: FieldRole,
    ident: Ident,
    ty: Type,
}

struct ParsedFields {
    roles: Vec<RoleField>,
    unannotated: Vec<(Ident, Type)>,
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

    let single = |role: FieldRole, role_name: &str| -> syn::Result<Option<&RoleField>> {
        let mut matching = parsed.roles.iter().filter(|field| field.role == role);
        let first = matching.next();
        if let Some(extra) = matching.next() {
            return Err(syn::Error::new(
                extra.ident.span(),
                format!("only one field may be `#[entity({role_name})]`"),
            ));
        }
        Ok(first)
    };
    let inferred = |field_name: &str| -> Option<&Ident> {
        parsed
            .unannotated
            .iter()
            .find(|(ident, _)| ident == field_name)
            .map(|(ident, _)| ident)
    };

    let base_ident = single(FieldRole::Base, "base")?
        .map(|field| &field.ident)
        .or_else(|| inferred("base"))
        .ok_or_else(|| {
            syn::Error::new(
                name.span(),
                "missing `base` field or `#[entity(base)]` attribute",
            )
        })?;
    let entity_type = entity_type_tokens(
        &input,
        &options,
        single(FieldRole::EntityType, "entity_type")?,
        inferred("entity_type"),
    )?;
    let synced_ident = single(FieldRole::Synced, "synced")?
        .map(|field| &field.ident)
        .or_else(|| inferred("entity_data"));
    let components: Vec<&RoleField> = parsed
        .roles
        .iter()
        .filter(|field| field.role == FieldRole::Component)
        .collect();

    let synced_data = synced_ident.map(|ident| {
        quote! {
            fn synced_data(&self) -> ::core::option::Option<&dyn crate::entity::EntitySyncedData> {
                ::core::option::Option::Some(&self.#ident)
            }
        }
    });

    let erased_component = erased_component_tokens(&components);
    let persistence = persistence_tokens(&options, &components);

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

    let downcast = downcast_tokens(name, options.key.as_ref());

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

fn downcast_tokens(name: &Ident, explicit_key: Option<&LitStr>) -> TokenStream {
    let key = explicit_key.map_or_else(
        || {
            quote! {
                ::core::concat!(
                    "steel:entity/",
                    ::core::module_path!(),
                    "::",
                    ::core::stringify!(#name),
                )
            }
        },
        |key| quote! { #key },
    );
    quote! {
        // SAFETY: The key is owned by Steel and uniquely identifies this entity type.
        unsafe impl ::steel_utils::DowncastType for #name {
            const TYPE_KEY: ::steel_utils::DowncastTypeKey =
                ::steel_utils::DowncastTypeKey::new(#key);
        }
    }
}

fn entity_type_tokens(
    input: &DeriveInput,
    options: &StructOptions,
    explicit_field: Option<&RoleField>,
    inferred_field: Option<&Ident>,
) -> syn::Result<TokenStream> {
    match (explicit_field, &options.entity_type, inferred_field) {
        (Some(field), None, _) => {
            let ident = &field.ident;
            Ok(quote! { self.#ident })
        }
        (None, Some(entity_type), None) => Ok(quote! { #entity_type }),
        (None, None, Some(ident)) => Ok(quote! { self.#ident }),
        (Some(field), Some(_), _) => Err(syn::Error::new(
            field.ident.span(),
            "the entity type is both a field and a struct option",
        )),
        (None, Some(_), Some(ident)) => Err(syn::Error::new(
            ident.span(),
            "the entity type is both a field and a struct option",
        )),
        (None, None, None) => Err(syn::Error::new(
            input.ident.span(),
            "missing `entity_type` field, `#[entity(entity_type)]` attribute, or `#[entity(entity_type = ..)]` option",
        )),
    }
}

fn erased_component_tokens(components: &[&RoleField]) -> Option<TokenStream> {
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

fn persistence_tokens(options: &StructOptions, components: &[&RoleField]) -> Option<TokenStream> {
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
            } else if meta.path.is_ident("key") {
                options.key = Some(meta.value()?.parse()?);
            } else {
                return Err(
                    meta.error("expected `entity_type`, `save`, `load`, `no_save_data` or `key`")
                );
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

    let mut roles = Vec::new();
    let mut unannotated = Vec::new();
    for field in &named.named {
        let mut role = None;
        for attr in field
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("entity"))
        {
            attr.parse_nested_meta(|meta| {
                let parsed = if meta.path.is_ident("base") {
                    FieldRole::Base
                } else if meta.path.is_ident("entity_type") {
                    FieldRole::EntityType
                } else if meta.path.is_ident("component") {
                    FieldRole::Component
                } else if meta.path.is_ident("synced") {
                    FieldRole::Synced
                } else {
                    return Err(
                        meta.error("expected `base`, `entity_type`, `component` or `synced`")
                    );
                };
                if role.replace(parsed).is_some() {
                    return Err(meta.error("a field has one entity role"));
                }
                Ok(())
            })?;
        }
        if let Some(ident) = &field.ident {
            match role {
                Some(role) => roles.push(RoleField {
                    role,
                    ident: ident.clone(),
                    ty: field.ty.clone(),
                }),
                None => unannotated.push((ident.clone(), field.ty.clone())),
            }
        }
    }
    Ok(ParsedFields { roles, unannotated })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separate_attributes_cannot_assign_two_roles_to_a_field() {
        let result = expand(quote! {
            #[entity(entity_type = MY_TYPE)]
            struct MyEntity {
                #[entity(base)]
                #[entity(component)]
                base: EntityBase,
            }
        });
        assert_eq!(
            result
                .expect_err("conflicting roles should fail")
                .to_string(),
            "a field has one entity role"
        );
    }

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
