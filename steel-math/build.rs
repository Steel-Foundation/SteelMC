//! Build script generating the 65536-entry `Mth.SIN` float lookup table.

use std::{env, fs, path::PathBuf};

const INDEX_SCALE: f64 = 10_430.378_350_470_453;
const TABLE_LEN: usize = 65_536;
/// Table entries per quarter turn.
const QUADRANT_LEN: usize = TABLE_LEN / 4;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR must be set"));
    let mut bytes = Vec::with_capacity(TABLE_LEN * 4);
    for i in 0..TABLE_LEN {
        // The rounded constant leaves the quadrant angles slightly off their exact values.
        let val = match (i % QUADRANT_LEN, i / QUADRANT_LEN) {
            (0, 0 | 2) => 0.0,
            (0, 1) => 1.0,
            (0, _) => -1.0,
            _ => (i as f64 / INDEX_SCALE).sin() as f32,
        };
        bytes.extend_from_slice(&val.to_le_bytes());
    }
    fs::write(out_dir.join("sin_table.bin"), &bytes).expect("failed to write sin_table.bin");
}
