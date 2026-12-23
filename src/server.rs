//! The single player world's own server: pasting and saving, on its thread.
//! The window's side hands it a job and reads back progress and messages.

use crate::blocks;
use mod_api::{BlockEdit, BlockRun, BlockState, LevelRef, ServerHost};
use schematics_engine::formats::{self, SaveFormat};
use schematics_engine::nbt::Compound;
use schematics_engine::schematic::{Format, Region, Schematic};
use schematics_engine::state::PastePlan;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Blocks pasted per tick at most, how many go in one edit, and the time the
/// edits of a tick may take.
const TICK_BLOCKS: usize = 16384;
const EDIT_BLOCKS: usize = 4096;
const TICK_TIME: Duration = Duration::from_millis(25);

pub struct Paste {
    dimension: String,
    plan: PastePlan,
    /// `/summon` commands for the schematic's entities.
    summons: Vec<String>,
    /// The plan's palette as the edit's: None for blocks the game doesn't know.
    palette: Option<Vec<Option<u32>>>,
    edit: BlockEdit,
    at: usize,
    unknown: usize,
    unloaded: usize,
}

pub struct Save {
    pub dimension: String,
    pub lo: [i32; 3],
    pub hi: [i32; 3],
    pub name: String,
    pub format: SaveFormat,
    pub dir: PathBuf,
    pub author: String,
}

pub enum Job {
    Paste(Box<Paste>),
    Save(Save),
}

impl Job {
    fn dimension(&self) -> &str {
        match self {
            Job::Paste(p) => &p.dimension,
            Job::Save(s) => &s.dimension,
        }
    }
}

#[derive(Default)]
struct Inner {
    job: Option<Job>,
    /// A job is waiting, running, or its file is being written.
    busy: bool,
    /// Bumped to drop whatever is under way.
    generation: u64,
    progress: Option<(usize, usize)>,
    outbox: Vec<(String, bool)>,
}

/// What the window's side and the server's share.
#[derive(Clone, Default)]
pub struct Shared(Arc<Mutex<Inner>>);

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn busy(&self) -> bool {
        self.lock().busy
    }
    pub fn start(&self, job: Job) {
        let mut inner = self.lock();
        inner.busy = true;
        if let Job::Paste(p) = &job {
            inner.progress = Some((0, p.plan.blocks.len()));
        }
        inner.job = Some(job);
    }
    /// Stops a paste; what is placed stays. A file being saved is finished.
    pub fn cancel_paste(&self) -> bool {
        let mut inner = self.lock();
        let pasting = inner.progress.is_some();
        if pasting {
            stop(&mut inner);
        }
        pasting
    }
    /// The world is left: nothing of it goes on in the next.
    pub fn reset(&self) {
        let mut inner = self.lock();
        stop(&mut inner);
        inner.outbox.clear();
    }
    pub fn progress(&self) -> Option<(usize, usize)> {
        self.lock().progress
    }
    /// Messages since the last call, each with whether it is an error.
    pub fn take_messages(&self) -> Vec<(String, bool)> {
        std::mem::take(&mut self.lock().outbox)
    }

    /// Writes an area the window's side read.
    pub fn write(&self, save: Save, region: Region, unloaded: usize, data_version: i32) {
        let generation = {
            let mut inner = self.lock();
            inner.busy = true;
            inner.generation
        };
        self.write_file(generation, save, region, unloaded, data_version);
    }

    /// Writes into the schematics folder on a thread of its own: a large area
    /// takes seconds to compress.
    fn write_file(&self, generation: u64, save: Save, region: Region, unloaded: usize, data_version: i32) {
        let shared = self.clone();
        std::thread::spawn(move || shared.finish(generation, write(save, region, unloaded, data_version)));
    }

    /// Ends the job begun in `generation`, unless it was dropped meanwhile.
    fn finish(&self, generation: u64, message: (String, bool)) {
        let mut inner = self.lock();
        if inner.generation == generation {
            stop(&mut inner);
            inner.outbox.push(message);
        }
    }

    /// After a level's tick: its part of the job.
    pub fn tick(&self, host: &mut dyn ServerHost, level: LevelRef) {
        let (job, generation) = {
            let mut inner = self.lock();
            let here = match &inner.job {
                Some(job) => level.dimension().id(host).is_some_and(|id| id == job.dimension()),
                None => false,
            };
            if !here {
                return;
            }
            (inner.job.take(), inner.generation)
        };
        match job {
            Some(Job::Save(save)) => {
                let (region, unloaded) = blocks::read_area(host, level, &save.name, save.lo, save.hi);
                self.write_file(generation, save, region, unloaded, host.server_data_version());
            }
            Some(Job::Paste(mut paste)) => match paste.step(host, level) {
                Some(message) => self.finish(generation, message),
                None => {
                    let mut inner = self.lock();
                    if inner.generation == generation {
                        inner.progress = Some((paste.at, paste.plan.blocks.len()));
                        inner.job = Some(Job::Paste(paste));
                    }
                }
            },
            None => {}
        }
    }
}

fn stop(inner: &mut Inner) {
    inner.generation += 1;
    inner.job = None;
    inner.busy = false;
    inner.progress = None;
}

impl Paste {
    pub fn new(dimension: String, plan: PastePlan, summons: Vec<String>) -> Self {
        Self {
            dimension,
            plan,
            summons,
            palette: None,
            edit: BlockEdit::default(),
            at: 0,
            unknown: 0,
            unloaded: 0,
        }
    }

    /// Places blocks for a tick; once all are, their block entities and the
    /// entities, and answers what to say.
    fn step(&mut self, host: &mut dyn ServerHost, level: LevelRef) -> Option<(String, bool)> {
        let start = Instant::now();
        let edit = &mut self.edit;
        let palette = self.palette.get_or_insert_with(|| {
            let states: Vec<Option<BlockState>> = self.plan.palette.iter().map(|s| blocks::resolve(host, s)).collect();
            states
                .into_iter()
                .map(|state| {
                    edit.palette.push(state?);
                    Some(edit.palette.len() as u32 - 1)
                })
                .collect()
        });
        let total = self.plan.blocks.len();
        let stop = (self.at + TICK_BLOCKS).min(total);
        let mut chunk = None;
        while self.at < stop {
            let end = (self.at + EDIT_BLOCKS).min(stop);
            edit.runs.clear();
            for &(pos, i) in &self.plan.blocks[self.at..end] {
                let Some(block) = palette[i as usize] else {
                    self.unknown += 1;
                    continue;
                };
                let key = [pos[0] >> 4, pos[2] >> 4];
                let loaded = match chunk {
                    Some((k, loaded)) if k == key => loaded,
                    _ => level.is_loaded(host, pos),
                };
                chunk = Some((key, loaded));
                if !loaded {
                    self.unloaded += 1;
                }
                edit.runs.push(BlockRun { x: pos[0], z: pos[2], y: pos[1], height: 1, surface: None, block, only: None });
            }
            if let Err(e) = host.edit_blocks(&self.dimension, edit) {
                return Some((format!("The paste stopped: {e}"), true));
            }
            self.at = end;
            if start.elapsed() > TICK_TIME {
                break;
            }
        }
        if self.at < total {
            return None;
        }
        for (pos, tag) in &self.plan.block_entities {
            if let Some(entity) = host.block_entity(level, *pos) {
                // A tag the block entity can't load leaves it as it was placed.
                let _ = entity.replace_data(host, blocks::to_game(tag));
            }
        }
        let summoned = self.summons.iter().filter(|line| host.commands().run_command(line)).count();
        let mut text = format!("Pasted {} blocks", total - self.unknown - self.unloaded);
        if summoned > 0 {
            text.push_str(&format!(" and {summoned} entities"));
        }
        for (count, why) in [
            (self.unknown, "blocks this game doesn't have"),
            (self.unloaded, "blocks outside the loaded world"),
            (self.summons.len() - summoned, "entities that couldn't be summoned"),
        ] {
            if count > 0 {
                text.push_str(&format!("; left out {count} {why}"));
            }
        }
        Some((text, false))
    }
}

/// Writes an area's file, and answers what to say.
fn write(save: Save, region: Region, unloaded: usize, data_version: i32) -> (String, bool) {
    let mut schematic = Schematic::new(&save.name, Format::Litematic, vec![region]);
    schematic.author = save.author;
    let blocks = schematic.block_count();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    match formats::save(&save.dir, &save.name, &schematic, save.format, data_version, now) {
        Ok(path) => {
            let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            let missing = match unloaded {
                0 => String::new(),
                n => format!("; {n} chunks of the area weren't loaded and are air in it"),
            };
            (format!("Saved {blocks} blocks as {file}{missing}"), false)
        }
        Err(e) => (format!("Couldn't save: {e}"), true),
    }
}

/// The lines that summon a plan's entities, in their dimension.
pub fn summons(dimension: &str, entities: &[([f64; 3], Compound)]) -> Vec<String> {
    use schematics_engine::{nbt::Tag, snbt};
    entities
        .iter()
        .filter_map(|(pos, tag)| {
            let mut tag = tag.clone();
            let id = tag.remove("id")?.as_str()?.to_owned();
            let [x, y, z] = pos;
            Some(format!(
                "execute in {dimension} run summon {id} {x:.3} {y:.3} {z:.3} {}",
                snbt::to_snbt(&Tag::Compound(tag))
            ))
        })
        .collect()
}
