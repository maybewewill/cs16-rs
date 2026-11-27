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
