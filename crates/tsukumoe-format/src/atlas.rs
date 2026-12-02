// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Texture atlases at export (M5-03a). The project keeps one PNG per image (a
//! PSD import makes one per layer, and a re-import depends on that); the
//! runtime file packs them into a few pages instead, so a model with hundreds
//! of layers draws from a handful of textures. The editing model is not
//! touched: only the compiled model's texture numbers and UVs change.
//!
//! An image stays alone when a mesh's UVs reach outside it (a texture that
//! tiles or mirrors would show its neighbours in a page), or when it is bigger
//! than a page. Images no mesh uses are left out. If packing would not give
//! fewer textures, the file is written as it was.

use std::collections::BTreeMap;

use tsukumoe_core::atlas::pack;
use tsukumoe_core::compiled::CompiledModel;

use crate::Error;

/// Maximum UV overhang outside `0.0..=1.0` that will be expanded with a
/// transparent margin so contour-offset and outside-texture meshes still pack
/// into an atlas page. Larger ranges (e.g. tiled textures) stay unpacked.
const MAX_OUTSIDE_UV: f32 = 0.5;

/// How the pages are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AtlasOptions {
    /// The most a page is wide or tall, in pixels.
    pub max_size: u32,
    /// Pixels kept around each image, filled from its edge so that smooth
    /// sampling does not pick up the neighbour.
    pub padding: u32,
}

impl Default for AtlasOptions {
    fn default() -> Self {
        Self {
            max_size: 4096,
            padding: 2,
        }
    }
}

/// What packing did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AtlasReport {
    /// Textures the project had.
    pub before: usize,
    /// Textures the runtime file has.
    pub after: usize,
    /// The packed pages' sizes (the images left alone are not here).
    pub pages: Vec<(u32, u32)>,
}

/// The textures as they are, for a file that is not packed.
pub(crate) fn unpacked(textures: &[&[u8]]) -> (Vec<Vec<u8>>, AtlasReport) {
    (
        textures.iter().map(|t| t.to_vec()).collect(),
        AtlasReport {
            before: textures.len(),
            after: textures.len(),
            pages: Vec::new(),
        },
    )
}

struct Decoded {
    width: u32,
    height: u32,
    /// Straight-alpha RGBA8.
    rgba: Vec<u8>,
}

/// Maximum width or height accepted when decoding a PNG for atlas packing.
const MAX_TEXTURE_DIM: u32 = 16_384;
/// Maximum raw decoded image buffer size (256 MiB) to guard against PNG bombs.
const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024;

fn decode(index: usize, bytes: &[u8]) -> Result<Decoded, Error> {
    let bad = |e: &dyn std::fmt::Display| Error::Invalid(format!("texture {index}: {e}"));
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(|e| bad(&e))?;
    let header = reader.info();
    if header.width == 0
        || header.height == 0
        || header.width > MAX_TEXTURE_DIM
        || header.height > MAX_TEXTURE_DIM
    {
        return Err(bad(&"dimensions out of supported range"));
    }
    let size = reader
        .output_buffer_size()
        .filter(|&s| s <= MAX_DECODED_BYTES)
        .ok_or_else(|| bad(&"too large"))?;
    let mut buf = vec![0; size];
    let info = reader.next_frame(&mut buf).map_err(|e| bad(&e))?;
    let data = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => data.to_vec(),
        png::ColorType::Rgb => data
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => data
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => data.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return Err(bad(&"indexed color was not expanded")),
    };
    Ok(Decoded {
        width: info.width,
        height: info.height,
        rgba,
    })
}

fn encode(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut w| w.write_image_data(rgba))
        .map_err(|e| Error::Invalid(format!("atlas page: {e}")))?;
    Ok(out)
}

/// Draws `image` at `(x, y)` on a page `page_width` wide, with `padding`
/// pixels around it filled from the nearest edge pixel.
fn blit(page: &mut [u8], page_width: u32, image: &Decoded, x: u32, y: u32, padding: u32) {
    let (w, h, p) = (image.width as i64, image.height as i64, i64::from(padding));
    for dy in -p..h + p {
        let sy = dy.clamp(0, h - 1) as usize;
        for dx in -p..w + p {
            let sx = dx.clamp(0, w - 1) as usize;
            let from = (sy * image.width as usize + sx) * 4;
            let to = ((i64::from(y) + dy) as usize * page_width as usize
                + (i64::from(x) + dx) as usize)
                * 4;
            page[to..to + 4].copy_from_slice(&image.rgba[from..from + 4]);
        }
    }
}

/// Where each old texture ended up.
enum Home {
    /// A rectangle of a page of the new list. `origin` is where the original
    /// image's `(0, 0)` pixel sits on the page (shifted by any transparent
    /// outside-UV margin), and `size` is the original image's width & height.
    Packed {
        page: usize,
        origin: (u32, u32),
        size: (u32, u32),
    },
    /// Its own place in the new list.
    Alone(usize),
}

/// Expands `img` with transparent pixels on any side where mesh UVs extend
/// outside `0..=1`, returning the padded image and its `(left, top)` offset.
/// Returns `None` if the padded image would exceed `max_size` or `MAX_DECODED_BYTES`.
fn pad_transparent(
    img: Decoded,
    uv_bounds: [f32; 4],
    max_size: u32,
) -> Option<(Decoded, (u32, u32))> {
    let [u_min, v_min, u_max, v_max] = uv_bounds;
    if u_min >= 0.0 && v_min >= 0.0 && u_max <= 1.0 && v_max <= 1.0 {
        return Some((img, (0, 0)));
    }
    let margin = |over: f32, dim: u32| -> u32 {
        if over <= 0.0 {
            0
        } else {
            // +1 px transparent guard ring so bilinear filtering at the outer
            // vertex never picks up a neighbour tile or opaque edge pixel.
            (over * dim as f32).ceil() as u32 + 1
        }
    };
    let ml = margin(-u_min, img.width);
    let mr = margin(u_max - 1.0, img.width);
    let mt = margin(-v_min, img.height);
    let mb = margin(v_max - 1.0, img.height);
    let ew = img.width.checked_add(ml)?.checked_add(mr)?;
    let eh = img.height.checked_add(mt)?.checked_add(mb)?;
    if ew > max_size || eh > max_size {
        return None;
    }
    let bytes = (ew as usize).checked_mul(eh as usize)?.checked_mul(4)?;
    if bytes > MAX_DECODED_BYTES {
        return None;
    }
    let mut rgba = vec![0u8; bytes];
    let row_bytes = img.width as usize * 4;
    for y in 0..img.height as usize {
        let src = y * row_bytes;
        let dst = ((y + mt as usize) * ew as usize + ml as usize) * 4;
        rgba[dst..dst + row_bytes].copy_from_slice(&img.rgba[src..src + row_bytes]);
    }
    Some((
        Decoded {
            width: ew,
            height: eh,
            rgba,
        },
        (ml, mt),
    ))
}

struct Prepared {
    img: Decoded,
    offset: (u32, u32),
    orig_size: (u32, u32),
}

/// Packs the textures `compiled` uses, and moves its meshes' texture numbers
/// and UVs to match. Returns the PNG files to embed, in the order the meshes
/// now number them.
pub fn build(
    compiled: &mut CompiledModel<'static>,
    textures: &[&[u8]],
    options: &AtlasOptions,
) -> Result<(Vec<Vec<u8>>, AtlasReport), Error> {
    // Which textures meshes use, and each texture's UV bounding box.
    let mut used = vec![false; textures.len()];
    let mut uv_bounds = vec![[0.0f32, 0.0, 1.0, 1.0]; textures.len()];
    let mut packable = vec![true; textures.len()];
    for def in compiled.meshes.iter() {
        let t = def.texture as usize;
        if t >= textures.len() {
            continue;
        }
        used[t] = true;
        let start = def.vertex_start as usize * 2;
        let uvs = &compiled.mesh_uvs[start..start + def.vertex_count as usize * 2];
        for uv in uvs.as_chunks::<2>().0 {
            if !(-MAX_OUTSIDE_UV..=1.0 + MAX_OUTSIDE_UV).contains(&uv[0])
                || !(-MAX_OUTSIDE_UV..=1.0 + MAX_OUTSIDE_UV).contains(&uv[1])
            {
                packable[t] = false;
                break;
            }
            uv_bounds[t][0] = uv_bounds[t][0].min(uv[0]);
            uv_bounds[t][1] = uv_bounds[t][1].min(uv[1]);
            uv_bounds[t][2] = uv_bounds[t][2].max(uv[0]);
            uv_bounds[t][3] = uv_bounds[t][3].max(uv[1]);
        }
    }
    let mut decoded: BTreeMap<usize, Prepared> = BTreeMap::new();
    for (t, &bytes) in textures.iter().enumerate() {
        if !used[t] || !packable[t] {
            continue;
        }
        let img = decode(t, bytes)?;
        let orig_size = (img.width, img.height);
        if let Some((padded, offset)) = pad_transparent(img, uv_bounds[t], options.max_size) {
            decoded.insert(
                t,
                Prepared {
                    img: padded,
                    offset,
                    orig_size,
                },
            );
        }
    }
    let candidates: Vec<usize> = decoded.keys().copied().collect();
    let sizes: Vec<(u32, u32)> = candidates
        .iter()
        .map(|t| (decoded[t].img.width, decoded[t].img.height))
        .collect();
    let packing = pack(&sizes, options.max_size, options.padding);
    let placed = packing.slots.iter().flatten().count();
    // Gain nothing and the file is as it was.
    if placed == 0 || packing.pages.len() >= placed {
        return Ok(unpacked(textures));
    }

    let mut files: Vec<Vec<u8>> = Vec::new();
    let mut homes: BTreeMap<usize, Home> = BTreeMap::new();
    for (n, &(pw, ph)) in packing.pages.iter().enumerate() {
        let page_bytes = (pw as usize)
            .checked_mul(ph as usize)
            .and_then(|px| px.checked_mul(4))
            .filter(|&b| b <= MAX_DECODED_BYTES)
            .ok_or_else(|| Error::Invalid("atlas page size overflow".into()))?;
        let mut page = vec![0u8; page_bytes];
        for (i, slot) in packing.slots.iter().enumerate() {
            let Some(at) = slot.filter(|s| s.page == n) else {
                continue;
            };
            let t = candidates[i];
            let p = &decoded[&t];
            blit(&mut page, pw, &p.img, at.x, at.y, options.padding);
            homes.insert(
                t,
                Home::Packed {
                    page: n,
                    origin: (at.x + p.offset.0, at.y + p.offset.1),
                    size: p.orig_size,
                },
            );
        }
        files.push(encode(pw, ph, &page)?);
    }
    for t in 0..textures.len() {
        if used[t] && !homes.contains_key(&t) {
            homes.insert(t, Home::Alone(files.len()));
            files.push(textures[t].to_vec());
        }
    }

    let sizes_of_pages = packing.pages.clone();
    for def in compiled.meshes.to_mut().iter_mut() {
        let Some(home) = homes.get(&(def.texture as usize)) else {
            continue;
        };
        match home {
            Home::Alone(n) => def.texture = *n as u32,
            Home::Packed { page, origin, size } => {
                let (pw, ph) = sizes_of_pages[*page];
                let start = def.vertex_start as usize * 2;
                let end = start + def.vertex_count as usize * 2;
                for uv in compiled.mesh_uvs.to_mut()[start..end]
                    .as_chunks_mut::<2>()
                    .0
                {
                    uv[0] = (origin.0 as f32 + uv[0] * size.0 as f32) / pw as f32;
                    uv[1] = (origin.1 as f32 + uv[1] * size.1 as f32) / ph as f32;
                }
                def.texture = *page as u32;
            }
        }
    }
    let report = AtlasReport {
        before: textures.len(),
        after: files.len(),
        pages: packing.pages,
    };
    Ok((files, report))
}
