//! The settings on the mod's page in Options > Mods: the same ones as the
//! menu's Settings tab, but for the render layers.

use crate::ID;
use mod_api::{ClientHost, Registrar, SettingSpec};
use schematics_engine::state::Settings;

const VIEW: &str = "schematics.category.view";
const PASTE: &str = "schematics.category.paste";

fn specs() -> Vec<(SettingSpec, &'static str)> {
    let d = Settings::default();
    let label = |key: &str| format!("schematics.setting.{key}");
    let toggle = |key: &str, on| SettingSpec::toggle(key, label(key), on).tooltip(label(key) + ".tooltip");
    let range = |key: &str, min, max, step, default: u32| {
        SettingSpec::range(key, label(key), min, max, step, default.into()).tooltip(label(key) + ".tooltip")
    };
    vec![
        (range("opacity", 10.0, 100.0, 5.0, d.opacity), VIEW),
        (range("range", 2.0, 32.0, 1.0, d.range), VIEW),
        (toggle("show_wrong", d.show_wrong), VIEW),
        (toggle("show_extra", d.show_extra), VIEW),
        (toggle("paste_air", d.paste_air), PASTE),
        (toggle("paste_entities", d.paste_entities), PASTE),
    ]
}

pub fn register(r: &mut dyn Registrar) {
    for (spec, category) in specs() {
        let key = spec.key.clone();
        if r.register_setting(spec).is_ok() {
            let _ = r.categorize_setting(&key, category);
        }
    }
}

/// Each registered setting's key and value, as the game keeps them.
pub fn values(s: &Settings) -> [(&'static str, String); 6] {
    [
        ("opacity", s.opacity.to_string()),
        ("range", s.range.to_string()),
        ("show_wrong", s.show_wrong.to_string()),
        ("show_extra", s.show_extra.to_string()),
        ("paste_air", s.paste_air.to_string()),
        ("paste_entities", s.paste_entities.to_string()),
    ]
}

/// The player's choices, where they made any.
pub fn read(host: &dyn ClientHost, s: &mut Settings) {
    let chosen = |key| host.setting(ID, key).is_some();
    let number = |key, value: &mut u32| {
        if let Some(v) = host.setting_f64(key).filter(|_| chosen(key)) {
            *value = v.round() as u32;
        }
    };
    let toggle = |key, value: &mut bool| {
        if let Some(v) = host.setting_bool(key).filter(|_| chosen(key)) {
            *value = v;
        }
    };
    number("opacity", &mut s.opacity);
    number("range", &mut s.range);
    toggle("show_wrong", &mut s.show_wrong);
    toggle("show_extra", &mut s.show_extra);
    toggle("paste_air", &mut s.paste_air);
    toggle("paste_entities", &mut s.paste_entities);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_read_back_as_the_game_reads_them() {
        let s = Settings { opacity: 50, range: 12, show_extra: false, paste_air: true, ..Settings::default() };
        let values = values(&s);
        assert_eq!(values.len(), specs().len());
        for (spec, _) in specs() {
            spec.check().unwrap();
            let (_, kept) = values.iter().find(|(key, _)| *key == spec.key).unwrap();
            assert_eq!(spec.store(spec.read(Some(kept))).as_ref(), Some(kept), "{}", spec.key);
        }
    }

    #[test]
    fn every_label_is_translated() {
        let lang = include_str!("../assets/schematics/lang/en_us.json");
        let has = |key: &str| lang.contains(&format!("\"{key}\":"));
        for (spec, category) in specs() {
            assert!(has(&spec.label) && has(spec.tooltip.as_ref().unwrap()) && has(category), "{}", spec.key);
        }
        for (_, label, _) in crate::KEYS {
            assert!(has(label), "{label}");
        }
    }
}
