// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! The project's texture pages as egui textures, for the small mesh pictures
//! in the tree rows and the hover card. The pages are in the order the
//! viewport loads them, so a mesh's `texture` index picks the same page.

use egui::{Rect, TextureHandle, TextureOptions, pos2};
use tsukumoe_core::model::Model;
use tsukumoe_gpu::Texture;

/// Maximum thumbnail atlas page dimension (long side) in pixels so 4K textures
/// do not consume tens of megabytes of VRAM just for 16px tree thumbnails.
const MAX_THUMB_SIDE: u32 = 256;

#[derive(Clone, Default)]
pub struct Atlas {
    pages: Vec<TextureHandle>,
    loaded: bool,
}

impl std::fmt::Debug for Atlas {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Atlas({} pages, loaded={})",
            self.pages.len(),
            self.loaded
        )
    }
}

/// Downsamples an RGBA8 image to fit within `max_side` on its longest edge
/// using area-averaged box sampling so thumbnails stay crisp and lightweight.
fn downsample_rgba(width: u32, height: u32, rgba: &[u8], max_side: u32) -> (usize, usize, Vec<u8>) {
    let long = width.max(height);
    if long <= max_side || width == 0 || height == 0 {
        return (width as usize, height as usize, rgba.to_vec());
    }
    let scale = max_side as f32 / long as f32;
    let dst_w = ((width as f32 * scale).round() as u32).max(1);
    let dst_h = ((height as f32 * scale).round() as u32).max(1);
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    for dy in 0..dst_h {
        let y0 = (dy as u64 * height as u64 / dst_h as u64) as u32;
        let y1 = (((dy + 1) as u64 * height as u64).div_ceil(dst_h as u64) as u32)
            .max(y0 + 1)
            .min(height);
        for dx in 0..dst_w {
            let x0 = (dx as u64 * width as u64 / dst_w as u64) as u32;
            let x1 = (((dx + 1) as u64 * width as u64).div_ceil(dst_w as u64) as u32)
                .max(x0 + 1)
                .min(width);
            let mut sum = [0u64; 4];
            let mut count = 0u64;
            for sy in y0..y1 {
                let row = (sy * width) as usize;
                for sx in x0..x1 {
                    let base = (row + sx as usize) * 4;
                    if base + 3 < rgba.len() {
                        sum[0] += u64::from(rgba[base]);
                        sum[1] += u64::from(rgba[base + 1]);
                        sum[2] += u64::from(rgba[base + 2]);
                        sum[3] += u64::from(rgba[base + 3]);
                        count += 1;
                    }
                }
            }
            let count = count.max(1);
            let dst = ((dy * dst_w + dx) * 4) as usize;
            for c in 0..4 {
                out[dst + c] = (sum[c] / count) as u8;
            }
        }
    }
    (dst_w as usize, dst_h as usize, out)
}

impl Atlas {
    /// Pages that do not decode are left out, so later indices shift; the
    /// viewport reports that error itself.
    pub fn load(ctx: &egui::Context, files: &std::collections::BTreeMap<String, Vec<u8>>) -> Self {
        let pages = files
            .iter()
            .filter(|(path, _)| path.starts_with("textures/") && path.ends_with(".png"))
            .filter_map(|(path, bytes)| {
                let t = Texture::from_png(bytes).ok()?;
                let (w, h, pixels) = downsample_rgba(t.width, t.height, &t.rgba, MAX_THUMB_SIDE);
                let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &pixels);
                Some(ctx.load_texture(path, image, TextureOptions::LINEAR))
            })
            .collect();
        Self {
            pages,
            loaded: true,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    /// True once [`Atlas::load`] has been attempted for the current project
    /// (even when zero valid texture pages existed), preventing infinite retries.
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// The page and the part of it (UV rectangle) a mesh's vertices cover.
    pub fn picture(&self, model: &Model, mesh: &str) -> Option<(&TextureHandle, Rect)> {
        let m = model
            .meshes()
            .find(mesh)
            .and_then(|id| model.meshes().get(id))?;
        let page = self.pages.get(m.texture as usize)?;
        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
        for p in &m.uvs {
            lo = [lo[0].min(p[0]), lo[1].min(p[1])];
            hi = [hi[0].max(p[0]), hi[1].max(p[1])];
        }
        (lo[0] < hi[0] && lo[1] < hi[1]).then(|| {
            (
                page,
                Rect::from_min_max(pos2(lo[0], lo[1]), pos2(hi[0], hi[1])),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tsukumoe_core::command::Command;

    #[test]
    fn a_mesh_picture_is_the_uv_box_of_its_page() {
        let mut m = Model::new();
        m.apply(Command::AddPart {
            name: "P".into(),
            parent: None,
        })
        .unwrap();
        m.apply(Command::AddMesh {
            name: "M".into(),
            part: "P".into(),
            positions: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            uvs: vec![[0.25, 0.5], [0.75, 0.5], [0.25, 1.0]],
            indices: vec![0, 1, 2],
        })
        .unwrap();
        let ctx = egui::Context::default();
        let png = tsukumoe_gpu::Image {
            width: 1,
            height: 1,
            rgba: vec![255; 4],
        }
        .to_png();
        let files = [("textures/a.png".to_owned(), png)].into();
        let atlas = Atlas::load(&ctx, &files);
        let (_, uv) = atlas.picture(&m, "M").unwrap();
        assert_eq!(uv, Rect::from_min_max(pos2(0.25, 0.5), pos2(0.75, 1.0)));
        assert!(atlas.picture(&m, "none").is_none());
        assert!(Atlas::default().picture(&m, "M").is_none());
    }
}
