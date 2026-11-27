//! Spawning the entities of a map's entity lump when the map is activated: the engine allocates
//! an edict per entry, fills the variables it understands from the entry's keys and hands the
//! entry to [`GameDll::spawn_entity`], which accepts or refuses it.
//!
//! HLDS passes the keys to the game in file order, duplicates included (`game_player_equip`
//! repeats `weapon_*` keys), and the game applies each to the entity's variables through its
//! `EntvarsKeyvalue` table; a later pair for a variable overrides an earlier one. [`Entity`]
//! keeps its pairs in file order for that reason, and [`apply_keys`] writes every standard
//! variable of that table into [`EntVars`] before the game's own `KeyValue` runs.

use cs_assets::bsp::Entity;
use glam::Vec3;

use crate::collision::MAX_WORLD_COORD;
use crate::edict::EntVars;
use crate::game::GameDll;
use crate::server::Server;
use crate::world::consts::{MOVETYPE_PUSH, SOLID_BSP};
use crate::world::free_entity;

/// Most keys one lump entry hands to the game, `classname` included. Further keys are dropped.
pub const MAX_ENTITY_KEYS: usize = 256;
/// Longest key kept, in bytes. A pair with a longer key is dropped, not truncated.
pub const MAX_KEY_BYTES: usize = 64;
/// Longest value kept, in bytes. A pair with a longer value is dropped, not truncated.
pub const MAX_VALUE_BYTES: usize = 1024;

/// A lump entry reduced to what the engine applies and the game receives.
struct PreparedEntry {
    classname: String,
    /// The kept pairs in file order, duplicates included.
    keys: Vec<(String, String)>,
}

/// The pairs of `entity` that are handed on, in file order: pairs whose key exceeds
/// [`MAX_KEY_BYTES`] or whose value exceeds [`MAX_VALUE_BYTES`] are dropped and the first
/// [`MAX_ENTITY_KEYS`] of the rest are kept; the pair that names the class is always kept (it
/// takes the last place when the entry has more pairs than fit before it). `None` when the entry
/// has no usable `classname` (missing, empty or over the limits): such an entry is skipped.
fn prepare_entry(entity: &Entity) -> Option<PreparedEntry> {
    let fits =
        |key: &str, value: &str| key.len() <= MAX_KEY_BYTES && value.len() <= MAX_VALUE_BYTES;
    let class_at = entity
        .properties
        .iter()
        .rposition(|(k, v)| k == "classname" && fits(k, v))?;
    let classname = entity.properties[class_at].1.clone();
    if classname.is_empty() {
        return None;
    }
    let mut keys: Vec<(String, String)> = Vec::new();
    let mut class_kept = false;
    for (at, (key, value)) in entity.properties.iter().enumerate() {
        if !fits(key, value) {
            continue;
        }
        if keys.len() == MAX_ENTITY_KEYS {
            break;
        }
        class_kept |= at == class_at;
        keys.push((key.clone(), value.clone()));
    }
    if !class_kept {
        keys.pop();
        keys.push(("classname".to_string(), classname.clone()));
    }
    Some(PreparedEntry { classname, keys })
}

/// The first three whitespace-separated numbers of `value`; `None` with fewer than three or
/// with any non-finite one. Extra tokens are ignored.
fn parse_vec3(value: &str) -> Option<Vec3> {
    let mut parts = value.split_whitespace();
    let mut next = || {
        let n: f32 = parts.next()?.parse().ok()?;
        n.is_finite().then_some(n)
    };
    Some(Vec3::new(next()?, next()?, next()?))
}

/// One finite number; `None` for anything else.
fn parse_number(value: &str) -> Option<f32> {
    value.trim().parse::<f32>().ok().filter(|n| n.is_finite())
}

/// One finite number clamped to `0..=255` and truncated toward zero.
fn parse_byte(value: &str) -> Option<u8> {
    // `as` truncates toward zero; the clamp makes the cast exact.
    parse_number(value).map(|n| n.clamp(0.0, 255.0) as u8)
}

/// C `atof`: the longest numeric prefix of `value` after white space (`"12abc"` is 12, `"abc"`
/// is 0), which is how the game's `EntvarsKeyvalue` reads a `FIELD_FLOAT` / `FIELD_TIME`. A
/// result that is not finite (`inf`, `nan`, an overflowing exponent) is `None`.
fn atof(value: &str) -> Option<f32> {
    let s = value.trim_start();
    let b = s.as_bytes();
    let mut end = 0;
    if matches!(b.first(), Some(b'+' | b'-')) {
        end = 1;
    }
    let digits_from = end;
    while b.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    if b.get(end) == Some(&b'.') {
        end += 1;
        while b.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
    }
    if !b[digits_from..end].iter().any(u8::is_ascii_digit) {
        return Some(0.0);
    }
    if matches!(b.get(end), Some(b'e' | b'E')) {
        let mut e = end + 1;
        if matches!(b.get(e), Some(b'+' | b'-')) {
            e += 1;
        }
        if b.get(e).is_some_and(u8::is_ascii_digit) {
            while b.get(e).is_some_and(u8::is_ascii_digit) {
                e += 1;
            }
            end = e;
        }
    }
    s[..end].parse::<f32>().ok().filter(|n| n.is_finite())
}

/// C `atoi`: the integer prefix of `value` after white space (`"7x"` is 7, `"abc"` is 0),
/// saturating at the `i32` range, as the game's `FIELD_INTEGER` keys are read.
fn atoi(value: &str) -> i32 {
    let s = value.trim_start();
    let (negative, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let magnitude = digits
        .bytes()
        .take_while(u8::is_ascii_digit)
        .fold(0i64, |acc, d| {
            acc.saturating_mul(10).saturating_add(i64::from(d - b'0'))
        });
    let n = if negative { -magnitude } else { magnitude };
    n.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Writes the keys the engine understands into `vars`; a value that does not parse leaves its
/// field at the default. Pairs are read as the game's `EntvarsKeyvalue` table does for the
/// variables [`EntVars`] has: numbers like `atof` / `atoi`, vectors as three numbers. A key that
/// appears more than once takes its last value. Keys with no [`EntVars`] field (`message`,
/// `sounds`, `style`, `netname`, `noise*`, ...) are the game's own and reach it in the key list.
pub(crate) fn apply_keys(vars: &mut EntVars, keys: &[(String, String)]) {
    let get = |name: &str| {
        keys.iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    if let Some(v) = get("classname") {
        vars.classname = v.to_string();
    }
    if let Some(origin) = get("origin")
        .and_then(parse_vec3)
        .filter(|o| o.abs().max_element() <= MAX_WORLD_COORD)
    {
        vars.origin = origin;
    }
    if let Some(angles) = get("angles").and_then(parse_vec3) {
        vars.angles = angles;
    } else if let Some(angle) = get("angle").and_then(parse_number) {
        vars.angles = if angle == -1.0 {
            Vec3::new(-90.0, 0.0, 0.0)
        } else if angle == -2.0 {
            Vec3::new(90.0, 0.0, 0.0)
        } else {
            Vec3::new(0.0, angle, 0.0)
        };
    }
    if let Some(v) = get("targetname") {
        vars.targetname = v.to_string();
    }
    if let Some(v) = get("target") {
        vars.target = v.to_string();
    }
    if let Some(flags) = get("spawnflags").and_then(|v| v.trim().parse::<i64>().ok()) {
        // The low 32 bits, so `-1` sets every flag.
        vars.spawnflags = flags as u32;
    }
    if let Some(v) = get("rendermode").and_then(parse_byte) {
        vars.rendermode = v;
    }
    if let Some(v) = get("renderamt").and_then(parse_byte) {
        vars.renderamt = v;
    }
    if let Some(v) = get("renderfx").and_then(parse_byte) {
        vars.renderfx = v;
    }
    if let Some(color) = get("rendercolor").and_then(parse_vec3) {
        vars.rendercolor = color.to_array().map(|c| c.clamp(0.0, 255.0) as u8);
    }
    if let Some(skin) = get("skin").and_then(parse_number) {
        vars.skin = skin.clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
    }
    if let Some(body) = get("body").and_then(parse_byte) {
        vars.body = body;
    }
    apply_standard_keys(vars, &get);
}

/// The rest of the `EntvarsKeyvalue` table that [`EntVars`] has a field for.
fn apply_standard_keys<'a>(vars: &mut EntVars, get: &impl Fn(&str) -> Option<&'a str>) {
    macro_rules! floats {
        ($($key:literal => $field:ident),+ $(,)?) => {$(
            if let Some(v) = get($key).and_then(atof) {
                vars.$field = v;
            }
        )+};
    }
    macro_rules! ints {
        ($($key:literal => $field:ident),+ $(,)?) => {$(
            if let Some(v) = get($key) {
                vars.$field = atoi(v);
            }
        )+};
    }
    macro_rules! vectors {
        ($($key:literal => $field:ident),+ $(,)?) => {$(
            if let Some(v) = get($key).and_then(parse_vec3) {
                vars.$field = v;
            }
        )+};
    }
    floats! {
        "speed" => speed, "health" => health, "dmg" => dmg, "gravity" => gravity,
        "friction" => friction, "scale" => scale, "framerate" => framerate, "frame" => frame,
        "animtime" => animtime, "air_finished" => air_finished,
        "pain_finished" => pain_finished, "dmgtime" => dmgtime,
        "radsuit_finished" => radsuit_finished, "teleport_time" => teleport_time,
        "ideal_yaw" => ideal_yaw, "maxspeed" => max_speed, "fov" => fov,
        "fuser1" => fuser1, "fuser2" => fuser2, "fuser3" => fuser3, "fuser4" => fuser4,
        "flfallvelocity" => fl_fall_velocity,
    }
    if let Some(v) = get("ltime").and_then(atof) {
        vars.ltime = f64::from(v);
    }
    if let Some(v) = get("nextthink").and_then(atof) {
        vars.nextthink = f64::from(v);
    }
    ints! {
        "weaponanim" => weaponanim, "impulse" => impulse, "button" => button,
        "oldbuttons" => oldbuttons, "waterlevel" => waterlevel, "watertype" => watertype,
        "deadflag" => deadflag, "fixangle" => fixangle, "gamestate" => gamestate,
        "pushmsec" => pushmsec, "iuser1" => iuser1, "iuser2" => iuser2, "iuser3" => iuser3,
        "iuser4" => iuser4, "flducktime" => fl_duck_time,
        "fltimestepsound" => fl_time_step_sound, "flswimtime" => fl_swim_time,
        "istepleft" => i_step_left,
    }
    if let Some(v) = get("binduck") {
        vars.b_in_duck = atoi(v) != 0;
    }
    for (key, field) in [
        ("modelindex", &mut vars.modelindex),
        ("weaponmodel", &mut vars.weaponmodel),
        ("viewmodel", &mut vars.viewmodel),
        ("colormap", &mut vars.colormap),
    ] {
        if let Some(v) = get(key) {
            *field = atoi(v).clamp(0, i32::from(u16::MAX)) as u16;
        }
    }
    for (key, field) in [
        ("sequence", &mut vars.sequence),
        ("gaitsequence", &mut vars.gaitsequence),
    ] {
        if let Some(v) = get(key) {
            *field = atoi(v).clamp(0, i32::from(u16::MAX)) as u16;
        }
    }
    for (key, field) in [("effects", &mut vars.effects), ("flags", &mut vars.flags)] {
        if let Some(v) = get(key) {
            // The 32-bit pattern, so `-1` sets every bit.
            *field = atoi(v) as u32;
        }
    }
    for (key, field) in [("solid", &mut vars.solid), ("movetype", &mut vars.movetype)] {
        if let Some(v) = get(key) {
            *field = atoi(v).clamp(0, 255) as u8;
        }
    }
    vectors! {
        "velocity" => velocity, "basevelocity" => basevelocity, "avelocity" => avelocity,
        "punchangle" => punchangle, "v_angle" => v_angle, "view_ofs" => view_ofs,
        "mins" => mins, "maxs" => maxs, "size" => size, "absmin" => absmin,
        "absmax" => absmax, "movedir" => movedir,
        "vuser1" => vuser1, "vuser2" => vuser2, "vuser3" => vuser3, "vuser4" => vuser4,
    }
}

impl<G: GameDll> Server<G> {
    /// Spawns the entities of the current map's lump, in lump order, at the current server
    /// time. The first `worldspawn` entry uses the world edict; every other entry takes a new
    /// edict, which is freed again when the game refuses the entry. An entry without a usable
    /// `classname` is skipped. When the pool has no free edict the remaining entries are
    /// skipped and one error is logged with their number.
    pub(crate) fn spawn_map_entities(&mut self) {
        // `SV_SpawnServer` (ReHLDS `sv_main.cpp`, lines 6657-6663, read 2026-11-21) makes the
        // world a brush entity that pushes before the game spawns anything: `modelindex` 1,
        // the world model's name, `SOLID_BSP` and `MOVETYPE_PUSH`. Physics asks for `SOLID_BSP`
        // when it decides whether a landing is on the ground, `trace_entity(world)` needs the
        // model, and `SV_CreateBaseline` makes a baseline for edict 0 (the frames never send
        // it: `SV_WriteEntitiesToClient` starts at entity 1).
        let world = self.edicts.world();
        let model = self.map.path.clone();
        if let Some(edict) = self.edicts.get_mut(world) {
            edict.vars.modelindex = 1;
            edict.vars.model = model;
            edict.vars.solid = SOLID_BSP;
            edict.vars.movetype = MOVETYPE_PUSH;
        }
        let total = self.map.entities.len();
        let mut world_taken = false;
        for index in 0..total {
            let Some(entry) = self.map.entities.get(index).and_then(prepare_entry) else {
                continue;
            };
            let is_world = !world_taken && entry.classname == "worldspawn";
            let id = if is_world {
                world_taken = true;
                self.edicts.world()
            } else if let Some(id) = self.edicts.alloc(self.sv_time) {
                id
            } else {
                tracing::error!(
                    map = %self.map.name,
                    skipped = total - index,
                    "no free edict for the map's entities; the remaining entries are skipped"
                );
                break;
            };
            if let Some(edict) = self.edicts.get_mut(id) {
                apply_keys(&mut edict.vars, &entry.keys);
            }
            let model = entry
                .keys
                .iter()
                .rev()
                .find(|(k, _)| k == "model")
                .map(|(_, v)| v.as_str());
            let accepted = self.with_game(|game, eng| {
                if let Some(model) = model {
                    // A model that is not precached yet stays unset; the game sees the key.
                    eng.set_model(id, model);
                }
                let accepted = game.spawn_entity(eng, id, &entry.classname, &entry.keys);
                if accepted {
                    // The game may not have placed the entity itself; HLDS links it in
                    // `SET_ORIGIN` and `SET_MODEL`, which a game that spawns it as is skips.
                    eng.link_entity(id, false);
                }
                accepted
            });
            if !accepted && !is_world {
                // A game that already removed the entity itself leaves a stale id, which the
                // pool ignores.
                free_entity(&mut self.edicts, &mut self.world, id, self.sv_time);
            }
        }
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    fn entity(pairs: &[(&str, &str)]) -> Entity {
        Entity {
            properties: pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<Vec<_>>(),
        }
    }

    fn vars_from(pairs: &[(&str, &str)]) -> EntVars {
        let mut vars = EntVars::default();
        let keys: Vec<_> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        apply_keys(&mut vars, &keys);
        vars
    }

    #[test]
    fn vectors_need_three_finite_numbers() {
        assert_eq!(parse_vec3(" 1 2.5\t-3 "), Some(Vec3::new(1.0, 2.5, -3.0)));
        assert_eq!(parse_vec3("1 2 3 4"), Some(Vec3::new(1.0, 2.0, 3.0)));
        assert_eq!(parse_vec3("1 2"), None);
        assert_eq!(parse_vec3("1 2 x"), None);
        assert_eq!(parse_vec3("1 NaN 3"), None);
        assert_eq!(parse_vec3("1 2 inf"), None);
        assert_eq!(parse_vec3("1e999 2 3"), None);
        assert_eq!(parse_vec3(""), None);
    }

    #[test]
    fn origin_beyond_the_world_is_refused() {
        let beyond = MAX_WORLD_COORD * 2.0;
        let v = vars_from(&[("origin", &format!("{beyond} 0 0"))]);
        assert_eq!(v.origin, Vec3::ZERO);
        let edge = MAX_WORLD_COORD;
        let v = vars_from(&[("origin", &format!("{edge} -{edge} 0"))]);
        assert_eq!(v.origin, Vec3::new(edge, -edge, 0.0));
        let v = vars_from(&[("origin", &format!("{} 0 0", edge + 1024.0))]);
        assert_eq!(v.origin, Vec3::ZERO);
        // The limit applies to origin only.
        let v = vars_from(&[("angles", &format!("{beyond} 0 0"))]);
        assert_eq!(v.angles, Vec3::new(beyond, 0.0, 0.0));
    }

    #[test]
    fn angle_is_used_only_without_a_valid_angles() {
        assert_eq!(
            vars_from(&[("angle", "45")]).angles,
            Vec3::new(0.0, 45.0, 0.0)
        );
        assert_eq!(
            vars_from(&[("angle", "-1")]).angles,
            Vec3::new(-90.0, 0.0, 0.0)
        );
        assert_eq!(
            vars_from(&[("angle", "-2")]).angles,
            Vec3::new(90.0, 0.0, 0.0)
        );
        assert_eq!(
            vars_from(&[("angle", "45"), ("angles", "1 2 3")]).angles,
            Vec3::new(1.0, 2.0, 3.0)
        );
        // A broken `angles` falls back to `angle`.
        assert_eq!(
            vars_from(&[("angle", "45"), ("angles", "1 2")]).angles,
            Vec3::new(0.0, 45.0, 0.0)
        );
        assert_eq!(vars_from(&[("angle", "NaN")]).angles, Vec3::ZERO);
        assert_eq!(vars_from(&[("angle", "1 2")]).angles, Vec3::ZERO);
    }

    #[test]
    fn spawnflags_are_a_strict_integer_of_32_bits() {
        assert_eq!(vars_from(&[("spawnflags", " 5 ")]).spawnflags, 5);
        assert_eq!(vars_from(&[("spawnflags", "-1")]).spawnflags, u32::MAX);
        assert_eq!(vars_from(&[("spawnflags", "4294967296")]).spawnflags, 0);
        // Truncation to the low 32 bits, not a rejection.
        assert_eq!(vars_from(&[("spawnflags", "4294967297")]).spawnflags, 1);
        assert_eq!(vars_from(&[("spawnflags", "5.0")]).spawnflags, 0);
        assert_eq!(vars_from(&[("spawnflags", "abc")]).spawnflags, 0);
        assert_eq!(
            vars_from(&[("spawnflags", "99999999999999999999")]).spawnflags,
            0
        );
    }

    #[test]
    fn render_values_are_clamped_and_truncated() {
        let v = vars_from(&[
            ("rendermode", "300"),
            ("renderamt", "127.9"),
            ("renderfx", "-4"),
            ("rendercolor", "255.5 -1 12.9"),
        ]);
        assert_eq!((v.rendermode, v.renderamt, v.renderfx), (255, 127, 0));
        assert_eq!(v.rendercolor, [255, 0, 12]);
        let v = vars_from(&[
            ("renderamt", "NaN"),
            ("renderfx", "1e999"),
            ("rendercolor", "1 2"),
        ]);
        assert_eq!((v.renderamt, v.renderfx, v.rendercolor), (0, 0, [0, 0, 0]));
        let v = vars_from(&[("rendercolor", "1 2 NaN")]);
        assert_eq!(v.rendercolor, [0, 0, 0]);
    }

    #[test]
    fn entries_without_a_usable_classname_are_skipped() {
        assert!(prepare_entry(&entity(&[("origin", "1 2 3")])).is_none());
        assert!(prepare_entry(&entity(&[("classname", "")])).is_none());
        let long = "c".repeat(MAX_VALUE_BYTES + 1);
        assert!(prepare_entry(&entity(&[("classname", &long)])).is_none());
        let ok = "c".repeat(MAX_VALUE_BYTES);
        assert!(prepare_entry(&entity(&[("classname", &ok)])).is_some());
    }

    #[test]
    fn keys_are_bounded_and_ordered() {
        let mut pairs: Vec<(String, String)> = (0..400)
            .map(|i| (format!("k{i:04}"), "v".to_string()))
            .collect();
        pairs.push(("classname".to_string(), "x".to_string()));
        pairs.push(("k".repeat(MAX_KEY_BYTES + 1), "v".to_string()));
        pairs.push(("big".to_string(), "v".repeat(MAX_VALUE_BYTES + 1)));
        pairs.push(("a_exact".to_string(), "v".repeat(MAX_VALUE_BYTES)));
        let entry = prepare_entry(&Entity {
            properties: pairs.into_iter().collect(),
        })
        .unwrap();
        assert_eq!(entry.keys.len(), MAX_ENTITY_KEYS);
        // File order, first keys first; the class pair (400th in the file) still gets in and
        // takes the last place.
        assert_eq!(entry.keys[0].0, "k0000");
        assert_eq!(entry.keys[1].0, "k0001");
        assert_eq!(entry.keys[MAX_ENTITY_KEYS - 2].0, "k0254");
        assert_eq!(
            entry.keys[MAX_ENTITY_KEYS - 1],
            ("classname".to_string(), "x".to_string())
        );
        assert!(entry.keys.iter().all(|(k, _)| k != "big"));
        assert!(entry.keys.iter().all(|(k, _)| k.len() <= MAX_KEY_BYTES));
        // A key of exactly the limit is kept.
        let exact = prepare_entry(&entity(&[
            ("classname", "x"),
            (&"m".repeat(MAX_KEY_BYTES), "v"),
            (&"n".repeat(MAX_KEY_BYTES + 1), "v"),
        ]))
        .unwrap();
        assert_eq!(exact.keys.len(), 2);
        assert_eq!(exact.keys[1].0.len(), MAX_KEY_BYTES);
    }

    #[test]
    fn gap_087_duplicate_keys_reach_the_game_in_file_order() {
        // `game_player_equip` lists one `weapon_*` key per item, and may repeat one.
        let entry = prepare_entry(&entity(&[
            ("classname", "game_player_equip"),
            ("weapon_ak47", "1"),
            ("ammo_762nato", "90"),
            ("weapon_ak47", "2"),
            ("origin", "1 2 3"),
            ("origin", "4 5 6"),
        ]))
        .unwrap();
        let keys: Vec<(&str, &str)> = entry
            .keys
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            keys,
            [
                ("classname", "game_player_equip"),
                ("weapon_ak47", "1"),
                ("ammo_762nato", "90"),
                ("weapon_ak47", "2"),
                ("origin", "1 2 3"),
                ("origin", "4 5 6"),
            ]
        );
        // The later of two pairs for one variable overrides the earlier one.
        let mut vars = EntVars::default();
        apply_keys(&mut vars, &entry.keys);
        assert_eq!(vars.origin, Vec3::new(4.0, 5.0, 6.0));
    }

    #[test]
    fn gap_087_standard_entvars_keys_are_applied() {
        let v = vars_from(&[
            ("speed", "120.5"),
            ("health", "75"),
            ("dmg", "30"),
            ("gravity", "0.5"),
            ("friction", "0.25"),
            ("scale", "2"),
            ("framerate", "1.5"),
            ("frame", "3"),
            ("sequence", "4"),
            ("effects", "8"),
            ("solid", "3"),
            ("movetype", "7"),
            ("flags", "4096"),
            ("velocity", "1 2 3"),
            ("mins", "-8 -8 -8"),
            ("maxs", "8 8 8"),
            ("movedir", "0 0 1"),
            ("iuser2", "-5"),
            ("fuser3", "0.75"),
            ("vuser1", "7 8 9"),
            ("nextthink", "12.5"),
            ("maxspeed", "250"),
            ("modelindex", "70000"),
            ("fixangle", "2"),
            ("deadflag", "1"),
        ]);
        assert_eq!(v.speed, 120.5);
        assert_eq!(v.health, 75.0);
        assert_eq!(v.dmg, 30.0);
        assert_eq!(v.gravity, 0.5);
        assert_eq!(v.friction, 0.25);
        assert_eq!(v.scale, 2.0);
        assert_eq!(v.framerate, 1.5);
        assert_eq!(v.frame, 3.0);
        assert_eq!(v.sequence, 4);
        assert_eq!(v.effects, 8);
        assert_eq!((v.solid, v.movetype), (3, 7));
        assert_eq!(v.flags, 4096);
        assert_eq!(v.velocity, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!((v.mins, v.maxs), (Vec3::splat(-8.0), Vec3::splat(8.0)));
        assert_eq!(v.movedir, Vec3::Z);
        assert_eq!(v.iuser2, -5);
        assert_eq!(v.fuser3, 0.75);
        assert_eq!(v.vuser1, Vec3::new(7.0, 8.0, 9.0));
        assert_eq!(v.nextthink, 12.5);
        assert_eq!(v.max_speed, 250.0);
        assert_eq!(v.modelindex, u16::MAX, "clamped to the 16-bit field");
        assert_eq!((v.fixangle, v.deadflag), (2, 1));
        // `message`, `sounds` and `style` are not entvars: no field is touched.
        assert_eq!(
            vars_from(&[("message", "hi"), ("sounds", "3"), ("style", "9")]),
            EntVars::default()
        );
    }

    #[test]
    fn gap_087_numbers_are_read_like_atof_and_atoi() {
        assert_eq!(vars_from(&[("speed", "12abc")]).speed, 12.0);
        assert_eq!(vars_from(&[("speed", "  -3.5e1x")]).speed, -35.0);
        assert_eq!(vars_from(&[("speed", "abc")]).speed, 0.0);
        assert_eq!(vars_from(&[("speed", "1e999")]).speed, 0.0, "not finite: ignored");
        assert_eq!(vars_from(&[("iuser1", "7x")]).iuser1, 7);
        assert_eq!(vars_from(&[("iuser1", "x7")]).iuser1, 0);
        assert_eq!(vars_from(&[("iuser1", "99999999999")]).iuser1, i32::MAX);
        assert_eq!(vars_from(&[("flags", "-1")]).flags, u32::MAX);
        // A later pair wins.
        assert_eq!(vars_from(&[("health", "10"), ("health", "20")]).health, 20.0);
    }
}
