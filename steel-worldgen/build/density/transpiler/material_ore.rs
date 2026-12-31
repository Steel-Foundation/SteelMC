//! bounds the materialore prefill to y levels where a rule may accept a block

use std::collections::BTreeMap;
use std::ops::Range;

use crate::density::{DensityFunction, MappedType, MarkerType, TwoArgType};

/// The inclusive start and exclusive end where a rule can pass its density test.
pub(crate) fn active_y_range(
    density: &DensityFunction,
    registry: &BTreeMap<String, DensityFunction>,
    min_y: i32,
    height: i32,
) -> Range<i32> {
    let Some(end) = min_y.checked_add(height) else {
        unreachable!("noise settings must have a representable Y range");
    };
    let mut visiting = Vec::new();
    let mut active = (min_y..end).filter(|&y| {
        !constant_at_y(density, registry, y, &mut visiting).is_some_and(|value| value <= 0.0)
    });
    active.next().map_or(min_y..min_y, |first| {
        first..active.next_back().unwrap_or(first) + 1
    })
}

/// Restricts the batched combine to arithmetic on Y and already sampled channels.
/// An interpolated marker ends this traversal at its output value.
pub(crate) fn can_batch_density(
    density: &DensityFunction,
    registry: &BTreeMap<String, DensityFunction>,
) -> bool {
    match density {
        DensityFunction::Constant(_) | DensityFunction::YClampedGradient(_) => true,
        DensityFunction::Marker(marker) => {
            marker.kind == MarkerType::Interpolated || can_batch_density(&marker.wrapped, registry)
        }
        DensityFunction::Reference(reference) => registry
            .get(&reference.id)
            .is_some_and(|density| can_batch_density(density, registry)),
        DensityFunction::Clamp(clamp) => can_batch_density(&clamp.input, registry),
        DensityFunction::Mapped(mapped) => {
            matches!(mapped.op, MappedType::Abs | MappedType::Negate)
                && can_batch_density(&mapped.input, registry)
        }
        DensityFunction::TwoArgumentSimple(binary) => {
            binary.op != TwoArgType::Div
                && can_batch_density(&binary.argument1, registry)
                && can_batch_density(&binary.argument2, registry)
        }
        DensityFunction::RangeChoice(choice) => {
            can_batch_density(&choice.input, registry)
                && can_batch_density(&choice.when_in_range, registry)
                && can_batch_density(&choice.when_out_of_range, registry)
        }
        _ => false,
    }
}

fn constant_at_y<'a>(
    density: &'a DensityFunction,
    registry: &'a BTreeMap<String, DensityFunction>,
    y: i32,
    visiting: &mut Vec<&'a str>,
) -> Option<f32> {
    match density {
        DensityFunction::Constant(value) => Some(value.value as f32),
        DensityFunction::Reference(reference) => {
            if visiting.contains(&reference.id.as_str()) {
                return None;
            }

            let target = registry.get(&reference.id)?;
            visiting.push(&reference.id);

            let value = constant_at_y(target, registry, y, visiting);
            visiting.pop();

            value
        }
        DensityFunction::YClampedGradient(gradient) => {
            let span = gradient.to_y.checked_sub(gradient.from_y)?;
            if span <= 0 {
                return None;
            }

            let coordinate = y
                .clamp(gradient.from_y, gradient.to_y)
                .checked_sub(gradient.from_y)?;

            let from = gradient.from_value as f32;
            Some(from + coordinate as f32 * ((gradient.to_value as f32 - from) / span as f32))
        }
        DensityFunction::RangeChoice(choice) => {
            let input = constant_at_y(&choice.input, registry, y, visiting)?;
            let branch =
                if input >= choice.min_inclusive as f32 && input < choice.max_exclusive as f32 {
                    &choice.when_in_range
                } else {
                    &choice.when_out_of_range
                };

            constant_at_y(branch, registry, y, visiting)
        }
        _ => None,
    }
}
