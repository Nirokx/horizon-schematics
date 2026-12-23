//! The placements in the world: every block near the player is checked against
//! the loaded world, missing blocks are drawn as ghosts of their models and
//! wrong or extra ones as coloured boxes, section by section.
//!
//! A frame draws at most the API's 16,384 model copies, each with its cost.
//! So the nearest ghosts are drawn with their models, and the sections past
//! `MODEL_BLOCKS` of them as merged faces in the blocks' map colours.

use crate::blocks::{self, StateIds};
use mod_api::{
    BlockKey, BlockMetadata, BlockState, ChunkDeltaCursor, ClientHost, HostBlockStates, Identifier, LevelRef,
    LightCoords, ModelInstance, ModelRef, Overlay, WorldDepth, WorldDrawContext, WorldLine,
};
use schematics_engine::mesh::{self, SIDES};
use schematics_engine::schematic::BlockState as Named;
use schematics_engine::state::{Here, Placement, Settings, State, Verify};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The models of a coloured box: shaded by side as blocks are, and not.
pub const BOX: &str = "schematics:block/box";
pub const OVERLAY: &str = "schematics:block/overlay";

/// The time a frame may take for new or changed sections, and for checking
/// built ones against the world.
const BUILD_TIME: Duration = Duration::from_millis(4);
const CHECK_TIME: Duration = Duration::from_millis(2);
/// The most sections kept.
const SECTIONS: usize = 6000;
/// The most ghosts drawn with their own models.
const MODEL_BLOCKS: usize = 8192;

// Colours of the overlays, 0xAARRGGBB.
const WRONG_BLOCK: u32 = 0x78FF_3030;
const WRONG_STATE: u32 = 0x78FF_A020;
const EXTRA: u32 = 0x60FF_40FF;
const UNKNOWN: u32 = 0x9090_30FF;
const WATER: u32 = 0x3F_76E4;
const LAVA: u32 = 0xFF_6A00;
/// Blocks without a map colour.
const NO_COLOR: u32 = 0x8F_7748;

type Section3 = [i32; 3];
type Key = (u64, Section3);

/// Cells of a section with a border of one: its neighbours decide its faces.
const EDGE: usize = 18;

/// What a block of a placement is, against the world.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Not in the placement (or its layers), or as the schematic has it.
    None,
    /// Missing: drawn as a ghost of the state.
    Ghost(BlockState),
    WrongBlock,
    WrongState,
    Extra,
    /// A block this game doesn't know.
    Unknown,
}

/// How a block's ghost is drawn.
struct Look {
    solid: bool,
    fluid: bool,
    /// Its own model; without one (chests, signs, beds, fluids) its `boxes`.
    model: Option<ModelRef>,
    boxes: Vec<[f32; 6]>,
    rgb: u32,
}

/// A placement's palettes in the game's states, once per turn.
struct Resolved {
    turn_rev: u64,
    names: Vec<Vec<Named>>,
    states: Vec<Vec<Option<BlockState>>>,
}

struct Section {
    rev: u64,
    /// A hash of the world's blocks it was built from.
    sig: u64,
    /// Whether its ghosts are drawn with their models.
    detailed: bool,
    checking: bool,
    /// How many ghosts show, whichever way they are drawn.
    ghosts: usize,
    copies: Vec<(ModelRef, Vec<ModelInstance>)>,
    verify: Verify,
    /// Correct blocks by region and palette index, for the material list.
    correct: HashMap<(usize, u32), u32>,
}

#[derive(Default)]
pub struct Ghosts {
    /// None until read; then None inside when the table isn't as expected.
    ids: Option<Option<StateIds>>,
    solid: HashMap<BlockState, bool>,
    looks: HashMap<BlockState, Arc<Look>>,
    boxes: Option<[ModelRef; 2]>,
    resolved: HashMap<u64, Resolved>,
    sections: HashMap<Key, Section>,
    /// The sections in range, nearest first, and what they were worked out from.
    wanted: Vec<Key>,
    wanted_sig: u64,
    /// Some wanted section isn't built, or not the way it should be.
    stale: bool,
    cursor: Option<ChunkDeltaCursor>,
    checks: VecDeque<Key>,
    verify_dirty: bool,
    lines: Vec<WorldLine>,
}

/// A hash step (FxHash's): a section's every block goes through it.
fn mix(h: u64, v: u64) -> u64 {
    (h.rotate_left(5) ^ v).wrapping_mul(0x517c_c1b7_2722_0a95)
}

impl Ghosts {
    /// Another world, or none: nothing is drawn until the next update.
    pub fn clear(&mut self) {
        self.resolved.clear();
        self.sections.clear();
        self.wanted.clear();
        self.wanted_sig = 0;
        self.cursor = None;
        self.checks.clear();
        self.lines.clear();
        self.ids = None;
    }

    /// The game baked its models again: the old ones can't be drawn.
    pub fn models_changed(&mut self) {
        self.looks.clear();
        self.boxes = None;
        self.sections.clear();
        self.checks.clear();
        self.stale = true;
    }

    /// Once a frame: a few milliseconds of building and checking.
    pub fn update(&mut self, host: &dyn ClientHost, level: LevelRef, s: &mut State, here: &Here) {
        self.resolved.retain(|id, _| s.placements.iter().any(|p| p.id == *id));
        for p in &s.placements {
            if self.resolved.get(&p.id).is_some_and(|r| r.turn_rev == p.turn_rev) {
                continue;
            }
            let names = p.palettes();
            let state = |n: &Named| if n.is_air() { None } else { blocks::resolve(host, n) };
            let states = names.iter().map(|region| region.iter().map(state).collect()).collect();
            self.resolved.insert(p.id, Resolved { turn_rev: p.turn_rev, names, states });
        }
        self.choose(s, here);
        self.note_changes(host, level);
        let built = self.build_stale(host, level, s) | self.check(host, level, s);
        if built {
            self.share_detail();
        }
        if built || std::mem::take(&mut self.verify_dirty) {
            let mut verify: HashMap<u64, Verify> = HashMap::new();
            for ((id, _), section) in &self.sections {
                verify.entry(*id).or_default().add(&section.verify);
            }
            s.verify = verify;
        }
        self.draw_boxes(s, here);
    }

    /// The sections in range, nearest first: worked out again only when the
    /// player changes section or a placement or setting changes.
    fn choose(&mut self, s: &State, here: &Here) {
        let range = s.settings.range as i32;
        let centre = here.block().map(|v| v >> 4);
        let mut sig = centre.iter().fold(mix(range as u64, s.render_rev), |h, &v| mix(h, v as u64));
        sig = here.dimension.bytes().fold(sig, |h, b| mix(h, b.into()));
        for p in &s.placements {
            sig = mix(mix(mix(sig, p.id), p.rev), p.visible.into());
        }
        if sig == self.wanted_sig {
            return;
        }
        self.wanted_sig = sig;
        let (from, to) = s.settings.layers.range();
        let mut wanted: Vec<(i64, Key)> = Vec::new();
        for p in s.placements.iter().filter(|p| p.visible && p.dimension == here.dimension) {
            let (mut lo, mut hi) = p.bounds();
            (lo[1], hi[1]) = (lo[1].max(from), hi[1].min(to));
            if lo[1] > hi[1] {
                continue;
            }
            let span = |a: usize| (lo[a] >> 4).max(centre[a] - range)..=(hi[a] >> 4).min(centre[a] + range);
            for x in span(0) {
                for z in span(2) {
                    for y in span(1) {
                        let d = [x - centre[0], y - centre[1], z - centre[2]].map(|v| i64::from(v) * i64::from(v));
                        wanted.push((d.iter().sum(), (p.id, [x, y, z])));
                    }
                }
            }
        }
        wanted.sort_unstable_by_key(|w| w.0);
        wanted.truncate(SECTIONS);
        self.wanted = wanted.into_iter().map(|w| w.1).collect();
        let keep: HashSet<Key> = self.wanted.iter().copied().collect();
        self.sections.retain(|key, _| keep.contains(key));
        self.share_detail();
        self.stale = true;
        self.verify_dirty = true;
    }

    /// The nearest sections get their blocks' models, up to `MODEL_BLOCKS`.
    fn share_detail(&mut self) {
        let mut left = MODEL_BLOCKS;
        for key in &self.wanted {
            let Some(section) = self.sections.get_mut(key) else { continue };
            let detailed = section.ghosts <= left;
            left = if detailed { left - section.ghosts } else { 0 };
            if section.detailed != detailed {
                section.detailed = detailed;
                // Its blocks are as they were; only its copies are made anew.
                section.rev = 0;
                self.stale = true;
            }
        }
    }

    /// Built sections of the chunks that changed since the last frame are
    /// checked again.
    fn note_changes(&mut self, host: &dyn ClientHost, level: LevelRef) {
        let Some(deltas) = host.level_chunk_deltas(level, self.cursor) else { return };
        self.cursor = Some(deltas.cursor);
        if !deltas.full && deltas.changes.is_empty() {
            return;
        }
        let changed: HashSet<[i32; 2]> = deltas.changes.iter().map(|c| c.pos).collect();
        for key in &self.wanted {
            let (_, [x, _, z]) = *key;
            if !deltas.full && !changed.contains(&[x, z]) {
                continue;
            }
            if let Some(section) = self.sections.get_mut(key)
                && !section.checking
            {
                section.checking = true;
                self.checks.push_back(*key);
            }
        }
    }

    /// Sections new or changed, nearest first, within the frame's time.
    fn build_stale(&mut self, host: &dyn ClientHost, level: LevelRef, s: &State) -> bool {
        if !self.stale {
            return false;
        }
        let start = Instant::now();
        let mut built = false;
        let mut nearer = 0;
        for i in 0..self.wanted.len() {
            let key = self.wanted[i];
            let Some(p) = s.placement(key.0) else { continue };
            let rev = mix(p.rev, s.render_rev) | 1;
            let old = self.sections.get(&key);
            if let Some(section) = old.filter(|section| section.rev == rev) {
                nearer += section.ghosts;
                continue;
            }
            if start.elapsed() > BUILD_TIME {
                return built;
            }
            // How a new section will be drawn is a guess, until it is counted.
            let detailed = old.map_or(nearer < MODEL_BLOCKS, |section| section.detailed);
            if let Some(section) = self.build(host, level, p, &s.settings, key.1, rev, detailed, None) {
                nearer += section.ghosts;
                self.sections.insert(key, section);
            }
            built = true;
        }
        self.stale = false;
        built
    }

    fn check(&mut self, host: &dyn ClientHost, level: LevelRef, s: &State) -> bool {
        let start = Instant::now();
        let mut built = false;
        while start.elapsed() < CHECK_TIME {
            let Some(key) = self.checks.pop_front() else { break };
            let Some(section) = self.sections.get_mut(&key) else { continue };
            section.checking = false;
            let (rev, sig, detailed) = (section.rev, section.sig, section.detailed);
            let Some(p) = s.placement(key.0) else { continue };
            if let Some(section) = self.build(host, level, p, &s.settings, key.1, rev, detailed, Some(sig)) {
                self.sections.insert(key, section);
                built = true;
            }
        }
        built
    }

    fn solid(&mut self, host: &dyn ClientHost, state: BlockState) -> bool {
        *self.solid.entry(state).or_insert_with(|| host.block_states().is_solid_render(state) == Some(true))
    }

    fn look(&mut self, host: &dyn ClientHost, state: BlockState) -> Arc<Look> {
        if let Some(look) = self.looks.get(&state) {
            return look.clone();
        }
        let ids = self.ids.get_or_insert_with(|| StateIds::read(host));
        let look = Arc::new(look(host, ids.as_ref(), state));
        self.looks.insert(state, look.clone());
        look
    }

    fn box_models(&mut self, host: &dyn ClientHost) -> Option<[ModelRef; 2]> {
        if self.boxes.is_none() {
            let model = |id| host.render_assets().model(&Identifier::parse(id).ok()?).ok();
            self.boxes = Some([model(BOX)?, model(OVERLAY)?]);
        }
        self.boxes
    }

    /// Checks a placement's section against the world and makes its copies.
    /// None when the world's blocks hash to `unless`: nothing changed.
    #[allow(clippy::too_many_arguments)]
    fn build(
        &mut self,
        host: &dyn ClientHost,
        level: LevelRef,
        p: &Placement,
        settings: &Settings,
        at: Section3,
        rev: u64,
        detailed: bool,
        unless: Option<u64>,
    ) -> Option<Section> {
        let base = at.map(|v| v * 16);
        let cell = |x: usize, y: usize, z: usize| (y * EDGE + z) * EDGE + x;
        let air = host.block_state_id("minecraft:air")?;

        // The world's blocks around the part of the placement that is here.
        let (lo, hi) = p.bounds();
        let (from, to) = settings.layers.range();
        let first: [i32; 3] = std::array::from_fn(|i| (base[i] - 1).max(lo[i].saturating_sub(1)));
        let last: [i32; 3] = std::array::from_fn(|i| (base[i] + 16).min(hi[i].saturating_add(1)));
        let (y0, y1) = (first[1].max(from.saturating_sub(1)), last[1].min(to.saturating_add(1)));
        let (min_y, _) = level.height(host)?;
        let loaded: [[bool; 3]; 3] = std::array::from_fn(|z| {
            std::array::from_fn(|x| {
                level.is_loaded(host, [(at[0] + x as i32 - 1) * 16, min_y, (at[2] + z as i32 - 1) * 16])
            })
        });
        let is_loaded = |w: [i32; 3]| {
            loaded[((w[2] >> 4) - at[2] + 1) as usize][((w[0] >> 4) - at[0] + 1) as usize]
        };
        let mut world = vec![air; EDGE * EDGE * EDGE];
        let mut sig = u64::from(loaded[1][1]);
        let local = |w: [i32; 3]| {
            let [x, y, z]: [usize; 3] = std::array::from_fn(|i| (w[i] - base[i] + 1) as usize);
            cell(x, y, z)
        };
        for y in y0..=y1 {
            for z in first[2]..=last[2] {
                for x in first[0]..=last[0] {
                    let w = [x, y, z];
                    if is_loaded(w)
                        && let Some(state) = level.block_state(host, w)
                    {
                        world[local(w)] = state;
                        sig = mix(sig, self.number(host, state));
                    } else {
                        sig = mix(sig, u64::MAX);
                    }
                }
            }
        }
        if unless == Some(sig) {
            return None;
        }

        // What each block is, and the counts of the section's own.
        let facts = host.block_states();
        let resolved = self.resolved.get(&p.id)?;
        let mut kinds = vec![Kind::None; EDGE * EDGE * EDGE];
        let mut verify = Verify::default();
        let mut correct: HashMap<(usize, u32), u32> = HashMap::new();
        for y in y0..=y1 {
            if !settings.layers.shows(y) {
                continue;
            }
            for z in first[2]..=last[2] {
                for x in first[0]..=last[0] {
                    let w = [x, y, z];
                    let Some((region, index)) = p.at(w) else { continue };
                    let (loaded, there) = (is_loaded(w), world[local(w)]);
                    let empty = facts.is_air(there) == Some(true);
                    let kind = match resolved.states[region][index as usize] {
                        None if !resolved.names[region][index as usize].is_air() => Kind::Unknown,
                        None if loaded && !empty => Kind::Extra,
                        None => continue,
                        Some(want) if loaded && (there == want || blocks::same_but_derived(host, there, want)) => {
                            Kind::None
                        }
                        Some(want) if !loaded || empty => Kind::Ghost(want),
                        Some(want) if there.block() == want.block() => Kind::WrongState,
                        Some(_) => Kind::WrongBlock,
                    };
                    kinds[local(w)] = kind;
                    if (0..3).any(|i| w[i] >> 4 != at[i]) {
                        continue;
                    }
                    match kind {
                        Kind::None => {
                            verify.correct += 1;
                            *correct.entry((region, index)).or_default() += 1;
                        }
                        Kind::Ghost(_) => verify.missing += u32::from(loaded),
                        Kind::Unknown => verify.missing += 1,
                        Kind::WrongBlock => verify.wrong_block += 1,
                        Kind::WrongState => verify.wrong_state += 1,
                        Kind::Extra => verify.extra += 1,
                    }
                }
            }
        }

        // Then what is drawn of it.
        let alpha = settings.opacity.clamp(10, 100) * 255 / 100;
        let mut models: HashMap<ModelRef, Vec<ModelInstance>> = HashMap::new();
        let mut boxes = Vec::new();
        let mut merged: HashMap<usize, u32> = HashMap::new();
        let mut ghosts = 0;
        for i in 0..4096 {
            let [x, y, z] = [i & 15, i >> 8, i >> 4 & 15];
            let index = cell(x + 1, y + 1, z + 1);
            let Kind::Ghost(want) = kinds[index] else { continue };
            let look = self.look(host, want);
            let mut hidden = 0u8;
            for (side, d) in SIDES.iter().enumerate() {
                let n = cell(
                    (x as i32 + 1 + d[0]) as usize,
                    (y as i32 + 1 + d[1]) as usize,
                    (z as i32 + 1 + d[2]) as usize,
                );
                let covered = match kinds[n] {
                    Kind::Ghost(next) if look.fluid && next.block() == want.block() => true,
                    Kind::Ghost(next) => self.solid(host, next) || next == want,
                    _ => self.solid(host, world[n]),
                };
                hidden |= u8::from(covered) << side;
            }
            if (look.solid || look.fluid) && hidden == 0x3F {
                continue;
            }
            ghosts += 1;
            let origin = [x, y, z].map(|v| v as f32);
            match look.model {
                Some(model) if detailed => {
                    let at = std::array::from_fn(|i| f64::from(base[i]) + f64::from(origin[i]));
                    let copy = ModelInstance::at(at, u32::MAX).with_color(alpha << 24 | 0xFF_FFFF).with_hidden_faces(hidden);
                    models.entry(model).or_default().push(copy);
                }
                Some(_) if look.solid => {
                    merged.insert(i, alpha << 24 | look.rgb);
                }
                _ => {
                    // A box hides only the sides it fills.
                    let hidden = if look.solid || look.fluid { hidden } else { 0 };
                    for b in &look.boxes {
                        let mut lo: [f32; 3] = std::array::from_fn(|i| origin[i] + b[i]);
                        let mut hi: [f32; 3] = std::array::from_fn(|i| origin[i] + b[i + 3]);
                        if look.fluid && hidden & 2 != 0 {
                            hi[1] = origin[1] + 1.0;
                        }
                        for i in 0..3 {
                            // Never flat: a carpet's outline is, on some blocks.
                            if hi[i] - lo[i] < 0.01 {
                                lo[i] -= 0.005;
                                hi[i] += 0.005;
                            }
                        }
                        boxes.push(boxed(base, lo, hi, alpha << 24 | look.rgb, hidden));
                    }
                }
            }
        }
        let near = |p: [usize; 3], side: usize| {
            let d = SIDES[side];
            let n: [i32; 3] = std::array::from_fn(|i| p[i] as i32 + d[i]);
            (n, cell((n[0] + 1) as usize, (n[1] + 1) as usize, (n[2] + 1) as usize))
        };
        if !merged.is_empty() {
            let color = |p: [usize; 3], side: usize| {
                let color = *merged.get(&(p[1] << 8 | p[2] << 4 | p[0]))?;
                let (_, n) = near(p, side);
                let covered = match kinds[n] {
                    Kind::Ghost(next) => self.solid.get(&next) == Some(&true),
                    _ => self.solid.get(&world[n]) == Some(&true),
                };
                (!covered).then_some(color)
            };
            boxes.extend(mesh::merge(color).iter().map(|f| rectangle(base, f, 0.0)));
        }
        let overlay = |kind: Kind| match kind {
            Kind::WrongBlock if settings.show_wrong => Some(WRONG_BLOCK),
            Kind::WrongState if settings.show_wrong => Some(WRONG_STATE),
            Kind::Extra if settings.show_extra => Some(EXTRA),
            Kind::Unknown => Some(UNKNOWN),
            _ => None,
        };
        let overlays = mesh::merge(|p, side| {
            let kind = kinds[cell(p[0] + 1, p[1] + 1, p[2] + 1)];
            let color = overlay(kind)?;
            let (_, n) = near(p, side);
            (kinds[n] != kind).then_some(color)
        });
        let mut copies: Vec<(ModelRef, Vec<ModelInstance>)> = models.into_iter().collect();
        if let Some([shaded, plain]) = self.box_models(host) {
            copies.push((shaded, boxes));
            // A little off the blocks, so they show on their faces.
            copies.push((plain, overlays.iter().map(|f| rectangle(base, f, 0.004)).collect()));
        }
        copies.retain(|(_, c)| !c.is_empty());
        Some(Section { rev, sig, detailed, checking: false, ghosts, copies, verify, correct })
    }

    /// A number for a state within this session, to hash it by.
    fn number(&mut self, host: &dyn ClientHost, state: BlockState) -> u64 {
        let ids = self.ids.get_or_insert_with(|| StateIds::read(host));
        ids.as_ref().and_then(|ids| ids.of(state)).map_or_else(
            || {
                use std::hash::{Hash, Hasher};
                let mut h = std::collections::hash_map::DefaultHasher::new();
                state.hash(&mut h);
                h.finish()
            },
            |id| id.0.into(),
        )
    }

    /// The boxes drawn over everything: placement bounds and the area selection.
    fn draw_boxes(&mut self, s: &State, here: &Here) {
        self.lines.clear();
        for p in s.placements.iter().filter(|p| p.visible && p.dimension == here.dimension) {
            let (lo, hi) = p.bounds();
            let selected = Some(p.id) == s.selected;
            edges(&mut self.lines, lo, hi, if selected { 0xE060_B0FF } else { 0x90B0_B0B0 }, 2.0);
        }
        let sel = &s.selection;
        if sel.dimension == here.dimension {
            if let Some((lo, hi)) = sel.bounds() {
                edges(&mut self.lines, lo, hi, 0xF0FF_FFFF, 2.5);
            }
            for (corner, color) in sel.corners.iter().zip([0xF0FF_5050, 0xF050_80FF]) {
                if let Some(c) = *corner {
                    edges(&mut self.lines, c, c, color, 3.0);
                }
            }
        }
    }

    pub fn draw(&self, draw: &mut dyn WorldDrawContext) {
        let copies = self.wanted.iter().filter_map(|key| self.sections.get(key)).flat_map(|s| &s.copies);
        for (model, copies) in copies {
            // The view is full: what is left is farther away.
            if let Err(mod_api::InstanceError::CapacityExceeded) = draw.draw_model_instances(*model, copies) {
                break;
            }
        }
        // Twelve lines a box; past the view's room for them, boxes stay out.
        for edges in self.lines.chunks(12) {
            if draw.lines(edges).is_err() {
                break;
            }
        }
    }

    /// Correct blocks of a placement by region and palette index, and its
    /// palettes with their states.
    pub fn counted(&self, id: u64) -> Option<Counted<'_>> {
        let r = self.resolved.get(&id)?;
        let mut correct: HashMap<(usize, u32), u32> = HashMap::new();
        for (_, section) in self.sections.iter().filter(|((p, _), _)| *p == id) {
            for (k, v) in &section.correct {
                *correct.entry(*k).or_default() += v;
            }
        }
        Some(Counted { names: &r.names, states: &r.states, correct })
    }
}

pub struct Counted<'a> {
    pub names: &'a [Vec<Named>],
    pub states: &'a [Vec<Option<BlockState>>],
    pub correct: HashMap<(usize, u32), u32>,
}

fn look(host: &dyn ClientHost, ids: Option<&StateIds>, state: BlockState) -> Look {
    let blocks = host.block_states();
    let name = |block: BlockKey| blocks.name(block).unwrap_or_default().to_owned();
    let name = name(state.block());
    let fluid = match name.as_str() {
        "minecraft:water" | "minecraft:bubble_column" => Some(WATER),
        "minecraft:lava" => Some(LAVA),
        _ => None,
    };
    if let Some(rgb) = fluid {
        return Look { solid: false, fluid: true, model: None, boxes: vec![[0.0, 0.0, 0.0, 1.0, 0.875, 1.0]], rgb };
    }
    // Blocks drawn as entities, and the invisible ones, have an empty model.
    let empty = matches!(name.as_str(), "minecraft:barrier" | "minecraft:light" | "minecraft:structure_void")
        || blocks.has_block_entity(state) == Some(true)
            && matches!(host.block_sprites(&[state]).as_slice(), [Some(s)] if s.sides.iter().all(Vec::is_empty));
    let model = ids
        .filter(|_| !empty)
        .and_then(|ids| ids.of(state))
        .and_then(|id| host.render_assets().block_state_model(id).ok());
    let color = blocks.map_color(state).filter(|&c| c != 0);
    let rgb = color.and_then(|c| host.map_palette().get(usize::from(c)).copied()).unwrap_or(NO_COLOR) & 0xFF_FFFF;
    let mut boxes: Vec<[f32; 6]> =
        host.state_outline(state).unwrap_or_default().iter().map(|b| b.map(|v| v as f32)).collect();
    if boxes.is_empty() {
        boxes.push([0.0, 0.0, 0.0, 1.0, 1.0, 1.0]);
    }
    Look { solid: blocks.is_solid_render(state) == Some(true), fluid: false, model, boxes, rgb }
}

/// A coloured box from `lo` to `hi` in the section at `base`.
fn boxed(base: [i32; 3], lo: [f32; 3], hi: [f32; 3], color: u32, hidden: u8) -> ModelInstance {
    let s: [f32; 3] = std::array::from_fn(|i| hi[i] - lo[i]);
    #[rustfmt::skip]
    let transform = [
        s[0], 0.0, 0.0, lo[0],
        0.0, s[1], 0.0, lo[1],
        0.0, 0.0, s[2], lo[2],
    ];
    ModelInstance::new(base.map(f64::from), transform, u32::MAX, LightCoords::FULL_BRIGHT, Overlay::NONE)
        .with_color(color)
        .with_hidden_faces(hidden)
}

/// One merged face, `off` blocks out from the blocks it covers.
fn rectangle(base: [i32; 3], face: &mesh::Face, off: f32) -> ModelInstance {
    let mut lo = face.lo.map(f32::from);
    let mut hi = face.hi.map(f32::from);
    for (i, &n) in SIDES[face.side].iter().enumerate() {
        match n {
            1 => hi[i] += off,
            -1 => lo[i] -= off,
            _ => {}
        }
    }
    boxed(base, lo, hi, face.color, !(1 << face.side) & 0x3F)
}

/// The twelve edges of the box of blocks from `lo` to `hi`.
fn edges(out: &mut Vec<WorldLine>, lo: [i32; 3], hi: [i32; 3], color: u32, width: f32) {
    let ends = [lo.map(f64::from), hi.map(|v| f64::from(v) + 1.0)];
    for axis in 0..3 {
        let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
        for (a, b) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            let point = |end: usize| {
                let mut p = [0.0; 3];
                (p[axis], p[u], p[v]) = (ends[end][axis], ends[a][u], ends[b][v]);
                p
            };
            out.push(WorldLine::new(point(0), point(1), color, width, WorldDepth::ThroughWalls));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corner(m: &ModelInstance, p: [f32; 3]) -> [f64; 3] {
        std::array::from_fn(|i| {
            let row = &m.transform[i * 4..i * 4 + 4];
            m.origin[i] + f64::from(row[0] * p[0] + row[1] * p[1] + row[2] * p[2] + row[3])
        })
    }

    #[test]
    fn a_rectangle_covers_its_blocks_and_shows_one_side() {
        let face = mesh::Face { side: 1, lo: [2, 7, 3], hi: [6, 8, 4], color: 0x1234_5678 };
        let copy = rectangle([-16, 64, 32], &face, 0.5);
        assert_eq!(corner(&copy, [0.0; 3]), [-14.0, 71.0, 35.0]);
        assert_eq!(corner(&copy, [1.0; 3]), [-10.0, 72.5, 36.0]);
        assert_eq!(copy.hidden_faces, 0b11_1101);
        assert_eq!(copy.color, 0x1234_5678);
    }

    #[test]
    fn a_box_of_blocks_has_twelve_edges_around_it() {
        let mut out = Vec::new();
        edges(&mut out, [1, 2, 3], [1, 5, 3], u32::MAX, 1.0);
        assert_eq!(out.len(), 12);
        let length = |l: &WorldLine| (0..3).map(|i| (l.to[i] - l.from[i]).abs()).sum::<f64>();
        assert_eq!(out.iter().map(length).sum::<f64>(), 4.0 * (1.0 + 4.0 + 1.0));
        assert!(out.iter().all(|l| l.from[1] >= 2.0 && l.to[1] <= 6.0));
    }
}
