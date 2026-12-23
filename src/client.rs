//! The window's side: the placements of the world being played, what the menu,
//! the keys and the commands ask for, and the material list.

use crate::blocks;
use crate::ghosts::Ghosts;
use crate::server::{self, Job, Paste, Save, Shared};
use crate::{ID, setting};
use mod_api::{ClientHost, Corner, Corners, DrawContext, Flow, Hand, Identifier, ItemKey, LevelRef, Text};
use schematics_engine::formats::SaveFormat;
use schematics_engine::nbt::Tag;
use schematics_engine::state::{self as st, Effect, Here, MaterialRow, Settings, State};
use schematics_engine::{materials, snbt, ui};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The tool: corners of the area selection, and Ctrl + wheel to nudge.
const TOOL: &str = "minecraft:stick";
/// Commands sent per client tick when pasting on a server.
const COMMANDS_PER_TICK: usize = 16;
/// The most blocks saved at once.
const SAVE_MAX: u64 = 16 * 1024 * 1024;
/// How often the open material list is counted again.
const COUNT_EVERY: Duration = Duration::from_millis(750);

/// Pasting on a server: commands, a few each tick.
struct Commands {
    lines: Vec<String>,
    at: usize,
    dimension: String,
}

pub struct Client {
    s: State,
    data_dir: PathBuf,
    ghosts: Ghosts,
    server: Shared,
    commands: Option<Commands>,
    /// How often each region's palette entries are used, by placement.
    used: HashMap<u64, Vec<Vec<u32>>>,
    counted: Option<Instant>,
    items: HashMap<String, Option<ItemKey>>,
    pending: Vec<Effect>,
    /// Where the HUD's box goes, below what other mods put in its corner.
    hud_at: [f32; 2],
}

impl Client {
    pub fn new(host: &dyn ClientHost, server: Shared) -> Self {
        let game = host.instance_dir();
        let mut client = Self {
            s: State::new(game.join("schematics")),
            data_dir: game.join("horizon-mods/.horizon-mod-data").join(ID),
            ghosts: Ghosts::default(),
            server,
            commands: None,
            used: HashMap::new(),
            counted: None,
            items: HashMap::new(),
            pending: Vec::new(),
            hud_at: [2.0, 2.0],
        };
        // Version 1 kept every setting in this file; the layers still are.
        if let Ok(text) = std::fs::read_to_string(client.data_dir.join("settings.txt")) {
            client.s.settings = Settings::from_text(&text);
            for (key, value) in setting::values(&client.s.settings) {
                if host.setting(ID, key).is_none() {
                    host.set_setting(ID, key, &value);
                }
            }
        }
        setting::read(host, &mut client.s.settings);
        let _ = std::fs::create_dir_all(&client.s.root);
        client
    }

    /// Changed in Options > Mods.
    pub fn settings_changed(&mut self, host: &dyn ClientHost) {
        setting::read(host, &mut self.s.settings);
        self.s.render_rev += 1;
        self.keep_settings();
    }

    fn keep_settings(&self) {
        let _ = std::fs::create_dir_all(&self.data_dir);
        let _ = std::fs::write(self.data_dir.join("settings.txt"), self.s.settings.to_text());
    }

    pub fn models_changed(&mut self) {
        self.ghosts.models_changed();
    }

    /// Once a frame, before it is drawn.
    pub fn frame(&mut self, host: &mut dyn ClientHost) {
        let place = place(host);
        let world = world_key(host);
        if world != self.s.world {
            let file = world.as_ref().map(|k| self.data_dir.join("placements").join(format!("{}.txt", file_name(k))));
            self.s.switch_world(world, file);
            self.ghosts.clear();
            self.used.clear();
            self.commands = None;
            self.server.reset();
        }
        self.s.poll_loads();
        for (text, error) in self.server.take_messages() {
            if error {
                self.s.fail(text);
            } else {
                self.s.say(text);
            }
            self.s.list_dir();
        }
        self.s.paste_progress = match &self.commands {
            Some(c) => Some((c.at, c.lines.len())),
            None => self.server.progress(),
        };
        for effect in std::mem::take(&mut self.pending) {
            self.run(host, effect, place.as_ref());
        }
        if place.is_some() {
            for message in self.s.take_messages() {
                let _ = host.chat_line(Text::literal(format!("[Schematics] {}", message.text)));
            }
        }
        let Some((level, here)) = place else { return };
        self.ghosts.update(host, level, &mut self.s, &here);
        let listing = host.mod_screen() == Some(ID) && self.s.ui.tab == ui::Tab::Materials;
        if listing && self.counted.is_none_or(|at| at.elapsed() > COUNT_EVERY) {
            self.counted = Some(Instant::now());
            self.count_materials(host);
        }
    }

    pub fn draw_world(&self, draw: &mut dyn mod_api::WorldDrawContext) {
        self.ghosts.draw(draw);
    }

    fn run(&mut self, host: &mut dyn ClientHost, effect: Effect, place: Option<&(LevelRef, Here)>) {
        match effect {
            Effect::Open => self.open(host),
            Effect::Close => host.mod_screen_close(ID),
            Effect::SaveSettings => {
                for (key, value) in setting::values(&self.s.settings) {
                    host.set_setting(ID, key, &value);
                }
                self.keep_settings();
            }
            Effect::CancelPaste => {
                if self.commands.take().is_some() | self.server.cancel_paste() {
                    self.s.say("Paste stopped");
                } else {
                    self.s.fail("Nothing is being pasted");
                }
            }
            Effect::Paste(id) => self.paste(host, id, place),
            Effect::Save { name, format } => self.save(host, name, format, place),
        }
    }

    fn open(&mut self, host: &mut dyn ClientHost) {
        if host.mod_screen_open(ID) && (self.s.ui.tab == ui::Tab::Load || !self.s.ui.listed) {
            self.s.list_dir();
        }
    }

    fn paste(&mut self, host: &dyn ClientHost, id: u64, place: Option<&(LevelRef, Here)>) {
        let Some(p) = self.s.placement(id) else { return };
        if self.server.busy() || self.commands.is_some() {
            self.s.fail("A paste or a save is still running (/schematics cancel stops a paste)");
            return;
        }
        let (Some(server), Some((_, here))) = (host.client_session().client_server(), place) else {
            self.s.fail("Join a world to paste");
            return;
        };
        let (name, dimension) = (p.name.clone(), p.dimension.clone());
        let settings = &self.s.settings;
        let plan = st::paste_plan(p, &settings.layers, settings.paste_air, settings.paste_entities);
        let total = plan.blocks.len();
        let summons = server::summons(&dimension, &plan.entities);
        if server.integrated_local {
            self.server.start(Job::Paste(Box::new(Paste::new(dimension, plan, summons))));
            self.s.say(format!("Pasting {total} blocks of {name}"));
            return;
        }
        if here.dimension != dimension {
            self.s.fail(format!("Go to {dimension} to paste {name}: commands place blocks where you are"));
            return;
        }
        let mut tags: HashMap<[i32; 3], _> = plan.block_entities.into_iter().collect();
        let mut lines: Vec<String> = plan
            .blocks
            .iter()
            .map(|(pos, i)| {
                let tag = tags.remove(pos).map(|mut tag| {
                    tag.remove("id");
                    snbt::to_snbt(&Tag::Compound(tag))
                });
                let [x, y, z] = pos;
                format!("setblock {x} {y} {z} {}{}", plan.palette[*i as usize], tag.unwrap_or_default())
            })
            .collect();
        lines.extend(summons);
        self.commands = Some(Commands { lines, at: 0, dimension });
        self.s.say(format!("Pasting {total} blocks of {name} with commands (you need to be allowed to use /setblock)"));
    }

    fn save(&mut self, host: &dyn ClientHost, name: String, format: SaveFormat, place: Option<&(LevelRef, Here)>) {
        let Some((lo, hi)) = self.s.selection.bounds() else { return };
        let volume: u64 = (0..3).map(|a| (hi[a] - lo[a] + 1) as u64).product();
        if volume > SAVE_MAX {
            self.s.fail(format!("The area is too large to save ({volume} blocks, at most {SAVE_MAX})"));
            return;
        }
        if self.server.busy() {
            self.s.fail("A paste or a save is still running");
            return;
        }
        let (Some(server), Some((level, here))) = (host.client_session().client_server(), place) else {
            self.s.fail("Join a world to save");
            return;
        };
        let author = host.local_player().and_then(|p| p.name(host)).unwrap_or_default();
        let dimension = self.s.selection.dimension.clone();
        if !server.integrated_local && here.dimension != dimension {
            self.s.fail(format!("Go to {dimension} to save the area"));
            return;
        }
        let save = Save { dimension, lo, hi, name, format, dir: self.s.root.clone(), author };
        self.s.say("Saving...");
        if server.integrated_local {
            self.server.start(Job::Save(save));
        } else {
            // On a server: what this client was sent of the area.
            let (region, unloaded) = blocks::read_area(host, *level, &save.name, lo, hi);
            self.server.write(save, region, unloaded, host.server_data_version());
        }
    }

    /// The commands of a paste on a server for this tick, to be sent once the
    /// client is no longer borrowed.
    pub fn commands_for_tick(&mut self, host: &dyn ClientHost) -> Vec<String> {
        let Some(c) = &mut self.commands else { return Vec::new() };
        if place(host).is_none_or(|(_, here)| here.dimension != c.dimension) {
            let (at, total) = (c.at, c.lines.len());
            self.commands = None;
            self.s.fail(format!("Paste stopped after {at} of {total} commands: you left the dimension"));
            return Vec::new();
        }
        let end = (c.at + COMMANDS_PER_TICK).min(c.lines.len());
        let batch = c.lines[c.at..end].iter().map(|line| format!("/{line}")).collect();
        c.at = end;
        if end == c.lines.len() {
            self.commands = None;
            self.s.say(format!("Sent all {end} paste commands"));
        }
        batch
    }

    pub fn commands_refused(&mut self, error: &str) {
        self.commands = None;
        self.s.fail(format!("Paste stopped: {error}"));
    }

    // Keys, the tool and commands.

    pub fn keys(&mut self, host: &mut dyn ClientHost) {
        let mut open = false;
        while host.consume_click(ID, "menu") {
            open = true;
        }
        if open {
            self.open(host);
        }
        for (key, by) in [("layer_up", 1), ("layer_down", -1)] {
            while host.consume_click(ID, key) {
                let here = here(host);
                self.pending.extend(self.s.step_layer(by, here.as_ref()));
            }
        }
    }

    /// The tool's clicks while playing: the selection's corners.
    pub fn mouse(&mut self, host: &dyn ClientHost, button: i32, pressed: bool) -> Flow {
        if !pressed || !(0..2).contains(&button) || !holds_tool(host) {
            return Flow::Continue;
        }
        let (Some((_, hit)), Some(here)) = (host.view_hit(), here(host)) else { return Flow::Continue };
        self.s.set_corner(button as usize, [hit.block_x, hit.block_y, hit.block_z], &here.dimension);
        Flow::Cancel
    }

    /// Ctrl and the wheel with the tool: nudges the selected placement.
    pub fn wheel(&mut self, host: &dyn ClientHost, steps: i32, control: bool) -> Flow {
        if !control || steps == 0 || self.s.selected().is_none() || !holds_tool(host) {
            return Flow::Continue;
        }
        let Some(here) = here(host) else { return Flow::Continue };
        self.s.nudge(&here, steps > 0);
        Flow::Cancel
    }

    pub fn command(&mut self, host: &dyn ClientHost, line: &str) -> Flow {
        let (name, args) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
        if name != "schematics" && name != "sch" {
            return Flow::Continue;
        }
        let here = here(host);
        self.pending.extend(self.s.command(args, here.as_ref()));
        Flow::Cancel
    }

    // The menu and the HUD.

    pub fn draw_menu(&mut self, host: &dyn ClientHost, draw: &mut dyn DrawContext, mouse: [f32; 2]) {
        let here = here(host);
        let (draws, _) = ui::screen(&self.s, draw.size(), mouse, here.as_ref(), &|t| draw.text_width(t));
        self.paint(host, draw, draws);
    }

    fn paint(&mut self, host: &dyn ClientHost, draw: &mut dyn DrawContext, draws: Vec<ui::Draw>) {
        for d in draws {
            match d {
                ui::Draw::Fill(rect, argb) => draw.fill(rect, argb),
                ui::Draw::Text(text, at, rgb, shadow) => draw.text(&text, at, 0xFF00_0000 | rgb, shadow),
                ui::Draw::Item(id, at, size) => {
                    let find = |id: &String| host.item_key(&Identifier::parse(id).ok()?);
                    let key = *self.items.entry(id).or_insert_with_key(find);
                    if let Some(key) = key {
                        draw.item(key, at, size);
                    }
                }
            }
        }
    }

    pub fn click(&mut self, host: &dyn ClientHost, size: [f32; 2], mouse: [f32; 2]) {
        let here = here(host);
        let width = |t: &str| host.text_width(&Text::literal(t)).map_or(0.0, |w| w as f32);
        let (_, widgets) = ui::screen(&self.s, size, mouse, here.as_ref(), &width);
        match ui::hit(&widgets, mouse) {
            Some(action) => self.pending.extend(ui::act(&mut self.s, action, here.as_ref())),
            None => self.s.ui.name_focus = false,
        }
    }

    pub fn scroll(&mut self, by: f64) {
        ui::scroll(&mut self.s, by);
    }

    pub fn menu_key(&mut self, host: &dyn ClientHost, key: &str) -> Flow {
        let (taken, effects) = ui::key(&mut self.s, key);
        self.pending.extend(effects);
        if !taken && host.mod_key(ID, "menu").is_some_and(|(menu, _)| menu == key) {
            self.pending.push(Effect::Close);
            return Flow::Cancel;
        }
        if taken { Flow::Cancel } else { Flow::Continue }
    }

    pub fn typed(&mut self, c: char) -> Flow {
        if !self.s.ui.name_focus {
            return Flow::Continue;
        }
        ui::typed(&mut self.s, c);
        Flow::Cancel
    }

    /// The HUD's lines, unless the menu or the debug screen has its place.
    fn hud_lines(&self, host: &dyn ClientHost) -> Vec<(String, u32)> {
        if self.s.world.is_none() || host.mod_screen() == Some(ID) || !host.native_corner_shown(Corner::TopLeft) {
            return Vec::new();
        }
        ui::hud(&self.s)
    }

    pub fn draw_hud(&mut self, host: &dyn ClientHost, draw: &mut dyn DrawContext) {
        let lines = self.hud_lines(host);
        let draws = ui::hud_draws(&lines, self.hud_at, &|t| draw.text_width(t));
        self.paint(host, draw, draws);
    }

    /// Takes the HUD's place among the boxes mods stack in the corner, for the
    /// next frame's layer.
    pub fn place_hud(&mut self, host: &dyn ClientHost, draw: &dyn DrawContext, corners: &mut Corners) {
        let lines = self.hud_lines(host);
        if !lines.is_empty() {
            let [w, h] = ui::hud_size(&lines, &|t| draw.text_width(t));
            self.hud_at = corners.place(Corner::TopLeft, w, h).into();
        }
    }

    fn count_materials(&mut self, host: &dyn ClientHost) {
        let Some(p) = self.s.selected() else {
            self.s.materials.clear();
            return;
        };
        let id = p.id;
        let used = self.used.entry(id).or_insert_with(|| {
            let count = |r: &schematics_engine::schematic::Region| {
                let mut n = vec![0u32; r.palette.len()];
                for &b in &r.blocks {
                    n[b as usize] += 1;
                }
                n
            };
            p.schematic.regions.iter().map(count).collect()
        });
        let Some(counted) = self.ghosts.counted(id) else { return };
        let mut rows: HashMap<String, (u32, u32)> = HashMap::new();
        for (region, counts) in used.iter().enumerate() {
            for (index, &n) in counts.iter().enumerate() {
                let state = &counted.names[region][index];
                let per = materials::item_count(state);
                if n == 0 || per == 0 {
                    continue;
                }
                let own = || {
                    let item = host.block_item(counted.states[region][index]?.block())?.id(host);
                    (!item.is_empty() && item != "minecraft:air").then_some(item)
                };
                let item = materials::item_override(state).map(str::to_owned).or_else(own);
                let correct = counted.correct.get(&(region, index as u32)).copied().unwrap_or(0);
                let row = rows.entry(item.unwrap_or_else(|| state.name.clone())).or_default();
                row.0 += n * per;
                row.1 += correct.min(n) * per;
            }
        }
        let mut have: HashMap<String, u32> = HashMap::new();
        for stack in host.local_player().and_then(|p| p.inventory(host)).unwrap_or_default() {
            *have.entry(stack.item().id(host)).or_default() += stack.count();
        }
        let mut list: Vec<MaterialRow> = rows
            .into_iter()
            .map(|(item, (needed, done))| MaterialRow {
                have: have.get(&item).copied().unwrap_or(0),
                missing: needed - done,
                needed,
                item,
            })
            .collect();
        list.sort_by(|a, b| b.missing.cmp(&a.missing).then(b.needed.cmp(&a.needed)).then(a.item.cmp(&b.item)));
        self.s.materials = list;
        self.s.materials_for = Some(id);
    }
}

/// The level shown and where the player is in it.
fn place(host: &dyn ClientHost) -> Option<(LevelRef, Here)> {
    let level = host.client_session().client_level()?;
    let player = host.local_player()?.entity();
    let [yaw, pitch] = player.rotation(host)?;
    Some((level, Here { pos: player.position(host)?, yaw, pitch, dimension: level.dimension().id(host)? }))
}

fn here(host: &dyn ClientHost) -> Option<Here> {
    place(host).map(|(_, here)| here)
}

fn holds_tool(host: &dyn ClientHost) -> bool {
    host.playing() && host.local_held_stack(Hand::Main).is_some_and(|stack| stack.item().id(host) == TOOL)
}

/// The world or server the placements belong to: a world by its folder, a
/// server by its address.
fn world_key(host: &dyn ClientHost) -> Option<String> {
    let server = host.client_session().client_server()?;
    Some(match (server.save_folder, server.address) {
        (Some(folder), _) => format!("world-{folder}"),
        (None, Some(address)) => format!("server-{}", address.trim().to_lowercase()),
        (None, None) => "world".into(),
    })
}

fn file_name(key: &str) -> String {
    key.chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' }).collect()
}
