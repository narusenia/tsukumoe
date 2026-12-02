// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! GPU-independent rig model, evaluation pipeline and edit commands.
//!
//! This crate must not depend on `wgpu` or `egui*`, and must build for
//! `wasm32-unknown-unknown` (see `docs/specifications/architecture.md`).

pub mod affine;
#[cfg(feature = "edit")]
pub mod arena;
#[cfg(feature = "edit")]
pub mod atlas;
#[cfg(feature = "edit")]
pub mod command;
pub mod compiled;
#[cfg(feature = "edit")]
pub mod contour;
#[cfg(feature = "edit")]
pub mod deformer_space;
pub mod draw;
#[cfg(feature = "edit")]
pub mod driver;
pub mod elements;
pub mod eval;
pub mod expr;
#[cfg(feature = "edit")]
pub mod history;
#[cfg(feature = "edit")]
pub mod keyform;
#[cfg(feature = "edit")]
pub mod keyform_edit;
pub mod layout;
#[cfg(feature = "edit")]
pub mod mesh_edit;
#[cfg(feature = "edit")]
pub mod model;
pub mod physics;
#[cfg(feature = "edit")]
pub mod playback;
#[cfg(feature = "edit")]
pub mod proportional;
pub mod rig;
pub mod settings;
pub mod simulate;
#[cfg(feature = "edit")]
pub mod table;
pub mod tmod;
#[cfg(feature = "edit")]
pub mod validate;
