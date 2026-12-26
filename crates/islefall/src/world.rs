// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! Drawing the simulation: a shape library that caches one atlas per type,
//! and a first scene with an island, an altar and the High Priest.

use std::collections::HashMap;
use std::path::PathBuf;

use bevy::prelude::*;
use islefall_data::isle::{self, Theme};
use islefall_data::{Installation, Palette, Picture, Sheet, bridge};
use islefall_sim::config::{Config, Grid};
use islefall_sim::{BridgeState, Cell, IslandMap, World};

/// Marks a terrain tile sprite; platform tiles are rebuilt when terrain changes.
#[derive(Component)]
pub struct TerrainTile {
    pub platform: bool,
}

/// Marks a structure sprite so the layer can be rebuilt; carries the
/// structure's index so its look can follow the build.
#[derive(Component)]
pub struct StructureSprite(pub usize);

use crate::sprites::{self, FrameInfo};

/// Draw order layers; units add a small y-sort offset on top.
/// The cloud layers, under everything.
pub const Z_SKY: f32 = -10.0;
pub const Z_TERRAIN: f32 = 0.0;
/// Bridges sit just above terrain; each row draws over the one above it.
pub const Z_BRIDGE: f32 = 1.0;
pub const Z_STRUCTURE: f32 = 10.0;
pub const Z_SHADOW: f32 = 5.0;
pub const Z_UNIT: f32 = 30.0;

/// A type's frames uploaded as atlases: the image layer and, if present, the shadow layer.
pub struct LoadedShape {
    pub image: Handle<Image>,
    pub layout: Handle<TextureAtlasLayout>,
    pub frames: Vec<FrameInfo>,
    pub shadow: Option<(Handle<Image>, Handle<TextureAtlasLayout>, Vec<FrameInfo>)>,
    /// Animation label of each frame, from the type file or the mod's sheet.
    pub labels: Vec<String>,
    /// Each frame's flags (`default`, `unlit`, ...).
    pub flags: Vec<Vec<String>>,
}

impl LoadedShape {
    /// Distinct animation labels in frame order.
    pub fn animations(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for l in &self.labels {
            if !out.contains(&l.as_str()) {
                out.push(l);
            }
        }
        out
    }
}

/// Atlases built so far, keyed by type stem. A type whose sheet lies in
/// `sheets` (a mod's `<stem>.toml` plus picture) is loaded from there
/// instead of the sprite cache.
#[derive(Resource, Default)]
pub struct ShapeLibrary {
    shapes: HashMap<String, LoadedShape>,
    pub sheets: Option<PathBuf>,
}

impl ShapeLibrary {
    pub fn get_or_load(
        &mut self,
        install: &Installation,
        palette: &Palette,
        stem: &str,
        images: &mut Assets<Image>,
        layouts: &mut Assets<TextureAtlasLayout>,
    ) -> Option<&LoadedShape> {
        if !self.shapes.contains_key(stem) {
            let loaded = self
                .load_sheet(stem, images, layouts)
                .or_else(|| Self::load_cache(install, palette, stem, images, layouts))?;
            self.shapes.insert(stem.to_string(), loaded);
        }
        self.shapes.get(stem)
    }

    /// Labels of a loaded type's frames.
    pub fn labels(&self, stem: &str) -> Option<&[String]> {
        self.shapes.get(stem).map(|s| s.labels.as_slice())
    }

    fn load_sheet(
        &self,
        stem: &str,
        images: &mut Assets<Image>,
        layouts: &mut Assets<TextureAtlasLayout>,
    ) -> Option<LoadedShape> {
        let dir = self.sheets.as_ref()?;
        let index = dir.join(format!("{stem}.toml"));
        if !index.is_file() {
            return None;
        }
        let sheet = match Sheet::load(&index) {
            Ok(s) => s,
            Err(e) => {
                warn!("{}: {e}", index.display());
                return None;
            }
        };
        let pic = match Picture::load(dir.join(&sheet.image)) {
            Ok(p) => p,
            Err(e) => {
                warn!("{}: {}: {e}", index.display(), sheet.image);
                return None;
            }
        };
        let (main, shadow) = match sprites::build_sheet_atlases(&pic, &sheet) {
            Ok(a) => a,
            Err(e) => {
                warn!("{}: {e}", index.display());
                return None;
            }
        };
        info!("{stem}: sprites from {}", index.display());
        Some(LoadedShape {
            image: images.add(main.image),
            layout: layouts.add(main.layout),
            frames: main.frames,
            shadow: shadow.map(|a| (images.add(a.image), layouts.add(a.layout), a.frames)),
            labels: sheet.labels(),
            flags: sheet.frames.iter().map(|f| f.flags.clone()).collect(),
        })
    }

    fn load_cache(
        install: &Installation,
        palette: &Palette,
        stem: &str,
        images: &mut Assets<Image>,
        layouts: &mut Assets<TextureAtlasLayout>,
    ) -> Option<LoadedShape> {
        let records = install.shape_records(stem)?;
        let main = sprites::build_atlas(&install.shapes, palette, &records.images).ok()?;
        let shadow = if records.shadows.is_empty() {
            None
        } else {
            sprites::build_atlas(&install.shapes, palette, &records.shadows)
                .ok()
                .map(|a| (images.add(a.image), layouts.add(a.layout), a.frames))
        };
        let mut labels: Vec<String> = install
            .type_def(stem)
            .map(|d| d.frames.iter().map(|f| f.animation.clone()).collect())
            .unwrap_or_default();
        labels.resize(main.frames.len(), "A".to_string());
        let mut flags: Vec<Vec<String>> = install
            .type_def(stem)
            .map(|d| d.frames.iter().map(|f| f.flags.clone()).collect())
            .unwrap_or_default();
        flags.resize(main.frames.len(), Vec::new());
        Some(LoadedShape {
            image: images.add(main.image),
            layout: layouts.add(main.layout),
            frames: main.frames,
            shadow,
            labels,
            flags,
        })
    }
}

/// Bevy world position (y up) of a cell's hotspot pixel, in source pixels.
pub fn cell_to_world(cell: Cell, g: &Grid) -> Vec2 {
    let (x, y) = cell.hotspot_px(g);
    Vec2::new(x as f32, -(y as f32))
}

/// Spawn one static frame of a loaded shape with its hotspot at `pos`.
pub fn spawn_frame(
    commands: &mut Commands,
    shape: &LoadedShape,
    frame: usize,
    pos: Vec2,
    z: f32,
) -> Entity {
    commands
        .spawn((
            Sprite::from_atlas_image(
                shape.image.clone(),
                TextureAtlas {
                    layout: shape.layout.clone(),
                    index: frame,
                },
            ),
            shape.frames[frame].anchor(),
            Transform::from_translation(pos.extend(z)),
        ))
        .id()
}

/// Deterministic per-cell variation so terrain does not repeat visibly.
fn variation(cell: Cell, count: usize) -> usize {
    let h = (cell.x as u32).wrapping_mul(0x9E37_79B1) ^ (cell.y as u32).wrapping_mul(0x85EB_CA6B);
    (h.rotate_left(13) as usize) % count.max(1)
}

/// Draw every cell of an island with the terrain set of `theme`.
pub fn spawn_island(
    commands: &mut Commands,
    install: &Installation,
    lib: &mut ShapeLibrary,
    palette: &Palette,
    images: &mut Assets<Image>,
    layouts: &mut Assets<TextureAtlasLayout>,
    island: &IslandMap,
    theme: Theme,
    platform: bool,
    lit: bool,
    cfg: &Config,
) {
    let world_grid = cfg.grid.clone();
    let Some(isle_def) = install.type_def("isle") else {
        return;
    };
    let mut by_piece = HashMap::new();
    let core = if platform {
        Vec::new()
    } else {
        isle::core_frames(isle_def, theme)
    };
    let Some(shape) = lib.get_or_load(install, palette, "isle", images, layouts) else {
        return;
    };
    // Generated ground takes the place of the filled tiles, in the colours
    // of this theme's own filled tiles, read from the atlas.
    let ground_ramp = if cfg.fringe.generated_ground && !platform {
        tile_ramp(
            images,
            layouts,
            shape,
            &isle::frames(isle_def, theme, isle::Piece::Filled),
        )
    } else {
        Vec::new()
    };
    let mut ground_cells: Vec<Cell> = Vec::new();
    let mut pieces = Vec::new();
    for cell in island.cells() {
        let Some(piece) = island.piece_at(cell) else {
            continue;
        };
        pieces.push((cell, piece));
        if !ground_ramp.is_empty() && (piece == isle::Piece::Filled || cfg.fringe.generated_rims) {
            ground_cells.push(cell);
            continue;
        }
        // Well inside the island the ground is the scrambler's core pieces.
        let depth = cfg.fringe.core_depth;
        let inland = depth > 0
            && piece == isle::Piece::Filled
            && (-depth..=depth)
                .all(|dy| (-depth..=depth).all(|dx| island.contains(cell.offset(dx, dy))));
        let frames = if inland && !core.is_empty() {
            &core
        } else {
            &*by_piece
                .entry(piece)
                .or_insert_with(|| isle::frames(isle_def, theme, piece))
        };
        if frames.is_empty() {
            continue;
        }
        let columns = cfg.fringe.core_columns;
        let frame = if inland && !core.is_empty() && columns > 0 {
            // The core pieces in order: the tile of this cell's place in the big picture.
            let rows = (core.len() as i32 / columns).max(1);
            frames[((cell.y.rem_euclid(rows) * columns + cell.x.rem_euclid(columns)) as usize)
                .min(frames.len() - 1)]
        } else {
            frames[variation(cell, frames.len())]
        };
        let e = spawn_frame(
            commands,
            shape,
            frame,
            cell_to_world(cell, &world_grid),
            Z_TERRAIN + if platform { 0.5 } else { 0.0 },
        );
        commands.entity(e).insert(TerrainTile { platform });
    }
    if !ground_cells.is_empty() {
        generated_ground(
            commands,
            images,
            palette,
            &ground_cells,
            ground_ramp,
            theme,
            &cfg.fringe,
            &world_grid,
        );
    }
    // The underside, behind the ground: one rock under a three-by-three
    // island, stalactites under a bigger island's bottom rim.
    let fr = &cfg.fringe;
    let z = Z_TERRAIN - 0.5 + if platform { 0.25 } else { 0.0 };
    let (min_x, min_y) = (
        island.cells().map(|c| c.x).min().unwrap_or(0),
        island.cells().map(|c| c.y).min().unwrap_or(0),
    );
    let (max_x, max_y) = (
        island.cells().map(|c| c.x).max().unwrap_or(0),
        island.cells().map(|c| c.y).max().unwrap_or(0),
    );
    if island.len() == 9 && max_x - min_x == 2 && max_y - min_y == 2 {
        if let Some(stalag) = lib.get_or_load(install, palette, &fr.stalag, images, layouts) {
            if fr.stalag_frame < stalag.frames.len() {
                let e = spawn_frame(
                    commands,
                    stalag,
                    fr.stalag_frame,
                    cell_to_world(Cell::new(max_x, max_y), &world_grid),
                    z,
                );
                commands.entity(e).insert(TerrainTile { platform });
            }
        }
        return;
    }
    if fr.generated && !platform {
        generated_undersides(commands, images, palette, &pieces, fr, lit, &world_grid, z);
        return;
    }
    let Some(fringe) = lib.get_or_load(install, palette, &fr.kind, images, layouts) else {
        return;
    };
    // Per label: the plain rock, and the dwellings as the island's state wants them.
    let mut by_label: HashMap<&str, (Vec<usize>, Vec<usize>)> = HashMap::new();
    let dwelling_flag = if lit { &fr.lit_flag } else { &fr.unlit_flag };
    for (cell, piece) in pieces {
        let Some(label) = fr.pieces.get(piece.label()) else {
            continue;
        };
        let (plain, dwellings) = by_label.entry(label.as_str()).or_insert_with(|| {
            let of = |want: &dyn Fn(&[String]) -> bool| {
                (0..fringe.labels.len())
                    .filter(|&i| {
                        fringe.labels[i].eq_ignore_ascii_case(label) && want(&fringe.flags[i])
                    })
                    .collect::<Vec<usize>>()
            };
            (
                of(&|f: &[String]| f.is_empty()),
                of(&|f: &[String]| f.iter().any(|x| x.eq_ignore_ascii_case(dwelling_flag))),
            )
        });
        // A steady share of the wall pieces, the same ones every time, are lived in.
        let roll = (variation(cell.offset(7, 13), 1000) as f32) / 1000.0;
        let frames = if !platform && !dwellings.is_empty() && roll < fr.dwelling_share {
            &*dwellings
        } else {
            &*plain
        };
        if frames.is_empty() {
            continue;
        }
        let frame = frames[variation(cell, frames.len())];
        let e = spawn_frame(
            commands,
            fringe,
            frame,
            cell_to_world(cell.offset(0, fr.hang), &world_grid),
            z,
        );
        commands.entity(e).insert(TerrainTile { platform });
    }
}

/// The colours a set of atlas frames is painted in, darkest first: every
/// colour that covers a fair share of their pixels. Generated ground uses
/// the ramp of the tiles it replaces, so it matches the rims beside it.
fn tile_ramp(
    images: &Assets<Image>,
    layouts: &Assets<TextureAtlasLayout>,
    shape: &LoadedShape,
    frames: &[usize],
) -> Vec<[u8; 3]> {
    let (Some(img), Some(layout)) = (images.get(&shape.image), layouts.get(&shape.layout)) else {
        return Vec::new();
    };
    let Some(data) = img.data.as_ref() else {
        return Vec::new();
    };
    let stride = img.width() as usize * 4;
    let mut counts: HashMap<[u8; 3], u32> = HashMap::new();
    let mut total = 0u32;
    for &f in frames {
        let Some(rect) = layout.textures.get(f) else {
            continue;
        };
        for y in rect.min.y..rect.max.y {
            for x in rect.min.x..rect.max.x {
                let i = y as usize * stride + x as usize * 4;
                if let Some(px) = data.get(i..i + 4).filter(|p| p[3] > 0) {
                    *counts.entry([px[0], px[1], px[2]]).or_insert(0) += 1;
                    total += 1;
                }
            }
        }
    }
    // Darkest first, and each colour as often as the tiles use it: the
    // generator spreads brightness evenly over the ramp, so the ground
    // keeps the tiles' own mix (the green flecks in wind-blown ground,
    // say) and the drifts only tilt it.
    let mut used: Vec<([u8; 3], u32)> = counts
        .into_iter()
        .filter(|(_, n)| *n * 200 >= total.max(1))
        .collect();
    used.sort_by_key(|(c, _)| c[0] as u32 * 30 + c[1] as u32 * 59 + c[2] as u32 * 11);
    let kept: u32 = used.iter().map(|(_, n)| *n).sum();
    let mut ramp = Vec::new();
    for (c, n) in used {
        let share = ((n as f64 / kept.max(1) as f64) * 128.0).round().max(1.0) as usize;
        ramp.extend(std::iter::repeat_n(c, share));
    }
    ramp
}

/// One picture of ground over an island's filled cells.
fn generated_ground(
    commands: &mut Commands,
    images: &mut Assets<Image>,
    palette: &Palette,
    cells: &[Cell],
    ramp: Vec<[u8; 3]>,
    theme: Theme,
    fr: &islefall_sim::config::FringeRules,
    g: &Grid,
) {
    let name = match theme {
        Theme::Sun => "sun",
        Theme::Thunder => "thunder",
        Theme::Wind => "wind",
        Theme::Rain => "rain",
    };
    let (min_x, min_y) = (
        cells.iter().map(|c| c.x).min().unwrap_or(0),
        cells.iter().map(|c| c.y).min().unwrap_or(0),
    );
    let (max_x, max_y) = (
        cells.iter().map(|c| c.x).max().unwrap_or(0),
        cells.iter().map(|c| c.y).max().unwrap_or(0),
    );
    let set: std::collections::HashSet<(i32, i32)> = cells.iter().map(|c| (c.x, c.y)).collect();
    let (cw, ch) = (g.cell_w as u32, g.cell_h as u32);
    let ground = ground_generator(palette, ramp, name, fr, g);
    let seed = (min_x as u32).wrapping_mul(0x9E37_79B1)
        ^ (min_y as u32).wrapping_mul(0x85EB_CA6B)
        ^ 0x6d2b;
    let pic = ground.surface(
        (max_x - min_x + 1) as u32 * cw,
        (max_y - min_y + 1) as u32 * ch,
        seed,
        |x, y| set.contains(&(min_x + (x / cw) as i32, min_y + (y / ch) as i32)),
    );
    let pic = if fr.generated_rims {
        let r = &fr.rim;
        islefall_art::rim::Rim {
            ramp: r.ramp.iter().map(|c| snap(palette, *c)).collect(),
            width: r.width,
            wander: r.wander,
            round: r.round,
            face: r.face,
            inset_top: r.inset_top,
            inset_side: r.inset_side,
        }
        .trim(&pic, seed)
    } else {
        pic
    };
    let at = Vec3::new(
        (min_x * g.cell_w) as f32,
        -((min_y * g.cell_h) as f32),
        Z_TERRAIN,
    );
    commands.spawn((
        Sprite::from_image(images.add(picture_image(pic))),
        bevy::sprite::Anchor::TOP_LEFT,
        Transform::from_translation(at),
        TerrainTile { platform: false },
    ));
}

/// A generated picture as a texture, pixel for pixel.
pub fn picture_image(pic: islefall_art::Picture) -> Image {
    let mut image = Image::new(
        bevy::render::render_resource::Extent3d {
            width: pic.width,
            height: pic.height,
            depth_or_array_layers: 1,
        },
        bevy::render::render_resource::TextureDimension::D2,
        pic.rgba,
        bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
        bevy::asset::RenderAssetUsages::RENDER_WORLD | bevy::asset::RenderAssetUsages::MAIN_WORLD,
    );
    image.sampler = bevy::image::ImageSampler::nearest();
    image
}

/// The name of a theme in the rules.
pub fn theme_name(theme: Theme) -> &'static str {
    match theme {
        Theme::Sun => "sun",
        Theme::Thunder => "thunder",
        Theme::Wind => "wind",
        Theme::Rain => "rain",
    }
}

/// The ground generator of a theme, with the given ramp.
pub fn ground_generator(
    palette: &Palette,
    ramp: Vec<[u8; 3]>,
    theme: &str,
    fr: &islefall_sim::config::FringeRules,
    g: &Grid,
) -> islefall_art::ground::Ground {
    let rules = fr
        .ground
        .get(theme)
        .or_else(|| fr.ground.get("default"))
        .cloned()
        .unwrap_or_default();
    let (cw, ch) = (g.cell_w as u32, g.cell_h as u32);
    islefall_art::ground::Ground {
        ramp,
        drift: rules.drift,
        patch: rules.patch,
        drift_strength: rules.drift_strength,
        patch_strength: rules.patch_strength,
        grain: rules.grain,
        squash: ch as f64 / cw as f64,
        clump_spacing: rules.clump_spacing,
        clump_density: rules.clump_density,
        clump_strength: rules.clump_strength,
        accents: rules
            .accents
            .iter()
            .map(|a| islefall_art::ground::Accent {
                ramp: a.ramp.iter().map(|c| snap(palette, *c)).collect(),
                scale: a.scale,
                coverage: a.coverage,
            })
            .collect(),
        specks: rules
            .specks
            .iter()
            .map(|s| islefall_art::ground::Speck {
                colour: snap(palette, s.colour),
                per_1000px: s.per_1000px,
            })
            .collect(),
        crack_spacing: rules.crack_spacing,
        crack_colour: snap(palette, rules.crack_colour),
    }
}

/// The ramp of a theme's filled tiles, read from the atlas.
pub fn theme_ramp(
    install: &Installation,
    lib: &mut ShapeLibrary,
    palette: &Palette,
    images: &mut Assets<Image>,
    layouts: &mut Assets<TextureAtlasLayout>,
    theme: Theme,
) -> Vec<[u8; 3]> {
    let Some(isle_def) = install.type_def("isle") else {
        return Vec::new();
    };
    let Some(shape) = lib.get_or_load(install, palette, "isle", images, layouts) else {
        return Vec::new();
    };
    tile_ramp(
        images,
        layouts,
        shape,
        &isle::frames(isle_def, theme, isle::Piece::Filled),
    )
}

/// The most common strong colour of an atlas frame: a player's colour,
/// read from the emblem drawn in it.
pub fn frame_colour(
    images: &Assets<Image>,
    layouts: &Assets<TextureAtlasLayout>,
    shape: &LoadedShape,
    frame: usize,
) -> Option<[u8; 3]> {
    let (img, layout) = (images.get(&shape.image)?, layouts.get(&shape.layout)?);
    let data = img.data.as_ref()?;
    let rect = layout.textures.get(frame)?;
    let stride = img.width() as usize * 4;
    let mut counts: HashMap<[u8; 3], u32> = HashMap::new();
    for y in rect.min.y..rect.max.y {
        for x in rect.min.x..rect.max.x {
            let i = y as usize * stride + x as usize * 4;
            let (r, g, b, a) = (data[i], data[i + 1], data[i + 2], data[i + 3]);
            let (hi, lo) = (r.max(g).max(b), r.min(g).min(b));
            if a > 0 && hi > 80 && hi - lo > 60 {
                *counts.entry([r, g, b]).or_default() += 1;
            }
        }
    }
    counts.into_iter().max_by_key(|(_, n)| *n).map(|(c, _)| c)
}

/// The two pictures of a generated islet for the owner's colour and the
/// theme: the top, and the rock under it starting at the top's bottom row.
pub fn generated_islet(
    palette: &Palette,
    ramp: Vec<[u8; 3]>,
    theme: Theme,
    colour: [u8; 3],
    seed: u32,
    fr: &islefall_sim::config::FringeRules,
    g: &Grid,
    foot: (i32, i32),
) -> (islefall_art::Picture, islefall_art::Picture) {
    let r = &fr.rock;
    let shade = |c: [u8; 3], k: f32| {
        snap(
            palette,
            [
                (c[0] as f32 * k).min(255.0) as u8,
                (c[1] as f32 * k).min(255.0) as u8,
                (c[2] as f32 * k).min(255.0) as u8,
            ],
        )
    };
    let islet = islefall_art::islet::Islet {
        ground: ground_generator(palette, ramp, theme_name(theme), fr, g),
        rock: islefall_art::rock::Rock {
            ramp: r.ramp.iter().map(|c| snap(palette, *c)).collect(),
            depth_min: fr.islet_depth[0],
            depth_max: fr.islet_depth[1].max(fr.islet_depth[0] + 1),
            end_depth: r.end_depth.min(fr.islet_depth[0]),
            taper: r.taper,
            lobe: r.lobe * 0.6,
            tooth: r.tooth * 0.7,
            windows_per_100px: 0.0,
            lit: false,
            pane: snap(palette, r.pane),
        },
        light: shade(colour, 1.15),
        dark: shade(colour, 0.6),
        width: (foot.0 * g.cell_w) as u32,
        height: (foot.1 * g.cell_h) as u32,
        wobble: fr.islet_wobble,
        band: fr.islet_band,
    };
    islet.pictures(seed)
}

/// The palette's nearest colour, so generated art sits beside the sprites.
pub fn snap(palette: &Palette, rgb: [u8; 3]) -> [u8; 3] {
    let far = |c: &[u8; 3]| {
        (0..3)
            .map(|k| (c[k] as i32 - rgb[k] as i32).pow(2))
            .sum::<i32>()
    };
    palette
        .colors
        .iter()
        .min_by_key(|c| far(c))
        .copied()
        .unwrap_or(rgb)
}

/// Undersides from the rock generator: one strip of rock under every run
/// of bottom-facing rim cells, its top at the rim row's lower edge.
fn generated_undersides(
    commands: &mut Commands,
    images: &mut Assets<Image>,
    palette: &Palette,
    pieces: &[(Cell, isle::Piece)],
    fr: &islefall_sim::config::FringeRules,
    lit: bool,
    g: &Grid,
    z: f32,
) {
    let mut bottom: Vec<Cell> = pieces
        .iter()
        .filter(|(_, p)| fr.pieces.contains_key(p.label()))
        .map(|(c, _)| *c)
        .collect();
    bottom.sort_by_key(|c| (c.y, c.x));
    let mut k = 0;
    while k < bottom.len() {
        let mut end = k;
        while end + 1 < bottom.len()
            && bottom[end + 1].y == bottom[k].y
            && bottom[end + 1].x == bottom[end].x + 1
        {
            end += 1;
        }
        let (first, cells) = (bottom[k], (end - k + 1) as u32);
        k = end + 1;
        let r = &fr.rock;
        // A short run carries less rock than a long one.
        let depth_max = r.depth_max.min(14 + cells * 3).max(r.end_depth + 1);
        let rock = islefall_art::rock::Rock {
            ramp: r.ramp.iter().map(|c| snap(palette, *c)).collect(),
            depth_min: r.depth_min.min(depth_max),
            depth_max,
            end_depth: r.end_depth,
            taper: r.taper,
            lobe: r.lobe,
            tooth: r.tooth,
            windows_per_100px: r.windows_per_100px,
            lit,
            pane: snap(palette, r.pane),
        };
        let seed =
            (first.x as u32).wrapping_mul(0x9E37_79B1) ^ (first.y as u32).wrapping_mul(0x85EB_CA6B);
        let pic = rock.underside(cells * g.cell_w as u32, seed);
        let mut image = Image::new(
            bevy::render::render_resource::Extent3d {
                width: pic.width,
                height: pic.height,
                depth_or_array_layers: 1,
            },
            bevy::render::render_resource::TextureDimension::D2,
            pic.rgba,
            bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
            bevy::asset::RenderAssetUsages::RENDER_WORLD,
        );
        image.sampler = bevy::image::ImageSampler::nearest();
        let at = Vec3::new(
            (first.x * g.cell_w) as f32,
            -(((first.y + 1) * g.cell_h) as f32),
            z,
        );
        commands.spawn((
            Sprite::from_image(images.add(image)),
            bevy::sprite::Anchor::TOP_LEFT,
            Transform::from_translation(at),
            TerrainTile { platform: false },
        ));
    }
}

/// Which structure a sprite was drawn for, and the look it was drawn
/// with; a sprite outlives list changes while these still match.
#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub struct StructureKey {
    pub id: u32,
    pub kind: String,
    pub level: u8,
}

impl StructureKey {
    pub fn of(st: &islefall_sim::structure::Structure) -> Self {
        StructureKey {
            id: st.id,
            kind: st.kind.clone(),
            level: st.level,
        }
    }
}

/// Draw one structure: its picture underneath, if it has one, and its
/// animated frames.
pub fn spawn_structure(
    commands: &mut Commands,
    install: &Installation,
    lib: &mut ShapeLibrary,
    palette: &Palette,
    images: &mut Assets<Image>,
    layouts: &mut Assets<TextureAtlasLayout>,
    world: &World,
    i: usize,
) {
    let st = &world.structures[i];
    // An Edge Farm's frames mirror the island tiles: it is drawn as the
    // ploughed version of the very piece it grows on.
    if st.blocks_bridges {
        let g = &world.cfg.grid;
        let cell = st.cell;
        let piece = world
            .islands
            .iter()
            .find_map(|isl| isl.piece_at(cell))
            .unwrap_or(islefall_data::isle::Piece::Filled);
        let theme = world.island_theme_at(cell);
        let frames = install
            .type_def(&st.kind)
            .map(|d| isle::frames(d, theme, piece))
            .unwrap_or_default();
        let Some(shape) = lib.get_or_load(install, palette, &st.kind, images, layouts) else {
            return;
        };
        if let Some(&frame) = frames
            .get(variation(cell, frames.len().max(1)))
            .filter(|&&f| f < shape.frames.len())
        {
            let mut plan = structure_frames(
                shape,
                &world.cfg.animation,
                &[],
                cell,
                &st.kind,
                st.variant,
                st.level,
                "sun",
            );
            plan.sequence = vec![frame];
            plan.base = None;
            let e = spawn_frame(
                commands,
                shape,
                frame,
                cell_to_world(cell, g),
                Z_TERRAIN + 0.75,
            );
            commands
                .entity(e)
                .insert((StructureSprite(i), StructureKey::of(st), plan));
        }
        return;
    }
    {
        let Some(shape) = lib.get_or_load(install, palette, &st.kind, images, layouts) else {
            return;
        };
        let ground = match world.island_theme_at(st.centre()) {
            Theme::Sun => "sun",
            Theme::Thunder => "thunder",
            Theme::Wind => "wind",
            Theme::Rain => "rain",
        };
        let plan = structure_frames(
            shape,
            &world.cfg.animation,
            install
                .type_def(&st.kind)
                .map(|d| d.flags.as_slice())
                .unwrap_or(&[]),
            st.cell,
            &st.kind,
            st.variant,
            st.level,
            ground,
        );
        let z = Z_STRUCTURE + st.cell.y as f32 * 0.01;
        // The picture's hotspot sits `hotFootRatio` cells in from the
        // hotspot cell's bottom-right corner (the original's convention).
        let (rx, ry) = world
            .types
            .get(&st.kind.to_lowercase())
            .map(|r| r.hot_foot)
            .unwrap_or((0.0, 0.0));
        let g = &world.cfg.grid;
        let pos = cell_to_world(st.cell, g)
            + Vec2::new(-(rx as f32 * g.cell_w as f32), ry as f32 * g.cell_h as f32);
        if let Some(base) = plan.base {
            let b = spawn_frame(commands, shape, base, pos, z);
            commands
                .entity(b)
                .insert((StructureSprite(i), StructureKey::of(st), StructureBase));
        }
        let e = spawn_frame(commands, shape, plan.sequence[0], pos, z + 0.001);
        commands
            .entity(e)
            .insert((StructureSprite(i), StructureKey::of(st), plan));
    }
}

/// Marks the picture drawn underneath a structure's animated frames.
#[derive(Component)]
pub struct StructureBase;

/// What a standing structure shows: a looping idle, a variant picked per
/// cell, or its default frame. Also marks what the turret can do.
#[derive(Component, Clone, Debug)]
pub struct StructureFrames {
    /// Frames to cycle; one frame means a still.
    pub sequence: Vec<usize>,
    /// A frame drawn underneath when the idle frames are an overlay (a
    /// Temple's window lights) rather than whole pictures.
    pub base: Option<usize>,
    /// Placement of every frame, for anchoring.
    pub frames: Vec<FrameInfo>,
    /// Frames of the firing animation drawn over the picture; empty if none.
    pub fire: Vec<usize>,
    /// An all-round turret's frames in bearing order, and each one's
    /// bearing in degrees clockwise from north; empty for other types.
    pub ring: Vec<usize>,
    pub ring_bearings: Vec<f32>,
    /// Frames of each cardinal firing animation, by direction name.
    pub cardinal: HashMap<String, Vec<usize>>,
    /// How many runs the idle splits into, full to empty; 1 for one loop.
    pub stages: u32,
}

/// A frame's flags without the role tags, for grouping frames that share a look.
fn look_flags(flags: &[String], tags: &[String]) -> Vec<String> {
    let mut v: Vec<String> = flags
        .iter()
        .filter(|f| !tags.iter().any(|t| t.eq_ignore_ascii_case(f)))
        .map(|f| f.to_lowercase())
        .collect();
    v.sort();
    v
}

pub fn structure_frames(
    shape: &LoadedShape,
    rules: &islefall_sim::config::Animation,
    type_flags: &[String],
    cell: Cell,
    kind: &str,
    pinned: Option<u32>,
    level: u8,
    ground: &str,
) -> StructureFrames {
    let n = shape.labels.len();
    let default = (0..n)
        .find(|&i| {
            shape.flags[i]
                .iter()
                .any(|f| f.eq_ignore_ascii_case("default"))
        })
        .unwrap_or(0);
    let default_look = look_flags(
        shape.flags.get(default).map(Vec::as_slice).unwrap_or(&[]),
        &rules.tag_flags,
    );
    let untagged = |i: usize| {
        !shape.flags[i]
            .iter()
            .any(|f| rules.hidden_flags.iter().any(|t| t.eq_ignore_ascii_case(f)))
    };
    let group = |label: &str, look: &Vec<String>| -> Vec<usize> {
        (0..n)
            .filter(|&i| {
                shape.labels[i].eq_ignore_ascii_case(label)
                    && untagged(i)
                    && look_flags(&shape.flags[i], &rules.tag_flags) == *look
            })
            .collect()
    };
    // The idle label: the structure's level's, when that label has frames.
    let idle_label = rules
        .levels
        .get(level.max(1) as usize - 1)
        .filter(|l| (0..n).any(|i| shape.labels[i].eq_ignore_ascii_case(l) && untagged(i)))
        .cloned()
        .unwrap_or_else(|| rules.idle_label.clone());
    let idle = {
        let same = group(&idle_label, &default_look);
        if same.len() >= 2 {
            same
        } else {
            group(&idle_label, &Vec::new())
        }
    };
    let variants = if type_flags
        .iter()
        .any(|f| f.eq_ignore_ascii_case(&rules.variant_flag))
    {
        let own = group(&shape.labels[default], &default_look);
        // On another theme's ground, the same variants from the ground label's run for it.
        let other = rules.ground_label.as_deref().and_then(|label| {
            let k = rules
                .ground_order
                .iter()
                .position(|t| t.eq_ignore_ascii_case(ground))?;
            let all = group(label, &default_look);
            let runs = rules.ground_order.len().max(1);
            if all.is_empty() || all.len() % runs != 0 {
                return None;
            }
            let run = all.len() / runs;
            Some(all[k * run..(k + 1) * run].to_vec())
        });
        other.unwrap_or(own)
    } else {
        Vec::new()
    };
    let area = |i: usize| shape.frames[i].size.x as f32 * shape.frames[i].size.y as f32;
    let (sequence, base) = if variants.len() >= 2 {
        // A type with variants holds one still: a Temple's layout, a tree's shape.
        let pick = pinned
            .map(|f| f as usize % variants.len())
            .unwrap_or_else(|| variation(cell, variants.len()));
        (vec![variants[pick]], None)
    } else if idle.len() >= 2 {
        // A group's biggest frame with the rest much smaller is a picture
        // with overlays: draw it underneath and loop the overlays.
        let big = idle
            .iter()
            .copied()
            .max_by(|&a, &b| area(a).total_cmp(&area(b)))
            .unwrap_or(default);
        let big = if idle.contains(&default) && area(default) >= area(big) * rules.overlay_share {
            default
        } else {
            big
        };
        let overlays: Vec<usize> = idle
            .iter()
            .copied()
            .filter(|&i| i != big && area(i) < area(big) * rules.overlay_share)
            .collect();
        if overlays.len() == idle.len() - 1 {
            (overlays, Some(big))
        } else {
            let overlay = !idle.contains(&default);
            (idle, overlay.then_some(default))
        }
    } else {
        (vec![default], None)
    };
    // A firing animation is small overlays (the arm) drawn over the default
    // picture; the shooter rests as the picture alone.
    let fire: Vec<usize> = group(&rules.fire_label, &Vec::new())
        .into_iter()
        .filter(|&i| i != default && area(i) < area(default) * rules.overlay_share)
        .collect();
    let (sequence, base) = if fire.len() >= 2 {
        (vec![default], Some(default))
    } else {
        (sequence, base)
    };
    let mut cardinal: HashMap<String, Vec<usize>> = rules
        .cardinal
        .iter()
        .map(|(dir, label)| (dir.clone(), group(label, &Vec::new())))
        .filter(|(_, f)| !f.is_empty())
        .collect();
    let spelled = rules.fire_sequences.get(kind);
    // An all-round turret: whole pictures of the fire label lie between the
    // direction groups and are the bearings in between; the run is a ring.
    let pictures = group(&rules.fire_label, &Vec::new())
        .into_iter()
        .any(|i| i != default && area(i) >= area(default) * rules.overlay_share);
    let (ring, ring_bearings) = if pictures && cardinal.len() >= 2 && spelled.is_none() {
        let mut ring = Vec::new();
        let mut marks = Vec::new();
        for i in (0..n).filter(|&i| untagged(i)) {
            let dir = rules
                .cardinal
                .iter()
                .find(|(_, l)| shape.labels[i].eq_ignore_ascii_case(l))
                .map(|(d, _)| d.as_str());
            if let Some(dir) = dir {
                ring.push(i);
                marks.push(compass(dir));
            } else if shape.labels[i].eq_ignore_ascii_case(&rules.fire_label) {
                ring.push(i);
                marks.push(None);
            }
        }
        let bearings = ring_bearings(&marks);
        (ring, bearings)
    } else {
        (Vec::new(), Vec::new())
    };
    // Sequences spelled out in the rules replace the label groups.
    for (dir, seq) in spelled.into_iter().flatten() {
        let seq: Vec<usize> = seq.iter().copied().filter(|&i| i < n).collect();
        if !seq.is_empty() {
            cardinal.insert(dir.clone(), seq);
        }
    }
    // Direction frames smaller than the picture are sparks drawn over it,
    // so such a turret needs its picture underneath.
    let sparks = cardinal
        .values()
        .flatten()
        .any(|&i| area(i) < area(default) * rules.overlay_share);
    let base = if sparks { base.or(Some(default)) } else { base };
    let stages = rules.stages.get(kind).copied().unwrap_or(1).max(1);
    StructureFrames {
        sequence,
        base,
        frames: shape.frames.clone(),
        fire,
        ring,
        ring_bearings,
        cardinal,
        stages,
    }
}

/// Bearing of a direction name from the rules, degrees clockwise from north.
fn compass(dir: &str) -> Option<f32> {
    match dir {
        "north" => Some(0.0),
        "east" => Some(90.0),
        "south" => Some(180.0),
        "west" => Some(270.0),
        _ => None,
    }
}

/// Bearings of a ring of frames where only some (`Some`) are known: the
/// rest turn evenly clockwise from the known one before them to the known
/// one after, wrapping round the ring.
pub fn ring_bearings(marks: &[Option<f32>]) -> Vec<f32> {
    let n = marks.len();
    let known: Vec<usize> = (0..n).filter(|&i| marks[i].is_some()).collect();
    if known.is_empty() {
        return vec![0.0; n];
    }
    (0..n)
        .map(|i| {
            if let Some(b) = marks[i] {
                return b;
            }
            let before = known
                .iter()
                .rev()
                .find(|&&k| k < i)
                .or(known.last())
                .copied()
                .unwrap_or(0);
            let after = known
                .iter()
                .find(|&&k| k > i)
                .or(known.first())
                .copied()
                .unwrap_or(0);
            let (b0, mut b1) = (marks[before].unwrap_or(0.0), marks[after].unwrap_or(0.0));
            if b1 <= b0 {
                b1 += 360.0;
            }
            let span = (after + n - before) % n;
            let span = if span == 0 { n } else { span };
            let step = (i + n - before) % n;
            (b0 + (b1 - b0) * step as f32 / span as f32).rem_euclid(360.0)
        })
        .collect()
}

/// Marks a bridge tile sprite so the layer can be rebuilt.
#[derive(Component)]
/// A bridge tile, with its cell when it is one cell's picture.
pub struct BridgeTile(pub Option<Cell>);

/// Draw every bridge cell of the world with the tile matching its connections.
/// The generated pictures of bridge cells, made as they are first needed.
#[derive(Default)]
pub struct BridgeArt {
    tiles: HashMap<(u8, u8, u32), Handle<Image>>,
    landings: HashMap<u8, Handle<Image>>,
}

fn deck(
    palette: &Palette,
    fr: &islefall_sim::config::FringeRules,
    g: &Grid,
    hard: bool,
) -> islefall_art::bridge::Deck {
    let d = &fr.deck;
    let ramp = if hard { &d.hard_ramp } else { &d.ramp };
    islefall_art::bridge::Deck {
        ramp: ramp.iter().map(|c| snap(palette, *c)).collect(),
        rail: snap(palette, d.rail),
        rail_dark: snap(palette, d.rail_dark),
        girder: snap(palette, d.girder),
        board: d.board,
        grain: d.grain,
        skirt: d.skirt,
        inset: d.inset,
        drop: d.drop,
        width: g.cell_w as u32,
        height: g.cell_h as u32,
    }
}

/// Every bridge cell from the deck generator, and the boards it lays on
/// the shores it touches.
pub fn spawn_generated_bridges(
    commands: &mut Commands,
    palette: &Palette,
    images: &mut Assets<Image>,
    art: &mut BridgeArt,
    world: &World,
) {
    use islefall_art::bridge::{EAST, NORTH, SOUTH, WEST};
    let (fr, g) = (&world.cfg.fringe, &world.cfg.grid);
    let mut draw = |image: Handle<Image>, cell: Cell, z: f32, tile: Option<Cell>| {
        commands.spawn((
            Sprite::from_image(image),
            bevy::sprite::Anchor::TOP_LEFT,
            Transform::from_xyz((cell.x * g.cell_w) as f32, -((cell.y * g.cell_h) as f32), z),
            BridgeTile(tile),
        ));
    };
    for (&cell, &state) in &world.bridges {
        let mask = world.bridge_connections(cell);
        let variant = variation(cell, fr.deck.variants.max(1) as usize) as u32;
        let look = match state {
            BridgeState::Normal => 0u8,
            BridgeState::Cracked => 1,
            BridgeState::Hard => 2,
        };
        let image = art
            .tiles
            .entry((mask, look, variant))
            .or_insert_with(|| {
                let seed = (mask as u32) << 8 | variant;
                images.add(picture_image(deck(palette, fr, g, look == 2).tile(
                    mask,
                    look == 1,
                    seed,
                )))
            })
            .clone();
        draw(image, cell, Z_BRIDGE + cell.y as f32 * 0.001, Some(cell));
        for (side, dx, dy) in [(NORTH, 0, -1), (EAST, 1, 0), (SOUTH, 0, 1), (WEST, -1, 0)] {
            let land = cell.offset(dx, dy);
            if !world.is_land(land) {
                continue;
            }
            let image = art
                .landings
                .entry(side)
                .or_insert_with(|| {
                    images.add(picture_image(
                        deck(palette, fr, g, false).landing(side, side as u32),
                    ))
                })
                .clone();
            draw(image, land, Z_BRIDGE - 0.5 + land.y as f32 * 0.001, None);
        }
    }
}

pub fn spawn_bridges(
    commands: &mut Commands,
    install: &Installation,
    lib: &mut ShapeLibrary,
    palette: &Palette,
    images: &mut Assets<Image>,
    layouts: &mut Assets<TextureAtlasLayout>,
    world: &World,
) {
    let Some(def) = install.type_def("bridge") else {
        return;
    };
    let Some(shape) = lib.get_or_load(install, palette, "bridge", images, layouts) else {
        return;
    };
    let mut by_mask: HashMap<(u8, BridgeState), Vec<usize>> = HashMap::new();
    for (&cell, &state) in &world.bridges {
        let mask = world.bridge_connections(cell);
        let condition = match state {
            BridgeState::Normal => bridge::Condition::Normal,
            BridgeState::Cracked => bridge::Condition::Cracked,
            BridgeState::Hard => bridge::Condition::Hard,
        };
        let frames = by_mask
            .entry((mask, state))
            .or_insert_with(|| bridge::frames(def, mask, condition));
        if frames.is_empty() {
            continue;
        }
        let frame = frames[variation(cell, frames.len())];
        let z = Z_BRIDGE + cell.y as f32 * 0.001;
        let e = spawn_frame(
            commands,
            shape,
            frame,
            cell_to_world(cell, &world.cfg.grid),
            z,
        );
        commands.entity(e).insert(BridgeTile(Some(cell)));
    }
    spawn_bridge_connectors(commands, install, lib, palette, images, layouts, world);
}

/// Where a bridge meets island land, overlay the island's rim cell with the
/// connector ramp. `bridgeconnector` frames are ordered by where the island
/// lies from the bridge: north, east, south, west.
fn spawn_bridge_connectors(
    commands: &mut Commands,
    install: &Installation,
    lib: &mut ShapeLibrary,
    palette: &Palette,
    images: &mut Assets<Image>,
    layouts: &mut Assets<TextureAtlasLayout>,
    world: &World,
) {
    let Some(def) = install.type_def("bridgeconnector") else {
        return;
    };
    let Some(shape) = lib.get_or_load(install, palette, "bridgeconnector", images, layouts) else {
        return;
    };
    // Every ramp is drawn on the island cell the bridge touches; the
    // frames' hotspots put it on that cell's side facing the bridge.
    // Bridge tiles start two pixels below their cell's top, so a bridge
    // hanging off an island's bottom edge would show sky there: the north
    // ramp is drawn once more over the top of the bridge cell.
    let g = &world.cfg.grid;
    let mut done = std::collections::HashSet::new();
    for &cell in world.bridges.keys() {
        for (frame, dx, dy) in [(0usize, 0, -1), (1, 1, 0), (2, 0, 1), (3, -1, 0)] {
            let land = cell.offset(dx, dy);
            if frame >= def.frames.len() || !world.is_land(land) || !done.insert((cell, frame)) {
                continue;
            }
            let z = Z_BRIDGE - 0.5 + land.y as f32 * 0.001;
            let mut spots = vec![cell_to_world(land, g)];
            if frame == 0 {
                let lip = shape.frames[frame].size.y as f32;
                spots.push(cell_to_world(cell, g) + Vec2::new(0.0, g.cell_h as f32 - lip));
            }
            for pos in spots {
                let e = spawn_frame(commands, shape, frame, pos, z);
                commands.entity(e).insert(BridgeTile(None));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ring_bearings;

    #[test]
    fn ring_turns_evenly_between_known_bearings() {
        // Four direction frames with two in-between pictures after each.
        let marks = [
            Some(0.0),
            None,
            None,
            Some(90.0),
            None,
            None,
            Some(180.0),
            None,
            None,
            Some(270.0),
            None,
            None,
        ];
        let b = ring_bearings(&marks);
        assert_eq!(b[1], 30.0);
        assert_eq!(b[2], 60.0);
        assert_eq!(b[4], 120.0);
        assert_eq!(b[10], 300.0, "wraps from west back to north");
        assert_eq!(b[11], 330.0);
    }

    #[test]
    fn ring_with_one_known_bearing_turns_full_circle() {
        let b = ring_bearings(&[Some(0.0), None, None, None]);
        assert_eq!(b, vec![0.0, 90.0, 180.0, 270.0]);
        assert_eq!(ring_bearings(&[None, None]), vec![0.0, 0.0]);
    }
}
