//! Reusable core of asset3d: AIR data structures, AIRB codec, glTF/FBX import
//! and AIR export.
//!
//! Bin-only modules (tools / ui / view / rpc / pipe / command) stay in the
//! binaries; everything here is data + IO and has no UI dependency.

#![allow(dead_code)]

pub mod air;
pub mod air_bin;
pub mod anim_merge;
pub mod export_core;
pub mod fbx;
pub mod gltf;
pub mod hair;
pub mod parts;
pub mod pathtrace;
pub mod texmap;
pub mod util;
pub mod vrm;
