//! Local settings (`<config>/cosmetica/settings.json`) and the `/cosmetica` client command.
//! Java: config/cosmetica/cosmetica.properties + the Cosmetica Settings screen.

use crate::store::{self, Settings};
use mod_api::*;
use std::path::{Path, PathBuf};

type Field = (&'static str, &'static str, fn(&mut Settings) -> &mut bool);

/// (command name, description, accessor). Names follow the Java settings screen.
pub const FIELDS: &[Field] = &[
    ("capes", "Cosmetica capes and elytras", |s| &mut s.show_capes),
    ("accessories", "all accessories", |s| &mut s.show_accessories),
    ("hats", "hats", |s| &mut s.show_hats),
    ("body_accessories", "other accessories", |s| &mut s.show_body_accessories),
    ("lore", "lore lines", |s| &mut s.show_lore),
    ("icons", "name tag icons", |s| &mut s.show_icons),
    ("prefix_suffix", "name prefixes and suffixes", |s| &mut s.show_prefix_suffix),
    ("own", "your own cosmetics", |s| &mut s.show_own),
    ("hide_vanilla_capes", "hide non-Cosmetica capes", |s| &mut s.hide_vanilla_capes),
];

fn file(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}

pub fn load(dir: &Path) -> Settings {
    let mut s = Settings::default();
    let Ok(text) = std::fs::read_to_string(file(dir)) else { return s };
    let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&text) else { return s };
    for (name, _, get) in FIELDS {
        if let Some(v) = map.get(*name).and_then(|v| v.as_bool()) {
            *get(&mut s) = v;
        }
    }
    // Sign-in is opt-in and lives beside the display toggles; `/cosmetica login` turns it on.
    if let Some(v) = map.get("auto_login").and_then(|v| v.as_bool()) {
        s.auto_login = v;
    }
    // The Java client settings that have no `/cosmetica` command (their own screen owns them);
    // the keys are Java's `cosmetica.properties` names.
    if let Some(v) = map.get("toggle_outfit_wheel").and_then(|v| v.as_bool()) {
        s.toggle_outfit_wheel = v;
    }
    if let Some(v) = map.get("show_own_nametag").and_then(|v| v.as_bool()) {
        s.show_own_nametag = v;
    }
    s
}

pub fn save(dir: &Path, s: &Settings) -> std::io::Result<()> {
    let mut s = s.clone();
    let mut map = serde_json::Map::new();
    for (name, _, get) in FIELDS {
        map.insert((*name).to_owned(), serde_json::Value::Bool(*get(&mut s)));
    }
    map.insert("auto_login".to_owned(), serde_json::Value::Bool(s.auto_login));
    map.insert(
        "toggle_outfit_wheel".to_owned(),
        serde_json::Value::Bool(s.toggle_outfit_wheel),
    );
    map.insert(
        "show_own_nametag".to_owned(),
        serde_json::Value::Bool(s.show_own_nametag),
    );
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join("settings.json.part");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&serde_json::Value::Object(map)).unwrap_or_default())?;
    std::fs::rename(tmp, file(dir))
}

/// Turn `auto_login` on or off and write the settings file. Called by the sign-in commands.
pub fn save_auto_login(dir: &Path, on: bool) {
    let settings = {
        let mut st = store::store();
        st.settings.auto_login = on;
        st.settings.clone()
    };
    if let Err(e) = save(dir, &settings) {
        eprintln!("cosmetica: could not save auto login: {e}");
    }
}

fn say(host: &mut dyn ClientHost, msg: String) {
    let _ = host.chat_line(Text::literal(format!("[Cosmetica] {msg}")));
}

fn set_field(host: &mut dyn ClientHost, idx: usize, value: Option<bool>) -> Option<i32> {
    let (name, desc, get) = FIELDS[idx];
    let (now, dir) = {
        let mut st = store::store();
        let v = get(&mut st.settings);
        *v = value.unwrap_or(!*v);
        let now = *v;
        (now, st.cache_dir.as_ref().and_then(|c| c.parent().map(Path::to_path_buf)))
    };
    let saved = match dir {
        Some(d) => {
            let s = store::store().settings.clone();
            save(&d, &s).map_err(|e| e.to_string())
        }
        None => Err("no config folder yet".into()),
    };
    match saved {
        Ok(()) => say(host, format!("{desc}: {}", if now { "shown" } else { "hidden" })),
        Err(e) => say(host, format!("{desc}: {} (not saved: {e})", if now { "shown" } else { "hidden" })),
    }
    let _ = name;
    Some(1)
}

pub fn register_commands(out: &mut Vec<ClientCommandRegistration>) {
    out.push(Command::new("cosmetica").executes_client(|host, _| {
        let lines: Vec<String> = {
            let mut st = store::store();
            let players = st.players.len();
            let textures = st.textures.len();
            let mut l = vec![format!("{players} players known, {textures} textures. Settings:")];
            for (name, desc, get) in FIELDS {
                l.push(format!("  {name} ({desc}): {}", if *get(&mut st.settings) { "on" } else { "off" }));
            }
            drop(st);
            l.extend(crate::session::describe());
            l.push("/cosmetica <setting> [on|off], /cosmetica reload".into());
            l.push("/cosmetica login | logout | account | auto_login on|off".into());
            l
        };
        for line in lines {
            say(host, line);
        }
        Some(1)
    }));
    out.push(Command::new("cosmetica reload").executes_client(|host, _| {
        store::store().invalidate_all();
        say(host, "reloading everyone's cosmetics".into());
        Some(1)
    }));
    // Sign-in: opt-in, its own state machine (see `session.rs`).
    out.push(Command::new("cosmetica login").executes_client(|host, _| {
        crate::session::login(host);
        Some(1)
    }));
    out.push(Command::new("cosmetica logout").executes_client(|host, _| {
        crate::session::logout(host);
        Some(1)
    }));
    out.push(Command::new("cosmetica account").executes_client(|host, _| {
        for line in crate::session::describe() {
            say(host, line);
        }
        Some(1)
    }));
    out.push(Command::new("cosmetica auto_login on").executes_client(|host, _| {
        set_auto_login(host, true);
        Some(1)
    }));
    out.push(Command::new("cosmetica auto_login off").executes_client(|host, _| {
        set_auto_login(host, false);
        Some(1)
    }));
    for (i, (name, _, _)) in FIELDS.iter().enumerate() {
        out.push(Command::new(&format!("cosmetica {name}")).executes_client(move |host, _| set_field(host, i, None)));
        out.push(Command::new(&format!("cosmetica {name} on")).executes_client(move |host, _| set_field(host, i, Some(true))));
        out.push(Command::new(&format!("cosmetica {name} off")).executes_client(move |host, _| set_field(host, i, Some(false))));
    }
}

/// `/cosmetica auto_login on|off`: remember (or stop remembering) the stored session.
fn set_auto_login(host: &mut dyn ClientHost, on: bool) {
    let dir = {
        let mut st = store::store();
        st.settings.auto_login = on;
        st.cache_dir.as_ref().and_then(|c| c.parent().map(Path::to_path_buf))
    };
    match dir {
        Some(dir) => {
            let settings = store::store().settings.clone();
            match save(&dir, &settings) {
                Ok(()) => say(
                    host,
                    format!(
                        "auto login {} — {}",
                        if on { "on" } else { "off" },
                        if on {
                            "the stored session is reused on start"
                        } else {
                            "you will need /cosmetica login after a restart"
                        }
                    ),
                ),
                Err(e) => say(host, format!("auto login {} (not saved: {e})", if on { "on" } else { "off" })),
            }
        }
        None => say(host, "no config folder yet".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cosmetica-settings-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_java_client_settings_round_trip() {
        let dir = scratch("round-trip");
        let mut settings = Settings::default();
        // Java's defaults: the wheel is hold-to-show and the own nametag is drawn.
        assert!(!settings.toggle_outfit_wheel);
        assert!(settings.show_own_nametag);
        settings.toggle_outfit_wheel = true;
        settings.show_own_nametag = false;
        save(&dir, &settings).expect("settings are written");
        let loaded = load(&dir);
        assert!(loaded.toggle_outfit_wheel);
        assert!(!loaded.show_own_nametag);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_settings_file_keeps_the_java_defaults() {
        let dir = scratch("old-file");
        std::fs::create_dir_all(&dir).expect("scratch dir");
        std::fs::write(dir.join("settings.json"), b"{\"capes\": false}").expect("old settings");
        let loaded = load(&dir);
        assert!(!loaded.show_capes);
        assert!(!loaded.toggle_outfit_wheel);
        assert!(loaded.show_own_nametag);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
