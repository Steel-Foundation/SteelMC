//! Per-type properties: the methods of one vanilla class that its subclasses
//! override.
//!
//! [`layer_props!`] declares a layer's properties once and generates:
//!
//! - `XProps<E, L>`: one `fn(&E, ..)` per property, typed for the concrete
//!   entity and the [layer](crate::entity::layer) whose preset it is built on.
//!   `XProps::new()` holds the declaring class's own bodies; presets and
//!   entity types override fields with struct-update syntax.
//! - `XMethods`: the same properties as methods of the entity. It is implemented
//!   once, for every type with the layer's table trait, by reading the type's
//!   `const` table: a call lands on an entry known at compile time, and a
//!   table of another type does not compile. It also hands out the layer's
//!   component, so a view can be built from `dyn Entity` without a keyed
//!   lookup.
//! - one method per property on the view, so callers never see the plumbing.
//!
//! The declaring class's body for a property is the function of the same name in
//! the module that invokes the macro (`living_entity::ai_step`); how overrides
//! call `super` is described in [`crate::entity::component`]. The layer
//! declares the table trait itself (`trait XTable { const X: XProps<Self>; }`)
//! and stores the `&dyn XMethods` its view dispatches through.

/// Declares a layer's per-type properties; see the [module docs](self).
macro_rules! layer_props {
    (
        $(#[$meta:meta])*
        $vis:vis struct $props:ident<E>: $methods:ident for $view:ident
        where E: $parts:path,
        layer $layer:ty,
        table $table:ident::$table_const:ident,
        component $component:ty {
            $(
                $(#[$hook_meta:meta])*
                fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)?;
            )*
        }
    ) => {
        $(#[$meta])*
        $vis struct $props<
            E: $crate::entity::EntityTable,
            L = <E as $crate::entity::EntityTable>::Layer,
        > {
            $(
                $(#[$hook_meta])*
                pub $name: fn(&E $(, $ty)*) $(-> $ret)?,
            )*
            #[doc(hidden)]
            pub layer: ::core::marker::PhantomData<fn() -> L>,
        }

        impl<E: $parts> $props<E, $layer> {
            /// The declaring class's own bodies.
            #[must_use]
            pub const fn new() -> Self {
                Self {
                    $( $name: $name::<E>, )*
                    layer: ::core::marker::PhantomData,
                }
            }
        }

        impl<E: $parts> Default for $props<E, $layer> {
            fn default() -> Self {
                Self::new()
            }
        }

        impl<E: $crate::entity::EntityTable, L> $props<E, L> {
            /// These properties as the start of the preset of `Child`, the
            /// layer directly below `L`.
            #[must_use]
            pub const fn inherited<Child: $crate::entity::layer::Extends<L>>(
                self,
            ) -> $props<E, Child> {
                $props {
                    $( $name: self.$name, )*
                    layer: ::core::marker::PhantomData,
                }
            }
        }

        #[doc = concat!(
            "[`", stringify!($props), "`] as methods of the entity. Implemented for every [`",
            stringify!($table), "`]; [`", stringify!($view), "`] dispatches through it."
        )]
        $vis trait $methods: Send + Sync {
            /// The layer's component of this entity.
            fn layer_component(&self) -> &$component;

            $(
                $(#[$hook_meta])*
                fn $name(&self $(, $arg: $ty)*) $(-> $ret)?;
            )*
        }

        impl<T: $table> $methods for T {
            fn layer_component(&self) -> &$component {
                $crate::entity::component::Has::<$component>::component(self)
            }

            $(
                fn $name(&self $(, $arg: $ty)*) $(-> $ret)? {
                    (T::$table_const.$name)(self $(, $arg)*)
                }
            )*
        }

        impl $view<'_> {
            $(
                $crate::entity::component::props::layer_props!(
                    @dispatch $methods $(#[$hook_meta])* $name($($arg: $ty),*) $(-> $ret)?
                );
            )*
        }
    };
    (@dispatch $methods:ident $(#[$hook_meta:meta])* $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty) => {
        $(#[$hook_meta])*
        #[must_use]
        pub fn $name(&self $(, $arg: $ty)*) -> $ret {
            <dyn $methods>::$name(self.methods $(, $arg)*)
        }
    };
    (@dispatch $methods:ident $(#[$hook_meta:meta])* $name:ident($($arg:ident: $ty:ty),*)) => {
        $(#[$hook_meta])*
        pub fn $name(&self $(, $arg: $ty)*) {
            <dyn $methods>::$name(self.methods $(, $arg)*);
        }
    };
}

pub(crate) use layer_props;
