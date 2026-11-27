//! Half-Life items and wall chargers that retail `mp.dll` still exports (`item_healthkit`,
//! `item_battery`, `item_suit`, `item_antidote`, `item_security`, `item_longjump`, `world_items`,
//! `func_healthcharger`, `func_recharge`), ported from the retail Build 10210 `mp.dll`
//! (`CItem::ItemTouch` 0x100815a0, the `MyTouch` of each class, `CWallHealth` 0x10080820 and
//! `CRecharge` 0x1007f120) and checked against ReGameDLL_CS `items.cpp` / `plats.cpp`.
//!
//! The amounts come from the skill data (`sk_healthkit`, `sk_battery`, `sk_healthcharger`,
//! `sk_suitcharger` of the `skill` the server runs), as `RefreshSkillData` fills `gSkillData`.
//!
//! Not ported: the HEV sentences (`!HEV_A1`, `!HEV_DET4`, `!HEV_%1dP`): the first is the only one
//! that makes a sound in retail (`EMIT_SOUND_SUIT`), and this port has no sentence playback.

use cs_engine::consts::{FL_KILLME, MOVETYPE_PUSH, MOVETYPE_TOSS, SOLID_BSP, SOLID_TRIGGER};
use cs_engine::{EdictId, EngineApi, MsgDest};
use cs_proto48::usermsg::CsUserMsg;
use glam::Vec3;

use crate::GameState;
use crate::entity::{FCAP_CONTINUOUS_USE, GameEntity, UseType, attach, util_remove};
use crate::player::{ATTN_NORM, CHAN_ITEM, CHAN_VOICE, PITCH_NORM, player_slot};
use crate::targets::use_targets;
use crate::weapons::WEAPON_SUIT;

/// `CHAN_STATIC`.
const CHAN_STATIC: u8 = 6;
/// `HIDEHUD_HEALTH | HIDEHUD_MONEY`: what `CItemSuit::MyTouch` shows again.
const HIDEHUD_SUIT_SHOWN: i32 = (1 << 3) | (1 << 5);
const DEAD_NO: i32 = 0;

fn key_str<'a>(keys: &'a [(String, String)], name: &str) -> Option<&'a str> {
    keys.iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// `GetSkillCvar(name)`: `name` plus the skill level (1 to 3; anything else is 1).
pub(crate) fn skill_value(eng: &EngineApi<'_>, name: &str) -> f32 {
    let skill = eng.cvar_f32("skill") as i32;
    let level = if (1..=3).contains(&skill) { skill } else { 1 };
    eng.cvar_f32(&format!("{name}{level}"))
}

/// The class of the item entities that `world_items` and map `item_*` entries make.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum HlItemKind {
    HealthKit,
    Battery,
    Suit,
    Antidote,
    Security,
    LongJump,
}

impl HlItemKind {
    /// The `classname` of the class.
    pub(crate) fn classname(self) -> &'static str {
        match self {
            Self::HealthKit => "item_healthkit",
            Self::Battery => "item_battery",
            Self::Suit => "item_suit",
            Self::Antidote => "item_antidote",
            Self::Security => "item_security",
            Self::LongJump => "item_longjump",
        }
    }

    fn model(self) -> &'static str {
        match self {
            Self::HealthKit => "models/w_medkit.mdl",
            Self::Battery => "models/w_battery.mdl",
            Self::Suit => "models/w_suit.mdl",
            Self::Antidote => "models/w_antidote.mdl",
            Self::Security => "models/w_security.mdl",
            Self::LongJump => "models/w_longjump.mdl",
        }
    }

    /// The sound `Precache` loads, if any.
    fn sound(self) -> Option<&'static str> {
        match self {
            Self::HealthKit => Some("items/smallmedkit1.wav"),
            Self::Battery => Some("items/gunpickup2.wav"),
            Self::Suit => Some("items/tr_kevlar.wav"),
            Self::Antidote | Self::Security | Self::LongJump => None,
        }
    }

    /// The class of a `world_items` `type` key (42 to 45); `None` for the rest.
    fn of_world_item(item_type: i32) -> Option<Self> {
        match item_type {
            42 => Some(Self::Antidote),
            43 => Some(Self::Security),
            44 => Some(Self::Battery),
            45 => Some(Self::Suit),
            _ => None,
        }
    }
}

/// A Half-Life item on the ground (`CItem`): touched by a living player it is taken when the
/// class's `MyTouch` accepts it, and then it uses its targets and goes away.
pub(crate) struct HlItem {
    kind: HlItemKind,
}

impl HlItem {
    pub(crate) fn new(kind: HlItemKind) -> Self {
        Self { kind }
    }

    /// `ItemPickup` with the item's classname, to the player that took it.
    fn announce(&self, eng: &mut EngineApi<'_>, slot: u8) {
        eng.send_usermsg(
            MsgDest::One(slot),
            &CsUserMsg::ItemPickup(self.kind.classname().to_string()),
        );
    }

    /// The `MyTouch` of the class: whether the player takes the item.
    fn my_touch(
        &self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        slot: u8,
        other: EdictId,
    ) -> bool {
        let has_suit = g.players[usize::from(slot)]
            .as_ref()
            .is_some_and(|p| p.weapons & (1 << WEAPON_SUIT) != 0);
        match self.kind {
            HlItemKind::HealthKit => {
                let amount = skill_value(eng, "sk_healthkit");
                if !crate::player::take_health(g, eng, slot, amount, 0) {
                    return false;
                }
                self.announce(eng, slot);
                eng.emit_sound(
                    other,
                    CHAN_ITEM,
                    "items/smallmedkit1.wav",
                    1.0,
                    ATTN_NORM,
                    PITCH_NORM,
                );
                true
            }
            HlItemKind::Battery => {
                let capacity = skill_value(eng, "sk_battery");
                let Some(p) = g.players[usize::from(slot)].as_mut() else {
                    return false;
                };
                if p.armor >= 100.0 || !has_suit {
                    return false;
                }
                p.armor = (p.armor + capacity).min(100.0);
                eng.emit_sound(
                    other,
                    CHAN_ITEM,
                    "items/gunpickup2.wav",
                    1.0,
                    ATTN_NORM,
                    PITCH_NORM,
                );
                self.announce(eng, slot);
                true
            }
            HlItemKind::Suit => {
                if has_suit {
                    return false;
                }
                eng.emit_sound(
                    other,
                    CHAN_VOICE,
                    "items/tr_kevlar.wav",
                    1.0,
                    ATTN_NORM,
                    PITCH_NORM,
                );
                if let Some(p) = g.players[usize::from(slot)].as_mut() {
                    p.weapons |= 1 << WEAPON_SUIT;
                    p.hide_hud &= !HIDEHUD_SUIT_SHOWN;
                }
                true
            }
            HlItemKind::Antidote => {
                if let Some(p) = g.players[usize::from(slot)].as_mut() {
                    p.rg_items[1] += 1;
                }
                true
            }
            HlItemKind::Security => {
                if let Some(p) = g.players[usize::from(slot)].as_mut() {
                    p.rg_items[2] += 1;
                }
                true
            }
            HlItemKind::LongJump => {
                let Some(p) = g.players[usize::from(slot)].as_mut() else {
                    return false;
                };
                if p.long_jump || !has_suit {
                    return false;
                }
                p.long_jump = true;
                eng.set_physics_key(slot, "slj", "1");
                self.announce(eng, slot);
                true
            }
        }
    }
}

impl GameEntity for HlItem {
    fn classname(&self) -> &'static str {
        self.kind.classname()
    }

    /// `CItem::Spawn` after the class's own `Precache` and `SET_MODEL`: a trigger that falls to
    /// the floor; one that has none under it is removed.
    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        let model = self.kind.model();
        let _ = eng.precache_model(model);
        if let Some(sound) = self.kind.sound() {
            let _ = eng.precache_sound(sound);
        }
        eng.set_model(id, model);
        let origin = match eng.ent_mut(id) {
            Some(v) => {
                v.movetype = MOVETYPE_TOSS;
                v.solid = SOLID_TRIGGER;
                v.origin
            }
            None => return false,
        };
        eng.set_origin(id, origin);
        eng.set_size(
            id,
            Vec3::new(-16.0, -16.0, 0.0),
            Vec3::new(16.0, 16.0, 16.0),
        );
        !(eng.drop_to_floor(id) == 0 && eng.has_world_collision())
    }

    /// `CItem::ItemTouch`.
    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        let Some(slot) = player_slot(g, eng, other).map(|s| s as u8) else {
            return;
        };
        if eng.ent(id).is_none_or(|v| v.flags & FL_KILLME != 0) {
            return;
        }
        if eng.ent(other).is_none_or(|v| v.deadflag != DEAD_NO) {
            return;
        }
        if !self.my_touch(g, eng, slot, other) {
            return;
        }
        use_targets(g, eng, id, Some(other), UseType::Toggle, 0.0);
        // A taken item does not respawn in this game.
        util_remove(eng, id);
    }
}

/// Makes the item entity of `kind` at `origin` with `angles` and runs its `Spawn`; the edict is
/// freed again when the spawn refuses it. For `world_items` and for what a breakable spawns.
pub(crate) fn spawn_hl_item(
    eng: &mut EngineApi<'_>,
    kind: HlItemKind,
    origin: Vec3,
    angles: Vec3,
) -> Option<EdictId> {
    let id = eng.create_entity(kind.classname())?;
    if let Some(v) = eng.ent_mut(id) {
        v.origin = origin;
        v.angles = angles;
    }
    let mut item = HlItem::new(kind);
    if item.spawn(eng, id, &[]) {
        attach(eng, id, Box::new(item));
        Some(id)
    } else {
        eng.remove_entity(id);
        None
    }
}

/// `world_items` (`CWorldItems`): makes the item its `type` key names (42 antidote, 43 security,
/// 44 battery, 45 suit) with its own target, targetname and spawnflags, then goes away. Any other
/// `type` makes nothing.
#[derive(Default)]
pub(crate) struct WorldItems {
    item_type: i32,
}

impl GameEntity for WorldItems {
    fn classname(&self) -> &'static str {
        "world_items"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.item_type = key_str(keys, "type").map_or(0, crate::menus::atoi);
        if let Some(kind) = HlItemKind::of_world_item(self.item_type)
            && let Some((origin, angles, target, targetname, spawnflags)) = eng.ent(id).map(|v| {
                (
                    v.origin,
                    v.angles,
                    v.target.clone(),
                    v.targetname.clone(),
                    v.spawnflags,
                )
            })
            && let Some(item) = spawn_hl_item(eng, kind, origin, angles)
            && let Some(v) = eng.ent_mut(item)
        {
            v.target = target;
            v.targetname = targetname;
            v.spawnflags = spawnflags;
        }
        // `REMOVE_ENTITY` either way.
        false
    }
}

/// What a charger was last asked to do by its think.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ChargerThink {
    None,
    Off,
    Recharge,
}

/// `func_healthcharger` (`CWallHealth`) and `func_recharge` (`CRecharge`): a wall the use key
/// feeds from, one point per tenth of a second, until its juice runs out; it comes back after
/// 60 s (health) or 30 s (suit), as `CHalfLifeMultiplay::FlHealthChargerRechargeTime` and
/// `FlHEVChargerRechargeTime` say.
pub(crate) struct Charger {
    suit: bool,
    juice: i32,
    on: i32,
    next_charge: f64,
    sound_time: f64,
    think: ChargerThink,
}

impl Charger {
    pub(crate) fn new(suit: bool) -> Self {
        Self {
            suit,
            juice: 0,
            on: 0,
            next_charge: 0.0,
            sound_time: 0.0,
            think: ChargerThink::None,
        }
    }

    fn capacity(&self, eng: &EngineApi<'_>) -> i32 {
        let name = if self.suit {
            "sk_suitcharger"
        } else {
            "sk_healthcharger"
        };
        skill_value(eng, name) as i32
    }

    fn loop_sound(&self) -> &'static str {
        if self.suit {
            "items/suitcharge1.wav"
        } else {
            "items/medcharge4.wav"
        }
    }

    fn start_sound(&self) -> &'static str {
        if self.suit {
            "items/suitchargeok1.wav"
        } else {
            "items/medshot4.wav"
        }
    }

    fn deny_sound(&self) -> &'static str {
        if self.suit {
            "items/suitchargeno1.wav"
        } else {
            "items/medshotno1.wav"
        }
    }

    /// The volume of the sounds: the suit charger's are a little quieter.
    fn volume(&self) -> f32 {
        if self.suit { 0.9 } else { 1.0 }
    }

    /// `Off`: stops the loop, and a charger that ran dry thinks `Recharge` after its delay.
    fn off(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.on > 1 {
            let _ = eng.stop_sound(id, CHAN_STATIC, self.loop_sound());
        }
        self.on = 0;
        let delay = if self.suit { 30.0 } else { 60.0 };
        if self.juice == 0 && delay > 0.0 {
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = v.ltime + delay;
            }
            self.think = ChargerThink::Recharge;
        } else {
            self.think = ChargerThink::None;
        }
    }
}

impl GameEntity for Charger {
    fn classname(&self) -> &'static str {
        if self.suit {
            "func_recharge"
        } else {
            "func_healthcharger"
        }
    }

    /// `FCAP_CONTINUOUS_USE`, and not across a transition.
    fn object_caps(&self) -> i32 {
        FCAP_CONTINUOUS_USE
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        let sounds: [&str; 3] = if self.suit {
            [
                "items/suitcharge1.wav",
                "items/suitchargeno1.wav",
                "items/suitchargeok1.wav",
            ]
        } else {
            [
                "items/medshot4.wav",
                "items/medshotno1.wav",
                "items/medcharge4.wav",
            ]
        };
        for sound in sounds {
            let _ = eng.precache_sound(sound);
        }
        let Some((model, origin)) = eng.ent_mut(id).map(|v| {
            v.solid = SOLID_BSP;
            v.movetype = MOVETYPE_PUSH;
            (v.model.clone(), v.origin)
        }) else {
            return false;
        };
        eng.set_origin(id, origin);
        if !model.is_empty() {
            eng.set_model(id, &model);
        }
        self.juice = self.capacity(eng);
        if let Some(v) = eng.ent_mut(id) {
            v.frame = 0.0;
        }
        eng.link_entity(id, false);
        true
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        // Make sure that we have a caller that is a player.
        let Some(activator) = activator else {
            return;
        };
        let Some(slot) = player_slot(g, eng, activator).map(|s| s as u8) else {
            return;
        };
        let now = eng.time();
        let has_suit = g.players[usize::from(slot)]
            .as_ref()
            .is_some_and(|p| p.weapons & (1 << WEAPON_SUIT) != 0);
        // Out of juice, or the player has no suit: the "no" sound.
        let mut refuse = !has_suit;
        if !refuse && self.juice <= 0 {
            if let Some(v) = eng.ent_mut(id) {
                v.frame = 1.0;
            }
            self.off(eng, id);
            refuse = self.juice <= 0;
        }
        if refuse {
            if now >= self.sound_time {
                self.sound_time = now + 0.62;
                eng.emit_sound(
                    id,
                    CHAN_ITEM,
                    self.deny_sound(),
                    self.volume(),
                    ATTN_NORM,
                    PITCH_NORM,
                );
            }
            return;
        }
        // Keep the charger on: `Off` runs a quarter second after the last use.
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = v.ltime + 0.25;
        }
        self.think = ChargerThink::Off;
        if self.next_charge >= now {
            return;
        }
        if self.on == 0 {
            self.on = 1;
            eng.emit_sound(
                id,
                CHAN_ITEM,
                self.start_sound(),
                self.volume(),
                ATTN_NORM,
                PITCH_NORM,
            );
            self.sound_time = now + 0.56;
        }
        if self.on == 1 && now >= self.sound_time {
            self.on = 2;
            eng.emit_sound(
                id,
                CHAN_STATIC,
                self.loop_sound(),
                self.volume(),
                ATTN_NORM,
                PITCH_NORM,
            );
        }
        if self.suit {
            if let Some(p) = g.players[usize::from(slot)].as_mut()
                && p.armor < 100.0
            {
                self.juice -= 1;
                p.armor = (p.armor + 1.0).min(100.0);
            }
        } else if crate::player::take_health(g, eng, slot, 1.0, 0) {
            self.juice -= 1;
        }
        self.next_charge = now + 0.1;
    }

    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        match self.think {
            ChargerThink::Off => self.off(eng, id),
            ChargerThink::Recharge => {
                // `Recharge`: the juice is back and the wall lights up.
                if !self.suit {
                    eng.emit_sound(
                        id,
                        CHAN_ITEM,
                        "items/medshot4.wav",
                        1.0,
                        ATTN_NORM,
                        PITCH_NORM,
                    );
                }
                self.juice = self.capacity(eng);
                if let Some(v) = eng.ent_mut(id) {
                    v.frame = 0.0;
                }
                self.think = ChargerThink::None;
            }
            ChargerThink::None => {}
        }
    }
}

// ---- item_airtank, monster_mortar, monster_hevsuit_dead, fireanddie, player_loadsaved ----

/// `FL_MONSTER`.
const FL_MONSTER: u32 = 1 << 5;
/// `EF_BRIGHTFIELD`.
const EF_BRIGHTFIELD: u32 = 1;
/// `DMG_BLAST` and the `DMG_BLAST | DMG_MORTAR` of the mortar.
const DMG_BLAST: u32 = 1 << 6;
const DMG_MORTAR_BLAST: u32 = (1 << 23) | (1 << 6);
const CHAN_BODY: u8 = 4;

/// `item_airtank` (`CAirtank`, retail mp.dll 0x10055860): a tank that gives a player twelve more
/// seconds of air, refills 30 s later, and explodes (the flash explosion of
/// `CGrenade::Explode`) when it is shot. It uses its targets when taken and when refilled.
#[derive(Default)]
pub(crate) struct Airtank {
    /// `m_state`: 1 when full.
    state: i32,
    exploded: bool,
}

impl GameEntity for Airtank {
    fn classname(&self) -> &'static str {
        "item_airtank"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        let _ = eng.precache_model("models/w_oxygen.mdl");
        let _ = eng.precache_sound("doors/aliendoor3.wav");
        let _ = eng.precache_sound("player/pl_swim2.wav");
        if let Some(v) = eng.ent_mut(id) {
            v.movetype = cs_engine::consts::MOVETYPE_FLY;
            v.solid = cs_engine::consts::SOLID_BBOX;
        }
        eng.set_model(id, "models/w_oxygen.mdl");
        eng.set_size(
            id,
            Vec3::new(-16.0, -16.0, 0.0),
            Vec3::new(16.0, 16.0, 36.0),
        );
        let origin = eng.ent(id).map_or(Vec3::ZERO, |v| v.origin);
        eng.set_origin(id, origin);
        if let Some(v) = eng.ent_mut(id) {
            v.flags |= FL_MONSTER;
            v.health = 20.0;
            v.dmg = 50.0;
        }
        self.state = 1;
        self.exploded = false;
        true
    }

    fn takes_damage(&self) -> bool {
        !self.exploded
    }

    fn stop_damage(&mut self) {
        self.exploded = true;
    }

    /// `CAirtank::TankTouch`.
    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if player_slot(g, eng, other).is_none() {
            return;
        }
        if self.state != 0 {
            let now = eng.time();
            if let Some(v) = eng.ent_mut(other) {
                // Give the player 12 more seconds of air.
                v.air_finished = (now + 12.0) as f32;
            }
            eng.emit_sound(
                id,
                CHAN_VOICE,
                "doors/aliendoor3.wav",
                1.0,
                ATTN_NORM,
                PITCH_NORM,
            );
            // Recharge the tank in 30 seconds.
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = now + 30.0;
            }
            self.state = 0;
            use_targets(g, eng, id, Some(id), UseType::Toggle, 1.0);
        } else {
            eng.emit_sound(
                id,
                CHAN_BODY,
                "player/pl_swim2.wav",
                1.0,
                ATTN_NORM,
                PITCH_NORM,
            );
        }
    }

    /// `CAirtank::TankThink` (the tank is full again) and, after the explosion, `CGrenade::Smoke`.
    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.exploded {
            crate::grenade::Grenade::smoke_once(eng, id, 25, 6);
            return;
        }
        self.state = 1;
        use_targets(g, eng, id, Some(id), UseType::Toggle, 0.0);
    }

    /// `CAirtank::Killed`: the shooter owns the explosion, which is `Explode(origin, down)`: a
    /// trace 32 units down from the origin and the flash explosion at its end.
    fn killed(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        attacker: Option<EdictId>,
        _gib: i32,
    ) {
        let Some(origin) = eng.ent_mut(id).map(|v| {
            v.owner = attacker;
            v.origin
        }) else {
            return;
        };
        let tr = eng.trace_line(
            origin,
            origin - Vec3::new(0.0, 0.0, 32.0),
            cs_engine::MoveFilter::NoMonsters,
            Some(id),
        );
        self.exploded = true;
        crate::grenade::Grenade::flash_explosion(g, eng, id, &tr, DMG_BLAST);
        let at = eng.time() + 0.3;
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = at;
        }
    }
}

/// `monster_mortar` (`CMortar`, retail mp.dll 0x10084c30): an invisible shell that, when its
/// think comes, draws a beam from the sky to its origin, explodes there with the flash explosion
/// (damage 200) and shakes the ground players within 1000 units.
#[derive(Default)]
pub(crate) struct Mortar {
    sprite: u16,
    exploded: bool,
}

impl GameEntity for Mortar {
    fn classname(&self) -> &'static str {
        "monster_mortar"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        if let Some(v) = eng.ent_mut(id) {
            v.movetype = cs_engine::consts::MOVETYPE_NONE;
            v.solid = cs_engine::consts::SOLID_NOT;
            v.dmg = 200.0;
            v.nextthink = 0.0;
        }
        self.sprite = eng.precache_model("sprites/lgtning.spr").unwrap_or(0);
        self.exploded = false;
        true
    }

    /// `CMortar::MortarExplode`, then `CGrenade::Smoke`.
    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.exploded {
            crate::grenade::Grenade::smoke_once(eng, id, 25, 6);
            return;
        }
        let Some(origin) = eng.ent(id).map(|v| v.origin) else {
            return;
        };
        let te = cs_proto48::tempent::beam_points(
            origin,
            origin + Vec3::new(0.0, 0.0, 1024.0),
            &cs_proto48::tempent::BeamParams {
                sprite: self.sprite,
                start_frame: 0,
                frame_rate: 0,
                life: 1,
                width: 40,
                noise: 0,
                color: [255, 160, 100],
                brightness: 128,
                speed: 0,
            },
        );
        eng.send_temp_entity(MsgDest::Broadcast, &te);
        let tr = eng.trace_line(
            origin + Vec3::new(0.0, 0.0, 1024.0),
            origin - Vec3::new(0.0, 0.0, 1024.0),
            cs_engine::MoveFilter::Normal,
            None,
        );
        self.exploded = true;
        crate::grenade::Grenade::flash_explosion(g, eng, id, &tr, DMG_MORTAR_BLAST);
        let at = eng.time() + 0.3;
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = at;
        }
        crate::grenade::screen_shake(g, eng, origin, 25.0, 150.0, 1.0, 1000.0);
    }
}

/// `monster_hevsuit_dead` (`CDeadHEV`, retail mp.dll 0x100a0c00 and `MonsterInitDead` 0x10085130):
/// a dead scientist-in-a-suit prop with the `pose` key's sequence, 8 health, which the monster
/// code then removes half a second later.
#[derive(Default)]
pub(crate) struct DeadHev;

/// `m_szPoses` of `CDeadHEV`.
const DEAD_HEV_POSES: [&str; 4] = ["deadback", "deadsitting", "deadstomach", "deadtable"];

impl GameEntity for DeadHev {
    fn classname(&self) -> &'static str {
        "monster_hevsuit_dead"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let pose = key_str(keys, "pose")
            .map_or(0, crate::menus::atoi)
            .clamp(0, DEAD_HEV_POSES.len() as i32 - 1) as usize;
        let _ = eng.precache_model("models/player.mdl");
        eng.set_model(id, "models/player.mdl");
        let model_index = eng.ent(id).map_or(0, |v| v.modelindex);
        let studio = eng.studio_model(model_index);
        let sequence = crate::player_anim::lookup_sequence(studio.as_deref(), DEAD_HEV_POSES[pose]);
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.effects = 0;
        v.body = 1;
        if sequence == -1 {
            // "Dead hevsuit with bad pose".
            v.sequence = 0;
            v.effects = EF_BRIGHTFIELD;
        } else {
            v.sequence = sequence.max(0) as u16;
        }
        v.health = 8.0;
        // `MonsterInitDead`.
        v.solid = cs_engine::consts::SOLID_BBOX;
        v.movetype = MOVETYPE_TOSS;
        v.frame = 0.0;
        v.framerate = 0.0;
        v.deadflag = 2;
        let (origin, at) = (v.origin, eng.time() + 0.5);
        eng.set_size(id, Vec3::ZERO, Vec3::ZERO);
        eng.set_origin(id, origin);
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = at;
        }
        true
    }

    /// `CBaseEntity::SUB_Remove`.
    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        util_remove(eng, id);
    }
}

/// `fireanddie` (`CFireAndDie`, retail mp.dll 0x100b4c10 and its `Precache` 0x100b4270): waits its
/// `delay`, uses its targets, and goes away.
#[derive(Default)]
pub(crate) struct FireAndDie;

impl GameEntity for FireAndDie {
    fn classname(&self) -> &'static str {
        "fireanddie"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let delay = key_str(keys, "delay").map_or(0.0, crate::world::atof);
        let at = eng.time() + f64::from(delay);
        if let Some(v) = eng.ent_mut(id) {
            v.classname = "fireanddie".to_string();
            v.nextthink = at;
        }
        true
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        use_targets(g, eng, id, Some(id), UseType::Toggle, 0.0);
        eng.remove_entity(id);
    }
}

/// `player_loadsaved` (`CRevertSaved`, retail mp.dll 0x100b06d0, `Use` 0x100a5570,
/// `MessageThink` 0x1009a760, `LoadThink` 0x1009a410): on use the screen fades out for everybody,
/// `messagetime` later the `message` is shown to everybody, and `loadtime` after the fade the
/// saved game would reload, which a deathmatch server (every CS server) never does.
#[derive(Default)]
pub(crate) struct RevertSaved {
    message: String,
    message_time: f32,
    load_time: f32,
    duration: f32,
    hold_time: f32,
    stage: u8,
}

impl GameEntity for RevertSaved {
    fn classname(&self) -> &'static str {
        "player_loadsaved"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let number = |name: &str| key_str(keys, name).map_or(0.0, crate::world::atof);
        self.message = key_str(keys, "message").unwrap_or("").to_string();
        self.message_time = number("messagetime");
        self.load_time = number("loadtime");
        self.duration = number("duration");
        self.hold_time = number("holdtime");
        self.stage = 0;
        if let Some(v) = eng.ent_mut(id) {
            v.solid = cs_engine::consts::SOLID_NOT;
        }
        true
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        let Some((color, alpha)) = eng.ent(id).map(|v| (v.rendercolor, v.renderamt)) else {
            return;
        };
        // `UTIL_ScreenFadeAll(pev->rendercolor, Duration, HoldTime, pev->renderamt, FFADE_OUT)`.
        let present: Vec<usize> = g
            .players
            .iter()
            .enumerate()
            .filter_map(|(slot, p)| p.is_some().then_some(slot))
            .collect();
        for slot in present {
            crate::observer::screen_fade_color(
                eng,
                slot as u8,
                color,
                self.duration,
                self.hold_time,
                alpha,
                crate::observer::FFADE_OUT,
            );
        }
        let at = eng.time() + f64::from(self.message_time);
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = at;
        }
        self.stage = 1;
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        match self.stage {
            1 => {
                // `MessageThink`: `UTIL_ShowMessageAll(message)`, then the load if it is later.
                crate::messages::hud_text(eng, MsgDest::All, &self.message);
                let wait = self.load_time - self.message_time;
                if wait > 0.0 {
                    let at = eng.time() + f64::from(wait);
                    if let Some(v) = eng.ent_mut(id) {
                        v.nextthink = at;
                    }
                    self.stage = 2;
                } else {
                    self.stage = 0;
                }
            }
            // `LoadThink`: `if (!gpGlobals->deathmatch) SERVER_COMMAND("reload\n")`.
            _ => self.stage = 0,
        }
        let _ = g;
    }
}

// ---- CBaseEntity::Create, item_sodacan, test_effect ----

/// `CBaseEntity::Create(classname, origin, angles, owner)` (retail mp.dll 0x1005e6a0): makes the
/// entity of class `classname` at `origin` with `angles`, owned by `owner`, and runs its `Spawn`;
/// the edict is freed again when the class is unknown or refuses to spawn.
pub(crate) fn create_class_entity(
    eng: &mut EngineApi<'_>,
    classname: &str,
    origin: Vec3,
    angles: Vec3,
    owner: Option<EdictId>,
) -> Option<EdictId> {
    let mut entity = crate::entity::create_entity(classname)?;
    let id = eng.create_entity(classname)?;
    if let Some(v) = eng.ent_mut(id) {
        v.origin = origin;
        v.angles = angles;
        v.owner = owner;
    }
    if entity.spawn(eng, id, &[]) {
        attach(eng, id, entity);
        Some(id)
    } else {
        eng.remove_entity(id);
        None
    }
}

/// `item_sodacan` (`CItemSoda`, retail mp.dll `Spawn` 0x10072f80, `CanThink` 0x10070200,
/// `CanTouch` 0x100702a0): the can an `env_beverage` throws, or one a map places. It is not
/// solid and falls for half a second, then bounces (sound), becomes a trigger and waits; the
/// first player to touch it gets 1 HP, frees the dispenser's latch (`owner.frags = 0`) and the
/// can goes away.
#[derive(Default)]
pub(crate) struct ItemSoda {
    state: SodaState,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum SodaState {
    /// `CanThink` is next.
    #[default]
    Falling,
    /// `CanTouch` is armed.
    Waiting,
    /// `SUB_Remove` is next.
    Taken,
}

impl GameEntity for ItemSoda {
    fn classname(&self) -> &'static str {
        "item_sodacan"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        // `Precache`.
        let _ = eng.precache_model("models/can.mdl");
        let _ = eng.precache_sound("weapons/g_bounce3.wav");
        if let Some(v) = eng.ent_mut(id) {
            v.solid = cs_engine::consts::SOLID_NOT;
            v.movetype = MOVETYPE_TOSS;
        }
        eng.set_model(id, "models/can.mdl");
        eng.set_size(id, Vec3::ZERO, Vec3::ZERO);
        let due = eng.time() + 0.5;
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
        self.state = SodaState::Falling;
        true
    }

    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        match self.state {
            SodaState::Falling => {
                // `CItemSoda::CanThink`.
                eng.emit_sound(id, 1, "weapons/g_bounce3.wav", 1.0, 0.8, PITCH_NORM);
                if let Some(v) = eng.ent_mut(id) {
                    v.solid = SOLID_TRIGGER;
                }
                eng.set_size(id, Vec3::new(-8.0, -8.0, 0.0), Vec3::new(8.0, 8.0, 8.0));
                self.state = SodaState::Waiting;
            }
            SodaState::Taken => util_remove(eng, id),
            SodaState::Waiting => {}
        }
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if self.state != SodaState::Waiting {
            return;
        }
        let Some(slot) = player_slot(g, eng, other).map(|s| s as u8) else {
            return;
        };
        // `pOther->TakeHealth(1, DMG_GENERIC)`: the result does not matter, a player at full
        // health uses the can up as well.
        let _ = crate::player::take_health(g, eng, slot, 1.0, 0);
        let owner = eng.ent(id).and_then(|v| v.owner);
        if let Some(owner) = owner
            && let Some(ov) = eng.ent_mut(owner)
        {
            ov.frags = 0.0;
        }
        let now = eng.time();
        if let Some(v) = eng.ent_mut(id) {
            v.movetype = cs_engine::consts::MOVETYPE_NONE;
            v.solid = cs_engine::consts::SOLID_NOT;
            v.effects = crate::player::EF_NODRAW;
            v.nextthink = now;
        }
        self.state = SodaState::Taken;
    }
}

/// `test_effect` (`CTestEffect`, retail mp.dll `Use` 0x10074dc0, `TestThink` 0x10073ec0): a
/// debugging entity. Used, it grows one random lightning beam (`sprites/lgtning.spr`, orange,
/// 100 wide, scrolling at 12) every tenth of a second, up to 24, each fading in over the three
/// seconds the effect lasts; then the beams are removed.
#[derive(Default)]
pub(crate) struct TestEffect {
    beams: Vec<EdictId>,
    beam_times: Vec<f64>,
    start_time: f64,
    running: bool,
}

/// `CTestEffect::m_pBeam` holds at most 24 beams.
const TEST_EFFECT_MAX_BEAMS: usize = 24;

impl GameEntity for TestEffect {
    fn classname(&self) -> &'static str {
        "test_effect"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, _id: EdictId, _keys: &[(String, String)]) -> bool {
        let _ = eng.precache_model("sprites/lgtning.spr");
        true
    }

    fn use_(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        let now = eng.time();
        self.running = true;
        self.start_time = now;
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = now + 0.1;
        }
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.running {
            return;
        }
        let now = eng.time();
        let t = now - self.start_time;
        if self.beams.len() < TEST_EFFECT_MAX_BEAMS {
            let Some(origin) = eng.ent(id).map(|v| v.origin) else {
                return;
            };
            let dir = Vec3::new(
                crate::bullets::random_float(g, -1.0, 1.0),
                crate::bullets::random_float(g, -1.0, 1.0),
                crate::bullets::random_float(g, -1.0, 1.0),
            );
            let dir = crate::bullets::normalize_hl(dir);
            let tr = eng.trace_line(
                origin,
                origin + dir * 128.0,
                cs_engine::MoveFilter::NoMonsters,
                Some(id),
            );
            if let Some(beam) = make_points_beam(eng, origin, tr.trace.end_pos) {
                self.beams.push(beam);
                self.beam_times.push(now);
            }
        }
        if t < 3.0 {
            for (beam, born) in self.beams.iter().zip(&self.beam_times) {
                let level = (now - born) / ((self.start_time + 3.0) - born) * 255.0;
                if let Some(v) = eng.ent_mut(*beam) {
                    v.renderamt = level.clamp(0.0, 255.0) as u8;
                }
            }
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = now + 0.1;
            }
        } else {
            for beam in self.beams.drain(..) {
                util_remove(eng, beam);
            }
            self.beam_times.clear();
            self.start_time = now;
            self.running = false;
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = 0.0;
            }
        }
    }
}

/// `CBeam::BeamCreate("sprites/lgtning.spr", 100)` and `PointsInit(start, end)`, then the colour
/// (255, 180, 100), width 100 and scroll rate 12 `CTestEffect::TestThink` gives it. The beam is
/// a custom entity: the origin is the start, the angles are the end, `RelinkBeam` sizes the box
/// to the two points.
fn make_points_beam(eng: &mut EngineApi<'_>, start: Vec3, end: Vec3) -> Option<EdictId> {
    let id = eng.create_entity("beam")?;
    eng.set_model(id, "sprites/lgtning.spr");
    if let Some(v) = eng.ent_mut(id) {
        v.flags |= cs_engine::consts::FL_CUSTOMENTITY;
        v.rendercolor = [255, 180, 100];
        v.renderamt = 0;
        v.body = 0;
        v.frame = 0.0;
        v.animtime = 12.0;
        v.scale = 100.0;
        v.skin = 0;
        v.sequence = 0;
        v.rendermode = 0;
        v.solid = cs_engine::consts::SOLID_NOT;
        v.movetype = cs_engine::consts::MOVETYPE_NONE;
        v.origin = start;
        v.angles = end;
    }
    eng.set_size(id, start.min(end) - start, start.max(end) - start);
    eng.set_origin(id, start);
    Some(id)
}
