//! Schematics for Horizon: schematic files placed in the world as see-through
//! ghosts, checked against it, pasted, and areas saved.
//!
//! - `engine/`: formats, placements, transforms, the menus; no game types
//! - `blocks`: block states and tags, the engine's and the game's
//! - `client`: the window's side: placements, input, menu, HUD, materials
//! - `ghosts`: what the placements draw in the world, and what is built of them
//! - `server`: pasting and saving on the single player world's own server

mod blocks;
mod client;
mod ghosts;
mod server;
mod setting;

use client::Client;
use mod_api::{
    self, ClientHost, ClientTickPreEvent, Command, CommandEvent, Flow, GuiLayer, GuiLayerDrawEvent, GuiLayerPlacement,
    Hooks, HostSide, KeyConflictContext, KeyRegistration, LevelTickPostEvent, ModelBakingCompletedEvent,
    MouseButtonPreEvent, MouseScrollingEvent, RegisterClientCommandsEvent, RegisterGuiLayersEvent, Registrar,
    RegistrationContext, RenderFramePreEvent, RenderGuiPostEvent, ScreenCharTypedPreEvent, ScreenKeyPressedPreEvent,
    ScreenMouseButtonPressedPreEvent, ScreenMouseScrolledPreEvent, ScreenRenderPostEvent, ServerHost,
    ServerStoppingEvent, SettingChangedEvent, StandaloneModelsEvent, SubmitCustomGeometryEvent,
};
use std::sync::{Mutex, MutexGuard};

pub const ID: &str = "schematics";
const HUD: &str = "schematics:hud";

/// The keys: id, label and default.
const KEYS: [(&str, &str, &str); 3] = [
    ("menu", "schematics.key.menu", "key.keyboard.m"),
    ("layer_up", "schematics.key.layer_up", "key.keyboard.page.up"),
    ("layer_down", "schematics.key.layer_down", "key.keyboard.page.down"),
];

/// What follows `/schematics` (or `/sch`), for the chat box to complete.
const USAGES: [&str; 18] = [
    "",
    " menu",
    " list",
    " load <file:text>",
    " placements",
    " move",
    " move <x:integer> <y:integer> <z:integer>",
    " rotate [way:word]",
    " mirror",
    " show",
    " hide",
    " remove",
    " paste",
    " cancel",
    " pos1",
    " pos2",
    " save <name:text>",
    " layer <mode:word> [y:integer]",
];

#[derive(Default)]
struct Mod {
    /// The window's side, from its first frame on.
    client: Mutex<Option<Client>>,
    server: server::Shared,
}

impl Mod {
    fn lock(&self) -> MutexGuard<'_, Option<Client>> {
        self.client.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// The client's answer, or the default before there is one.
    fn with<R: Default>(&self, f: impl FnOnce(&mut Client) -> R) -> R {
        self.lock().as_mut().map(f).unwrap_or_default()
    }
    fn flow(&self, f: impl FnOnce(&mut Client) -> Flow) -> Flow {
        self.lock().as_mut().map_or(Flow::Continue, f)
    }
}

/// Whether the open screen is this mod's menu.
fn menu_open(host: &dyn ClientHost) -> bool {
    host.mod_screen() == Some(ID)
}

#[mod_api::horizon_mod]
impl Hooks for Mod {
    fn register(&self, r: &mut dyn Registrar, _: &RegistrationContext) {
        setting::register(r);
        for (id, label, key) in KEYS {
            r.register_key_mapping(KeyRegistration::new(id, key).label(label).context(KeyConflictContext::InGame));
        }
    }

    fn standalone_models(&self, _: &RegistrationContext, event: &mut StandaloneModelsEvent<'_>) {
        event.models.extend([ghosts::BOX, ghosts::OVERLAY].map(str::to_owned));
    }

    fn register_gui_layers(&self, _: &RegistrationContext, event: &mut RegisterGuiLayersEvent<'_>) {
        event.layers.push(GuiLayer { id: HUD.into(), placement: GuiLayerPlacement::AboveAll });
    }

    fn register_client_commands(&self, _: &mut dyn ClientHost, event: &mut RegisterClientCommandsEvent<'_>) {
        for root in ["schematics", "sch"] {
            event.commands.extend(USAGES.iter().map(|rest| Command::new(&format!("{root}{rest}"))));
        }
    }

    fn setting_changed(&self, host: &mut dyn ClientHost, _: &mut SettingChangedEvent<'_>) {
        self.with(|c| c.settings_changed(host));
    }

    fn model_baking_completed(&self, _: &mut dyn ClientHost, _: &mut ModelBakingCompletedEvent) {
        self.with(Client::models_changed);
    }

    fn render_frame_pre(&self, host: &mut dyn ClientHost, _: &mut RenderFramePreEvent) {
        self.lock().get_or_insert_with(|| Client::new(host, self.server.clone())).frame(host);
    }

    fn client_tick_pre(&self, host: &mut dyn ClientHost, _: &mut ClientTickPreEvent) {
        let commands = self.with(|c| {
            c.keys(host);
            c.commands_for_tick(host)
        });
        for line in commands {
            if let Err(e) = host.send_chat(&line) {
                self.with(|c| c.commands_refused(&e));
                break;
            }
        }
    }

    fn submit_custom_geometry(&self, _: &dyn ClientHost, event: &mut SubmitCustomGeometryEvent<'_>) {
        self.with(|c| c.draw_world(event.draw));
    }

    fn mouse_button_pre(&self, host: &mut dyn ClientHost, event: &mut MouseButtonPreEvent) -> Flow {
        self.flow(|c| c.mouse(host, event.button, event.pressed))
    }

    fn mouse_scrolling(&self, host: &mut dyn ClientHost, event: &mut MouseScrollingEvent) -> Flow {
        self.flow(|c| c.wheel(host, event.accumulated[1], event.modifiers & 2 != 0))
    }

    fn command(&self, host: &mut dyn ClientHost, event: &mut CommandEvent<'_>) -> Flow {
        self.flow(|c| c.command(host, event.command))
    }

    fn gui_layer_draw(&self, host: &dyn ClientHost, event: &mut GuiLayerDrawEvent<'_>) {
        if event.layer == HUD {
            self.with(|c| c.draw_hud(host, event.draw));
        }
    }

    fn render_gui_post(&self, host: &dyn ClientHost, event: &mut RenderGuiPostEvent<'_>) {
        self.with(|c| c.place_hud(host, event.draw, event.corners));
    }

    fn screen_render_post(&self, host: &dyn ClientHost, event: &mut ScreenRenderPostEvent<'_>) {
        if menu_open(host) {
            self.with(|c| c.draw_menu(host, event.draw, event.screen.mouse));
        }
    }

    fn screen_mouse_button_pressed_pre(
        &self,
        host: &dyn ClientHost,
        event: &mut ScreenMouseButtonPressedPreEvent<'_>,
    ) -> Flow {
        if !menu_open(host) {
            return Flow::Continue;
        }
        if event.button == 0 {
            // A mod's screen has no container panel: its rect is the whole window.
            let [_, _, w, h] = event.screen.rect;
            self.with(|c| c.click(host, [w, h], event.screen.mouse));
        }
        Flow::Cancel
    }

    fn screen_mouse_scrolled_pre(&self, host: &dyn ClientHost, event: &mut ScreenMouseScrolledPreEvent<'_>) -> Flow {
        if !menu_open(host) {
            return Flow::Continue;
        }
        self.with(|c| c.scroll(event.scroll[1]));
        Flow::Cancel
    }

    fn screen_key_pressed_pre(&self, host: &dyn ClientHost, event: &mut ScreenKeyPressedPreEvent<'_>) -> Flow {
        if !menu_open(host) {
            return Flow::Continue;
        }
        self.flow(|c| c.menu_key(host, event.key))
    }

    fn screen_char_typed_pre(&self, host: &dyn ClientHost, event: &mut ScreenCharTypedPreEvent<'_>) -> Flow {
        if !menu_open(host) {
            return Flow::Continue;
        }
        self.flow(|c| c.typed(event.c))
    }

    fn level_tick_post(&self, host: HostSide, event: &mut LevelTickPostEvent) {
        if let HostSide::Server(host) = host {
            self.server.tick(host, event.level);
        }
    }

    fn server_stopping(&self, _: &mut dyn ServerHost, _: &mut ServerStoppingEvent) {
        self.server.reset();
    }
}
