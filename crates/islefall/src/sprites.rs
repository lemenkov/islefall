// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! Turn decoded NetStorm frames into a Bevy texture atlas.
//!
//! Each frame's stored block is packed as its own atlas rectangle, and the
//! frame remembers where its hotspot lies inside that block. A sprite showing
//! the frame uses an [`Anchor`] derived from the hotspot, so the entity's
//! `Transform` always marks the hotspot (a walker's feet, an explosion's
//! centre) whatever the block size of the current frame.

use bevy::asset::RenderAssetUsages;
use bevy::image::{Image, ImageSampler, TextureAtlasLayout};
use bevy::math::{URect, UVec2, Vec2};
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::sprite::Anchor;
use etagere::{AtlasAllocator, size2};
use islefall_data::{Frame, Palette, Picture, ShapeFile, Sheet};
use thiserror::Error;

/// Largest atlas edge we are willing to build.
const MAX_ATLAS_EDGE: u32 = 8192;
/// Gap between packed blocks, to keep nearest-neighbour sampling clean.
const PADDING: u32 = 2;

/// Where one frame lives in the atlas and how to anchor it.
#[derive(Clone, Copy, Debug)]
pub struct FrameInfo {
    /// Block size in pixels.
    pub size: UVec2,
    /// Hotspot position measured from the block's top-left corner, in pixels.
    pub hotspot: Vec2,
}

impl FrameInfo {
    /// Sprite anchor that places the entity's transform on the hotspot.
    /// Bevy anchors are normalised to -0.5..0.5 with y pointing up.
    pub fn anchor(&self) -> Anchor {
        if self.size.x == 0 || self.size.y == 0 {
            return Anchor::CENTER;
        }
        Anchor(Vec2::new(
            self.hotspot.x / self.size.x as f32 - 0.5,
            0.5 - self.hotspot.y / self.size.y as f32,
        ))
    }
}

/// A packed shape: one atlas image plus per-frame placement.
pub struct ShapeAtlas {
    pub image: Image,
    pub layout: TextureAtlasLayout,
    /// One entry per container entry, in animation order.
    pub frames: Vec<FrameInfo>,
}

#[derive(Debug, Error)]
pub enum AtlasError {
    #[error("container has no decodable frames")]
    NoFrames,
    #[error("atlas {width}x{height} exceeds limits")]
    TooLarge { width: u32, height: u32 },
    /// A sheet frame's rect lies outside its picture.
    #[error("sheet frame {0} lies outside the picture")]
    BadRect(usize),
}

/// Place `sizes` on one sheet with a pixel of padding round each, the
/// sheet grown until everything fits. Returns each block's rectangle and
/// the sheet's used width and height.
fn pack(sizes: &[UVec2]) -> Result<(Vec<URect>, u32, u32), AtlasError> {
    let area: u64 = sizes
        .iter()
        .map(|s| ((s.x + PADDING) * (s.y + PADDING)) as u64)
        .sum();
    let mut edge = ((area as f64).sqrt() * 1.1).ceil().max(16.0) as u32;
    loop {
        let mut alloc = AtlasAllocator::new(size2(edge as i32, edge as i32));
        let mut rects = Vec::with_capacity(sizes.len());
        let (mut width, mut height) = (0u32, 0u32);
        let mut fits = true;
        for s in sizes {
            let Some(a) = alloc.allocate(size2((s.x + PADDING) as i32, (s.y + PADDING) as i32))
            else {
                fits = false;
                break;
            };
            // The block sits a pixel in, leaving room for its extruded border.
            let (x, y) = (a.rectangle.min.x as u32 + 1, a.rectangle.min.y as u32 + 1);
            rects.push(URect::new(x, y, x + s.x, y + s.y));
            width = width.max(x + s.x + 1);
            height = height.max(y + s.y + 1);
        }
        if fits {
            return Ok((rects, width, height));
        }
        if edge >= MAX_ATLAS_EDGE {
            return Err(AtlasError::TooLarge {
                width: edge,
                height: edge,
            });
        }
        edge = (edge + edge / 2).min(MAX_ATLAS_EDGE);
    }
}

/// Repeat a block's edge pixels into the one-pixel border round it, so a
/// tile sampled exactly on its edge still reads its own colour and not
/// the transparent gutter (which showed as hair-thin seams of sky between
/// ground tiles).
fn extrude(rgba: &mut [u8], width: u32, height: u32, rect: URect) {
    let at = |x: u32, y: u32| ((y * width + x) * 4) as usize;
    let copy = |rgba: &mut [u8], from: (u32, u32), to: (u32, u32)| {
        if to.0 < width && to.1 < height {
            let (a, b) = (at(from.0, from.1), at(to.0, to.1));
            let px = [rgba[a], rgba[a + 1], rgba[a + 2], rgba[a + 3]];
            rgba[b..b + 4].copy_from_slice(&px);
        }
    };
    if rect.is_empty() || rect.min.x == 0 || rect.min.y == 0 {
        return;
    }
    for x in rect.min.x..rect.max.x {
        copy(rgba, (x, rect.min.y), (x, rect.min.y - 1));
        copy(rgba, (x, rect.max.y - 1), (x, rect.max.y));
    }
    for y in rect.min.y - 1..=rect.max.y {
        if y < height {
            copy(rgba, (rect.min.x, y), (rect.min.x - 1, y));
            copy(rgba, (rect.max.x - 1, y), (rect.max.x, y));
        }
    }
}

/// Pack the records at `offsets` into an atlas, one cell per offset in
/// order. Records that fail to decode or are empty become 1x1 transparent
/// cells so atlas indices stay aligned with frame indices.
pub fn build_atlas(
    shp: &ShapeFile,
    palette: &Palette,
    offsets: &[usize],
) -> Result<ShapeAtlas, AtlasError> {
    let frames: Vec<Option<Frame>> = offsets.iter().map(|&o| shp.decode(o).ok()).collect();
    if frames
        .iter()
        .all(|f| f.as_ref().is_none_or(Frame::is_empty))
    {
        return Err(AtlasError::NoFrames);
    }

    let sizes: Vec<UVec2> = frames
        .iter()
        .map(|f| match f {
            Some(fr) if !fr.is_empty() => UVec2::new(fr.width as u32, fr.height as u32),
            _ => UVec2::ONE,
        })
        .collect();
    let (rects, width, height) = pack(&sizes)?;

    let mut rgba = vec![0u8; (width * height * 4) as usize];
    let mut layout = TextureAtlasLayout::new_empty(UVec2::new(width, height));
    let mut infos = Vec::with_capacity(frames.len());
    for (fr, rect) in frames.iter().zip(&rects) {
        layout.add_texture(*rect);
        let Some(fr) = fr.as_ref().filter(|f| !f.is_empty()) else {
            infos.push(FrameInfo {
                size: UVec2::ZERO,
                hotspot: Vec2::ZERO,
            });
            continue;
        };
        for py in 0..fr.height {
            for px in 0..fr.width {
                let Some(idx) = fr.pixel(px, py) else {
                    continue;
                };
                let [r, g, b] = palette.rgb(idx);
                let o =
                    (((rect.min.y as usize + py) * width as usize) + rect.min.x as usize + px) * 4;
                rgba[o..o + 4].copy_from_slice(&[r, g, b, 255]);
            }
        }
        extrude(&mut rgba, width, height, *rect);
        infos.push(FrameInfo {
            size: UVec2::new(fr.width as u32, fr.height as u32),
            hotspot: Vec2::new(
                (fr.header.hot_x as i32 - fr.block_x) as f32,
                (fr.header.hot_y as i32 - fr.block_y) as f32,
            ),
        });
    }

    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        rgba,
        TextureFormat::Rgba8UnormSrgb,
        // Kept on the CPU too: the construction cloud is cut out of these pixels.
        RenderAssetUsages::RENDER_WORLD | RenderAssetUsages::MAIN_WORLD,
    );
    image.sampler = ImageSampler::nearest();
    Ok(ShapeAtlas {
        image,
        layout,
        frames: infos,
    })
}

/// A mod's sheet as atlases: the picture as it is, with one layout for the
/// frames and, when any frame has one, another for the shadows.
pub fn build_sheet_atlases(
    pic: &Picture,
    sheet: &Sheet,
) -> Result<(ShapeAtlas, Option<ShapeAtlas>), AtlasError> {
    if sheet.frames.is_empty() {
        return Err(AtlasError::NoFrames);
    }
    let size = UVec2::new(pic.width, pic.height);
    let place = |layout: &mut TextureAtlasLayout,
                 i: usize,
                 rect: Option<[u32; 4]>,
                 hotspot: Option<[i32; 2]>|
     -> Result<FrameInfo, AtlasError> {
        match rect {
            Some([x, y, w, h]) if w > 0 && h > 0 => {
                if x + w > pic.width || y + h > pic.height {
                    return Err(AtlasError::BadRect(i));
                }
                layout.add_texture(URect::new(x, y, x + w, y + h));
                let hs = hotspot.unwrap_or([0, 0]);
                Ok(FrameInfo {
                    size: UVec2::new(w, h),
                    hotspot: Vec2::new(hs[0] as f32, hs[1] as f32),
                })
            }
            _ => {
                layout.add_texture(URect::new(0, 0, 1, 1));
                Ok(FrameInfo {
                    size: UVec2::ZERO,
                    hotspot: Vec2::ZERO,
                })
            }
        }
    };
    let image = || {
        let mut image = Image::new(
            Extent3d {
                width: pic.width,
                height: pic.height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            pic.rgba.clone(),
            TextureFormat::Rgba8UnormSrgb,
            // Kept on the CPU too: the construction cloud is cut out of these pixels.
            RenderAssetUsages::RENDER_WORLD | RenderAssetUsages::MAIN_WORLD,
        );
        image.sampler = ImageSampler::nearest();
        image
    };
    let mut layout = TextureAtlasLayout::new_empty(size);
    let mut frames = Vec::with_capacity(sheet.frames.len());
    for (i, f) in sheet.frames.iter().enumerate() {
        frames.push(place(&mut layout, i, Some(f.rect), Some(f.hotspot))?);
    }
    let main = ShapeAtlas {
        image: image(),
        layout,
        frames,
    };
    let shadow = if sheet.frames.iter().any(|f| f.shadow.is_some()) {
        let mut layout = TextureAtlasLayout::new_empty(size);
        let mut frames = Vec::with_capacity(sheet.frames.len());
        for (i, f) in sheet.frames.iter().enumerate() {
            frames.push(place(&mut layout, i, f.shadow, f.shadow_hotspot)?);
        }
        Some(ShapeAtlas {
            image: image(),
            layout,
            frames,
        })
    } else {
        None
    };
    Ok((main, shadow))
}
