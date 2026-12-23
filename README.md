# Schematics for Horizon

A client mod for Horizon (Minecraft 26.3): schematics shown in the world as see-through
ghost blocks, to build them by hand or paste them. Written from scratch for Horizon; it reads and writes `.litematic`
files among the other common schematic formats.

## Formats

| Read | Written by |
|---|---|
| `.litematic` | Format versions 1 to 7 (several regions, negative sizes) |
| `.schem` | WorldEdit 7, FAWE, Sponge schematic versions 1, 2 and 3 |
| `.schematic` | MCEdit, WorldEdit 6, Schematica: numeric ids of 1.12 and before, translated to today's blocks (`SchematicaMapping` and `BlockIDs` names too) |
| `.nbt` | Vanilla structure blocks and jigsaw pieces |
| `.mcstructure` | Bedrock Edition structure blocks (names and states translated to Java's where they differ) |
| `.bp` | Axiom blueprints |

Files are told apart by their content, compressed (gzip, zlib) or not.
Saving writes `.litematic`, `.schem` (Sponge v3) or `.nbt`.

## Use

Put schematic files in `schematics/` in the game folder
(`~/.local/share/horizon/schematics/`; subfolders work).

- **M**: the menu.
  - **Load**: the schematics folder; click a file to place it at your feet.
  - **Placements**: every placement of this world: select, show / hide, remove.
  - **Placement**: move it here, nudge it a block on each axis, turn it left or right, mirror it, paste it.
    Shows how much of it is already built: correct, missing, wrong and extra blocks.
  - **Materials**: what it takes, what is still missing, and what you carry.
  - **Save area**: save the area selection as `.litematic`, `.schem` or `.nbt`.
  - **Settings**: ghost opacity, render layers, overlays, range, what a paste includes.
- **In the world**: missing blocks show as ghosts, wrong blocks red, blocks in the wrong state
  orange, blocks where the schematic has air magenta. The selected placement's box is blue.
- **A stick**: left click a block for the selection's first corner, right click for the second;
  **Ctrl + wheel** moves the selected placement a block the way you look.
- **Page Up / Page Down**: render one layer at a time and move it.
- **Options > Mods > Schematics**: opacity, range, overlays and what a paste includes. The keys
  are in Options > Controls.

Pasting places blocks without block updates, block entity data (chest contents, sign text) and
entities. In single player it runs on the world's own server; on a server it sends `/setblock`
and `/summon` commands, which need permission there.

Placements are kept per world and per server, in
`horizon-mods/.horizon-mod-data/schematics/placements/`.

### Commands

`/schematics` (or `/sch`): `menu`, `list`, `load <file>`, `placements`, `move [x y z]`,
`rotate [cw|ccw]`, `mirror`, `show`, `hide`, `remove`, `paste`, `cancel`, `pos1`, `pos2`,
`save <name> [litematic|schem|nbt]`, `layer <all|single|below|above> [y]`.

The nearest missing blocks are drawn with their own models. Farther ones are drawn as plain
faces in the block's map colour.

## Install

Install it from the launcher's **Mods** page, or download `schematics-2.0.0.hmod` from the
[releases](https://github.com/Nirokx/horizon-schematics/releases) and add it there. It is a native
mod: the launcher compiles its source on your computer, and it runs with your rights.

Placements and settings from version 1 are read as they are.

## What it reads, writes and sends

- Reads the world your client has loaded, your position and your inventory.
- Reads and writes schematic files in `schematics/`, and its own files in
  `horizon-mods/.horizon-mod-data/schematics/`.
- Opens no network connections of its own. Pasting on a server sends `/setblock` and `/summon`
  commands as you, only when you press paste.

A pasted schematic's block entities and entities are placed as the file describes them (a command
block keeps its command), so paste only files you trust.

## Multiplayer

Some servers may disallow schematic mods, or treat many commands in a row as spam. Check the
server's rules first. Pasting there works only if you are allowed to use the commands.

## Build

With [`cargo horizon-mod`](https://github.com/horizon-rust/horizon/tree/main/docs/modding):

```sh
cargo horizon-mod build                              # target/horizon-mod/schematics.hmod
cargo test --manifest-path src/engine/Cargo.toml     # formats, transforms, placements, menus
python3 tools/make_samples.py                        # one test build in every format
```

It uses only the mod API, so it keeps working on newer Nightlies while the parts it uses stay the same.

## Tested

On Linux x64: the engine's unit tests pass (formats, transforms, placements, menus), and the mod builds for
Horizon `c666da0` (Minecraft 26.3) and loads in game on `fe2aeab` (26.4.1). Ghosts, pasting and saving
have not been tried in game since the move to version 2.

## License

MIT, see [LICENSE](LICENSE).
