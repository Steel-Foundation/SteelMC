//! all the math of steel

#![feature(portable_simd)]
/// Shared angle constants.
pub mod angle;
/// Vanilla keyframe easing curves.
pub mod easing;
pub mod float_consts;
/// Vanilla keyframe tracks and lerp functions.
pub mod keyframe_track;
/// Math utilities used by vanilla world generation noise.
mod noise_math;
pub mod quaternion;
mod rounding;
pub mod transformation;
pub mod trig;
/// Minecraft `Vec3` operations
pub mod vector;

pub use crate::angle::{
    DEG_TO_RAD, DEG_TO_RAD_F64, DEGREE_90, DEGREE_180, DEGREE_270, DEGREE_360, RAD_TO_DEG,
    RAD_TO_DEG_F32_PI, RAD_TO_DEG_F64, convert_to_rotation_segment, wrap_degrees,
};
pub use crate::noise_math::*;
pub use crate::rounding::{round_f32, round_f64};
