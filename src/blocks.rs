//! The engine's block states, tags and areas as the game's, and back.

use mod_api::{
    BlockKey, BlockMetadata, BlockState, BlockStateId, Host, HostBlockStates, HostFluidStates, LevelRef,
};
use schematics_engine::materials;
use schematics_engine::nbt::{Compound, Tag};
use schematics_engine::schematic::{BlockState as Named, Region};
use std::collections::{HashMap, HashSet};

/// The game's state for a schematic's: its block (or the name the block has
/// since been given) with each property the block takes; a value it can't
/// take keeps the default. None for a block the game doesn't know.
pub fn resolve(host: &dyn Host, state: &Named) -> Option<BlockState> {
    let find = |state: &Named| match state.to_nbt() {
        Tag::Compound(c) => host.block_state_from_nbt(&to_game(&c)),
        _ => None,
    };
    find(state).or_else(|| {
        let name = materials::renamed(&state.name)?;
        find(&Named { name: name.to_owned(), props: state.props.clone() })
    })
}

/// A game state by name and properties, as schematics keep it.
pub fn named(host: &dyn Host, state: BlockState) -> Named {
    host.block_state_string(state).map_or_else(Named::air, |text| Named::parse(&text))
}

pub fn to_game(c: &Compound) -> mod_api::Compound {
    c.iter().map(|(k, v)| (k.into(), tag_to_game(v))).collect()
}

fn tag_to_game(tag: &Tag) -> mod_api::Tag {
    use mod_api::Tag as G;
    match tag {
        Tag::Byte(v) => G::Byte(*v),
        Tag::Short(v) => G::Short(*v),
        Tag::Int(v) => G::Int(*v),
        Tag::Long(v) => G::Long(*v),
        Tag::Float(v) => G::Float(v.to_bits()),
        Tag::Double(v) => G::Double(v.to_bits()),
        Tag::ByteArray(v) => G::ByteArray(v.iter().map(|b| *b as u8).collect()),
        Tag::String(v) => G::String(v.as_str().into()),
        Tag::List(v) => G::List(v.iter().map(tag_to_game).collect()),
        Tag::Compound(c) => G::Compound(to_game(c)),
        Tag::IntArray(v) => G::IntArray(v.clone()),
        Tag::LongArray(v) => G::LongArray(v.clone()),
    }
}

/// A game tag as the engine's; what isn't valid Unicode is left out.
pub fn from_game(c: &mod_api::Compound) -> Compound {
    Compound(c.iter().filter_map(|(k, v)| Some((k.to_string().ok()?, tag_from_game(v)?))).collect())
}

fn tag_from_game(tag: &mod_api::Tag) -> Option<Tag> {
    use mod_api::Tag as G;
    Some(match tag {
        G::End => return None,
        G::Byte(v) => Tag::Byte(*v),
        G::Short(v) => Tag::Short(*v),
        G::Int(v) => Tag::Int(*v),
        G::Long(v) => Tag::Long(*v),
        G::Float(v) => Tag::Float(f32::from_bits(*v)),
        G::Double(v) => Tag::Double(f64::from_bits(*v)),
        G::ByteArray(v) => Tag::ByteArray(v.iter().map(|b| *b as i8).collect()),
        G::String(v) => Tag::String(v.to_string().ok()?),
        G::List(v) => Tag::List(v.iter().filter_map(tag_from_game).collect()),
        G::Compound(c) => Tag::Compound(from_game(c)),
        G::IntArray(v) => Tag::IntArray(v.clone()),
        G::LongArray(v) => Tag::LongArray(v.clone()),
    })
}

/// The number of each block's first state in the game's state table, which
/// names the models to draw. The API gives states as a block and a place
/// among its states, and the table holds the blocks in registry order.
pub struct StateIds(HashMap<BlockKey, u32>);

impl StateIds {
    /// None when the table isn't laid out so: its length, and the numbers the
    /// game gives water and lava, are checked against it.
    pub fn read(host: &dyn Host) -> Option<Self> {
        let blocks = host.block_states();
        let mut first = HashMap::new();
        let mut next = 0;
        for block in host.block_keys() {
            first.insert(block, next);
            next += blocks.states_of(block)?.len();
        }
        let ids = Self(first);
        let fits = |name: &str| {
            let state = host.block_state_id(name)?;
            let known = host.fluid_states().legacy_block(host.state_fluid_state(state)?)?;
            Some(ids.of(state)? == known)
        };
        let laid_out = next == host.block_state_registry_size()
            && fits("minecraft:water") == Some(true)
            && fits("minecraft:lava") == Some(true);
        laid_out.then_some(ids)
    }

    pub fn of(&self, state: BlockState) -> Option<BlockStateId> {
        Some(BlockStateId(self.0.get(&state.block())? + u32::from(state.ordinal())))
    }
}

/// Whether two states are of one block and differ only in properties the
/// world works out by itself (a leaf's distance, a wire's power).
pub fn same_but_derived(host: &dyn Host, a: BlockState, b: BlockState) -> bool {
    if a.block() != b.block() {
        return false;
    }
    let blocks = host.block_states();
    let Ok(name) = blocks.name(a.block()) else { return false };
    let mut same = true;
    let read = a.visit_properties(&blocks, |key, value| {
        if !schematics_engine::state::derived_property(name, key) {
            same &= b.property(&blocks, key) == Ok(Some(value));
        }
    });
    read.is_ok() && same
}

/// The blocks from `lo` to `hi` with their block entities, and how many
/// chunks of the area aren't loaded (left as air).
pub fn read_area(host: &dyn Host, level: LevelRef, name: &str, lo: [i32; 3], hi: [i32; 3]) -> (Region, usize) {
    let size = [hi[0] - lo[0] + 1, hi[1] - lo[1] + 1, hi[2] - lo[2] + 1];
    let mut region = Region::new(name, [0; 3], size);
    let blocks = host.block_states();
    let mut palette: HashMap<BlockState, (u32, bool)> = HashMap::new();
    let mut unloaded = HashSet::new();
    let bottom = level.height(host).map_or(lo[1], |(min, _)| min);
    for cx in lo[0] >> 4..=hi[0] >> 4 {
        for cz in lo[2] >> 4..=hi[2] >> 4 {
            if !level.is_loaded(host, [cx * 16, bottom, cz * 16]) {
                unloaded.insert([cx, cz]);
            }
        }
    }
    for y in 0..size[1] {
        for z in 0..size[2] {
            for x in 0..size[0] {
                let at = [lo[0] + x, lo[1] + y, lo[2] + z];
                if !unloaded.is_empty() && unloaded.contains(&[at[0] >> 4, at[2] >> 4]) {
                    continue;
                }
                let Some(state) = level.block_state(host, at) else { continue };
                let (index, has_entity) = *palette.entry(state).or_insert_with(|| {
                    if blocks.is_air(state) == Some(true) {
                        (0, false)
                    } else {
                        (region.intern(named(host, state)), blocks.has_block_entity(state) == Some(true))
                    }
                });
                if let Some(i) = region.index(x, y, z) {
                    region.blocks[i] = index;
                }
                if !has_entity {
                    continue;
                }
                let data = host.block_entity(level, at).and_then(|entity| entity.data(host));
                if let (Some(data), Some(id)) = (data, blocks.block_entity_type(state)) {
                    let mut tag = from_game(&data);
                    tag.0.insert(0, ("id".into(), Tag::String(id)));
                    region.block_entities.insert([x, y, z], tag);
                }
            }
        }
    }
    (region, unloaded.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_go_to_the_game_and_back() {
        let tag = Compound(vec![
            ("bytes".into(), Tag::ByteArray(vec![-128, 0, 127])),
            ("double".into(), Tag::Double(-0.25)),
            ("float".into(), Tag::Float(1.5)),
            ("ints".into(), Tag::IntArray(vec![i32::MIN, 7])),
            ("list".into(), Tag::List(vec![Tag::Compound(Compound(vec![("text".into(), Tag::String("héllo ✓".into()))]))])),
            ("long".into(), Tag::Long(i64::MAX)),
        ]);
        assert_eq!(from_game(&to_game(&tag)), tag);
    }
}
