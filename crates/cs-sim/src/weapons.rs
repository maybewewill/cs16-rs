//! Complete Counter-Strike 1.6 (28/28 weapons + C4) ballistics & ReGameDLL_CS `KickBack` table.

use serde::{Deserialize, Serialize};

use crate::trace::HitGroup;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WeaponId {
    Knife,
    // Pistols
    Glock18,
    Usp,
    P228,
    Deagle,
    FiveSeven,
    Elite,
    // Shotguns
    M3,
    Xm1014,
    // SMGs
    Mac10,
    Tmp,
    Mp5,
    Ump45,
    P90,
    // Rifles & Snipers
    Galil,
    Famas,
    Ak47,
    M4a1,
    Sg552,
    Aug,
    Scout,
    Awp,
    G3sg1,
    Sg550,
    // Machine Gun
    M249,
    // Grenades & Bomb
    HeGrenade,
    Flashbang,
    SmokeGrenade,
    C4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WeaponSlot {
    Primary = 1,
    Secondary = 2,
    Melee = 3,
    Grenade = 4,
    C4 = 5,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TeamRestriction {
    Any,
    Terrorist,
    CounterTerrorist,
}

/// Exact ReGameDLL_CS `CBasePlayerWeapon::KickBack` parameters.
#[derive(Debug, Clone, Copy)]
pub struct KickBackParams {
    pub up_base: f32,
    pub lateral_base: f32,
    pub up_modifier: f32,
    pub lateral_modifier: f32,
    pub up_max: f32,
    pub lateral_max: f32,
    pub direction_change: i32,
}

impl KickBackParams {
    pub const ZERO: Self = Self {
        up_base: 0.0,
        lateral_base: 0.0,
        up_modifier: 0.0,
        lateral_modifier: 0.0,
        up_max: 0.0,
        lateral_max: 0.0,
        direction_change: 0,
    };
}

#[derive(Debug, Clone, Copy)]
pub struct WeaponSpec {
    pub id: WeaponId,
    pub display_name: &'static str,
    pub console_name: &'static str,
    pub slot: WeaponSlot,
    pub team: TeamRestriction,
    pub price: i32,
    pub kill_reward: i32,
    pub max_speed: f32,
    pub scoped_max_speed: f32,
    pub damage: f32,
    pub armor_ratio: f32,
    pub range_modifier: f32,
    pub penetration_power: f32,
    pub cycle_time: f32,
    pub clip_size: u16,
    pub max_reserve: u16,
    pub reload_time: f32,
    pub draw_time: f32,
    pub automatic: bool,
    pub pellets: u8,
    pub base_spread: f32,
    pub move_spread: f32,
    pub air_spread: f32,
    pub kick: KickBackParams,
    pub has_silencer: bool,
    pub has_burst: bool,
    pub shell_reload: bool,
    pub has_scope: bool,
    pub double_zoom: bool,
    pub viewmodel_path: &'static str,
    pub p_model_path: &'static str,
    pub anim_suffix: &'static str,
    pub fire_sound: &'static str,
    pub silenced_sound: Option<&'static str>,
    pub reload_sound: &'static str,
    pub draw_sound: &'static str,
}

impl WeaponId {
    pub const ALL_BUYABLE: &[WeaponId] = &[
        WeaponId::Glock18,
        WeaponId::Usp,
        WeaponId::P228,
        WeaponId::Deagle,
        WeaponId::FiveSeven,
        WeaponId::Elite,
        WeaponId::M3,
        WeaponId::Xm1014,
        WeaponId::Mac10,
        WeaponId::Tmp,
        WeaponId::Mp5,
        WeaponId::Ump45,
        WeaponId::P90,
        WeaponId::Galil,
        WeaponId::Famas,
        WeaponId::Ak47,
        WeaponId::M4a1,
        WeaponId::Sg552,
        WeaponId::Aug,
        WeaponId::Scout,
        WeaponId::Awp,
        WeaponId::G3sg1,
        WeaponId::Sg550,
        WeaponId::M249,
        WeaponId::HeGrenade,
        WeaponId::Flashbang,
        WeaponId::SmokeGrenade,
    ];

    pub fn from_console_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "knife" => Some(Self::Knife),
            "glock" | "glock18" => Some(Self::Glock18),
            "usp" => Some(Self::Usp),
            "p228" | "228compact" => Some(Self::P228),
            "deagle" | "nighthawk" => Some(Self::Deagle),
            "fiveseven" | "fn57" => Some(Self::FiveSeven),
            "elite" | "elites" => Some(Self::Elite),
            "m3" | "12gauge" => Some(Self::M3),
            "xm1014" | "autoshotgun" => Some(Self::Xm1014),
            "mac10" => Some(Self::Mac10),
            "tmp" => Some(Self::Tmp),
            "mp5" | "mp5navy" | "smg" => Some(Self::Mp5),
            "ump45" | "ump" => Some(Self::Ump45),
            "p90" | "c90" => Some(Self::P90),
            "galil" | "defender" => Some(Self::Galil),
            "famas" | "clarion" => Some(Self::Famas),
            "ak47" | "cv47" | "ak" => Some(Self::Ak47),
            "m4a1" | "maverick" | "m4" => Some(Self::M4a1),
            "sg552" | "krieg552" => Some(Self::Sg552),
            "aug" | "bullpup" => Some(Self::Aug),
            "scout" => Some(Self::Scout),
            "awp" | "magnum" => Some(Self::Awp),
            "g3sg1" | "d3au1" => Some(Self::G3sg1),
            "sg550" | "krieg550" => Some(Self::Sg550),
            "m249" | "para" => Some(Self::M249),
            "hegren" | "hegrenade" | "he" => Some(Self::HeGrenade),
            "flash" | "flashbang" => Some(Self::Flashbang),
            "sgren" | "smokegrenade" | "smoke" => Some(Self::SmokeGrenade),
            "c4" => Some(Self::C4),
            _ => None,
        }
    }

    pub fn is_grenade(self) -> bool {
        matches!(self, Self::HeGrenade | Self::Flashbang | Self::SmokeGrenade)
    }

    pub fn spec(self) -> WeaponSpec {
        match self {
            Self::Knife => WeaponSpec {
                id: self,
                display_name: "Knife",
                console_name: "knife",
                slot: WeaponSlot::Melee,
                team: TeamRestriction::Any,
                price: 0,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 15.0,
                armor_ratio: 1.7,
                range_modifier: 1.0,
                penetration_power: 0.0,
                cycle_time: 0.40,
                clip_size: 0,
                max_reserve: 0,
                reload_time: 0.0,
                draw_time: 0.65,
                automatic: true,
                pellets: 0,
                base_spread: 0.0,
                move_spread: 0.0,
                air_spread: 0.0,
                kick: KickBackParams::ZERO,
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_knife.mdl",
                p_model_path: "models/p_knife.mdl",
                anim_suffix: "knife",
                fire_sound: "weapons/knife_slash1.wav",
                silenced_sound: None,
                reload_sound: "",
                draw_sound: "weapons/knife_deploy1.wav",
            },
            Self::Glock18 => WeaponSpec {
                id: self,
                display_name: "9x19mm Sidearm",
                console_name: "glock",
                slot: WeaponSlot::Secondary,
                team: TeamRestriction::Any,
                price: 400,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 25.0,
                armor_ratio: 1.05,
                range_modifier: 0.75,
                penetration_power: 1.0,
                cycle_time: 0.15,
                clip_size: 20,
                max_reserve: 120,
                reload_time: 2.2,
                draw_time: 0.85,
                automatic: false,
                pellets: 1,
                base_spread: 0.011,
                move_spread: 0.028,
                air_spread: 0.10,
                kick: KickBackParams {
                    up_base: 0.75,
                    lateral_base: 0.25,
                    up_modifier: 0.15,
                    lateral_modifier: 0.05,
                    up_max: 2.0,
                    lateral_max: 1.0,
                    direction_change: 4,
                },
                has_silencer: false,
                has_burst: true,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_glock18.mdl",
                p_model_path: "models/p_glock18.mdl",
                anim_suffix: "onehanded",
                fire_sound: "weapons/glock18-2.wav",
                silenced_sound: None,
                reload_sound: "weapons/clipin1.wav",
                draw_sound: "items/gunpickup2.wav",
            },
            Self::Usp => WeaponSpec {
                id: self,
                display_name: "K&M .45 Tactical",
                console_name: "usp",
                slot: WeaponSlot::Secondary,
                team: TeamRestriction::Any,
                price: 500,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 34.0,
                armor_ratio: 1.0,
                range_modifier: 0.79,
                penetration_power: 1.0,
                cycle_time: 0.15,
                clip_size: 12,
                max_reserve: 100,
                reload_time: 2.7,
                draw_time: 0.85,
                automatic: false,
                pellets: 1,
                base_spread: 0.008,
                move_spread: 0.028,
                air_spread: 0.11,
                kick: KickBackParams {
                    up_base: 1.1,
                    lateral_base: 0.25,
                    up_modifier: 0.2,
                    lateral_modifier: 0.05,
                    up_max: 2.4,
                    lateral_max: 1.0,
                    direction_change: 4,
                },
                has_silencer: true,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_usp.mdl",
                p_model_path: "models/p_usp.mdl",
                anim_suffix: "onehanded",
                fire_sound: "weapons/usp_unsil-1.wav",
                silenced_sound: Some("weapons/usp1.wav"),
                reload_sound: "weapons/usp_clipin.wav",
                draw_sound: "weapons/usp_slideback.wav",
            },
            Self::P228 => WeaponSpec {
                id: self,
                display_name: "228 Compact",
                console_name: "p228",
                slot: WeaponSlot::Secondary,
                team: TeamRestriction::Any,
                price: 600,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 32.0,
                armor_ratio: 1.25,
                range_modifier: 0.80,
                penetration_power: 1.0,
                cycle_time: 0.15,
                clip_size: 13,
                max_reserve: 52,
                reload_time: 2.7,
                draw_time: 0.85,
                automatic: false,
                pellets: 1,
                base_spread: 0.010,
                move_spread: 0.030,
                air_spread: 0.11,
                kick: KickBackParams {
                    up_base: 1.2,
                    lateral_base: 0.3,
                    up_modifier: 0.2,
                    lateral_modifier: 0.05,
                    up_max: 2.5,
                    lateral_max: 1.1,
                    direction_change: 4,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_p228.mdl",
                p_model_path: "models/p_p228.mdl",
                anim_suffix: "onehanded",
                fire_sound: "weapons/p228-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/p228_clipin.wav",
                draw_sound: "items/gunpickup2.wav",
            },
            Self::Deagle => WeaponSpec {
                id: self,
                display_name: "Night Hawk .50C",
                console_name: "deagle",
                slot: WeaponSlot::Secondary,
                team: TeamRestriction::Any,
                price: 650,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 54.0,
                armor_ratio: 1.5,
                range_modifier: 0.81,
                penetration_power: 2.0,
                cycle_time: 0.225,
                clip_size: 7,
                max_reserve: 35,
                reload_time: 2.2,
                draw_time: 0.90,
                automatic: false,
                pellets: 1,
                base_spread: 0.008,
                move_spread: 0.045,
                air_spread: 0.14,
                kick: KickBackParams {
                    up_base: 2.0,
                    lateral_base: 0.4,
                    up_modifier: 0.35,
                    lateral_modifier: 0.1,
                    up_max: 4.0,
                    lateral_max: 1.5,
                    direction_change: 3,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_deagle.mdl",
                p_model_path: "models/p_deagle.mdl",
                anim_suffix: "onehanded",
                fire_sound: "weapons/deagle-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/de_clipin.wav",
                draw_sound: "weapons/de_deploy.wav",
            },
            Self::FiveSeven => WeaponSpec {
                id: self,
                display_name: "ES Five-Seven",
                console_name: "fiveseven",
                slot: WeaponSlot::Secondary,
                team: TeamRestriction::CounterTerrorist,
                price: 750,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 20.0,
                armor_ratio: 1.5,
                range_modifier: 0.885,
                penetration_power: 1.0,
                cycle_time: 0.15,
                clip_size: 20,
                max_reserve: 100,
                reload_time: 2.7,
                draw_time: 0.85,
                automatic: false,
                pellets: 1,
                base_spread: 0.009,
                move_spread: 0.028,
                air_spread: 0.10,
                kick: KickBackParams {
                    up_base: 1.0,
                    lateral_base: 0.25,
                    up_modifier: 0.15,
                    lateral_modifier: 0.05,
                    up_max: 2.2,
                    lateral_max: 1.0,
                    direction_change: 4,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_fiveseven.mdl",
                p_model_path: "models/p_fiveseven.mdl",
                anim_suffix: "onehanded",
                fire_sound: "weapons/fiveseven-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/fiveseven_clipin.wav",
                draw_sound: "items/gunpickup2.wav",
            },
            Self::Elite => WeaponSpec {
                id: self,
                display_name: ".40 Dual Elites",
                console_name: "elite",
                slot: WeaponSlot::Secondary,
                team: TeamRestriction::Terrorist,
                price: 800,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 36.0,
                armor_ratio: 1.05,
                range_modifier: 0.75,
                penetration_power: 1.0,
                cycle_time: 0.12,
                clip_size: 30,
                max_reserve: 120,
                reload_time: 4.5,
                draw_time: 0.90,
                automatic: false,
                pellets: 1,
                base_spread: 0.014,
                move_spread: 0.036,
                air_spread: 0.12,
                kick: KickBackParams {
                    up_base: 1.1,
                    lateral_base: 0.45,
                    up_modifier: 0.18,
                    lateral_modifier: 0.08,
                    up_max: 2.5,
                    lateral_max: 1.5,
                    direction_change: 2,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_elite.mdl",
                p_model_path: "models/p_elite.mdl",
                anim_suffix: "dualpistols",
                fire_sound: "weapons/elite_fire.wav",
                silenced_sound: None,
                reload_sound: "weapons/elite_reloadstart.wav",
                draw_sound: "weapons/elite_deploy.wav",
            },
            Self::M3 => WeaponSpec {
                id: self,
                display_name: "Leone 12 Gauge Super",
                console_name: "m3",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Any,
                price: 1700,
                kill_reward: 300,
                max_speed: 230.0,
                scoped_max_speed: 230.0,
                damage: 20.0,
                armor_ratio: 1.0,
                range_modifier: 0.70,
                penetration_power: 0.0,
                cycle_time: 0.88,
                clip_size: 8,
                max_reserve: 32,
                reload_time: 0.45, // per-shell interruptible reload!
                draw_time: 0.95,
                automatic: false,
                pellets: 9,
                base_spread: 0.0675,
                move_spread: 0.020,
                air_spread: 0.04,
                kick: KickBackParams {
                    up_base: 4.5,
                    lateral_base: 0.6,
                    up_modifier: 0.0,
                    lateral_modifier: 0.0,
                    up_max: 5.5,
                    lateral_max: 1.5,
                    direction_change: 2,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: true,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_m3.mdl",
                p_model_path: "models/p_m3.mdl",
                anim_suffix: "shotgun",
                fire_sound: "weapons/m3-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/m3_insertshell.wav",
                draw_sound: "weapons/m3_pump.wav",
            },
            Self::Xm1014 => WeaponSpec {
                id: self,
                display_name: "Leone YG1265 Auto Shotgun",
                console_name: "xm1014",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Any,
                price: 3000,
                kill_reward: 300,
                max_speed: 240.0,
                scoped_max_speed: 240.0,
                damage: 20.0,
                armor_ratio: 1.0,
                range_modifier: 0.70,
                penetration_power: 0.0,
                cycle_time: 0.25,
                clip_size: 7,
                max_reserve: 32,
                reload_time: 0.42, // per-shell interruptible reload!
                draw_time: 0.95,
                automatic: true,
                pellets: 6,
                base_spread: 0.0725,
                move_spread: 0.025,
                air_spread: 0.05,
                kick: KickBackParams {
                    up_base: 3.0,
                    lateral_base: 0.5,
                    up_modifier: 0.1,
                    lateral_modifier: 0.05,
                    up_max: 5.0,
                    lateral_max: 1.8,
                    direction_change: 3,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: true,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_xm1014.mdl",
                p_model_path: "models/p_xm1014.mdl",
                anim_suffix: "m249",
                fire_sound: "weapons/xm1014-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/reload1.wav",
                draw_sound: "items/gunpickup2.wav",
            },
            Self::Mac10 => WeaponSpec {
                id: self,
                display_name: "Ingram MAC-10",
                console_name: "mac10",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Terrorist,
                price: 1400,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 29.0,
                armor_ratio: 0.95,
                range_modifier: 0.82,
                penetration_power: 1.0,
                cycle_time: 0.07,
                clip_size: 30,
                max_reserve: 100,
                reload_time: 3.15,
                draw_time: 0.90,
                automatic: true,
                pellets: 1,
                base_spread: 0.022,
                move_spread: 0.025,
                air_spread: 0.09,
                kick: KickBackParams {
                    up_base: 0.9,
                    lateral_base: 0.45,
                    up_modifier: 0.25,
                    lateral_modifier: 0.035,
                    up_max: 3.5,
                    lateral_max: 2.75,
                    direction_change: 7,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_mac10.mdl",
                p_model_path: "models/p_mac10.mdl",
                anim_suffix: "onehanded",
                fire_sound: "weapons/mac10-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/mac10_boltpull.wav",
                draw_sound: "items/gunpickup2.wav",
            },
            Self::Tmp => WeaponSpec {
                id: self,
                display_name: "Schmidt Machine Pistol",
                console_name: "tmp",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::CounterTerrorist,
                price: 1250,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 20.0,
                armor_ratio: 0.85,
                range_modifier: 0.85,
                penetration_power: 1.0,
                cycle_time: 0.07,
                clip_size: 30,
                max_reserve: 120,
                reload_time: 2.12,
                draw_time: 0.85,
                automatic: true,
                pellets: 1,
                base_spread: 0.020,
                move_spread: 0.024,
                air_spread: 0.08,
                kick: KickBackParams {
                    up_base: 0.8,
                    lateral_base: 0.4,
                    up_modifier: 0.2,
                    lateral_modifier: 0.03,
                    up_max: 3.0,
                    lateral_max: 2.5,
                    direction_change: 7,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_tmp.mdl",
                p_model_path: "models/p_tmp.mdl",
                anim_suffix: "onehanded",
                fire_sound: "weapons/tmp-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/clipin1.wav",
                draw_sound: "items/gunpickup2.wav",
            },
            Self::Mp5 => WeaponSpec {
                id: self,
                display_name: "K&M Sub-Machine Gun",
                console_name: "mp5",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Any,
                price: 1500,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 26.0,
                armor_ratio: 1.0,
                range_modifier: 0.84,
                penetration_power: 1.0,
                cycle_time: 0.08,
                clip_size: 30,
                max_reserve: 120,
                reload_time: 2.63,
                draw_time: 0.90,
                automatic: true,
                pellets: 1,
                base_spread: 0.014,
                move_spread: 0.022,
                air_spread: 0.09,
                kick: KickBackParams {
                    up_base: 0.625,
                    lateral_base: 0.375,
                    up_modifier: 0.25,
                    lateral_modifier: 0.0125,
                    up_max: 3.5,
                    lateral_max: 2.25,
                    direction_change: 8,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_mp5.mdl",
                p_model_path: "models/p_mp5.mdl",
                anim_suffix: "mp5",
                fire_sound: "weapons/mp5-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/mp5_clipin.wav",
                draw_sound: "weapons/mp5_slideback.wav",
            },
            Self::Ump45 => WeaponSpec {
                id: self,
                display_name: "K&M UMP45",
                console_name: "ump45",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Any,
                price: 1700,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 30.0,
                armor_ratio: 1.0,
                range_modifier: 0.82,
                penetration_power: 1.0,
                cycle_time: 0.105,
                clip_size: 25,
                max_reserve: 100,
                reload_time: 3.5,
                draw_time: 0.90,
                automatic: true,
                pellets: 1,
                base_spread: 0.015,
                move_spread: 0.025,
                air_spread: 0.09,
                kick: KickBackParams {
                    up_base: 0.55,
                    lateral_base: 0.3,
                    up_modifier: 0.225,
                    lateral_modifier: 0.03,
                    up_max: 3.5,
                    lateral_max: 2.5,
                    direction_change: 10,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_ump45.mdl",
                p_model_path: "models/p_ump45.mdl",
                anim_suffix: "carbine",
                fire_sound: "weapons/ump45-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/ump45_boltslap.wav",
                draw_sound: "items/gunpickup2.wav",
            },
            Self::P90 => WeaponSpec {
                id: self,
                display_name: "ES C90",
                console_name: "p90",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Any,
                price: 2350,
                kill_reward: 300,
                max_speed: 245.0,
                scoped_max_speed: 245.0,
                damage: 21.0,
                armor_ratio: 1.5,
                range_modifier: 0.885,
                penetration_power: 1.0,
                cycle_time: 0.066,
                clip_size: 50,
                max_reserve: 100,
                reload_time: 3.4,
                draw_time: 0.90,
                automatic: true,
                pellets: 1,
                base_spread: 0.018,
                move_spread: 0.025,
                air_spread: 0.10,
                kick: KickBackParams {
                    up_base: 0.45,
                    lateral_base: 0.3,
                    up_modifier: 0.2,
                    lateral_modifier: 0.0275,
                    up_max: 4.0,
                    lateral_max: 2.25,
                    direction_change: 7,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_p90.mdl",
                p_model_path: "models/p_p90.mdl",
                anim_suffix: "carbine",
                fire_sound: "weapons/p90-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/p90_boltpull.wav",
                draw_sound: "items/gunpickup2.wav",
            },
            Self::Galil => WeaponSpec {
                id: self,
                display_name: "IDF Defender",
                console_name: "galil",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Terrorist,
                price: 2000,
                kill_reward: 300,
                max_speed: 240.0,
                scoped_max_speed: 240.0,
                damage: 30.0,
                armor_ratio: 1.55,
                range_modifier: 0.98,
                penetration_power: 2.0,
                cycle_time: 0.0875,
                clip_size: 35,
                max_reserve: 90,
                reload_time: 2.45,
                draw_time: 0.95,
                automatic: true,
                pellets: 1,
                base_spread: 0.010,
                move_spread: 0.052,
                air_spread: 0.16,
                kick: KickBackParams {
                    up_base: 1.05,
                    lateral_base: 0.45,
                    up_modifier: 0.15,
                    lateral_modifier: 0.05,
                    up_max: 3.5,
                    lateral_max: 2.5,
                    direction_change: 7,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_galil.mdl",
                p_model_path: "models/p_galil.mdl",
                anim_suffix: "ak47",
                fire_sound: "weapons/galil-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/galil_clipin.wav",
                draw_sound: "weapons/galil_boltpull.wav",
            },
            Self::Famas => WeaponSpec {
                id: self,
                display_name: "Clarion 5.56",
                console_name: "famas",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::CounterTerrorist,
                price: 2250,
                kill_reward: 300,
                max_speed: 240.0,
                scoped_max_speed: 240.0,
                damage: 30.0,
                armor_ratio: 1.4,
                range_modifier: 0.96,
                penetration_power: 2.0,
                cycle_time: 0.0825,
                clip_size: 25,
                max_reserve: 90,
                reload_time: 3.3,
                draw_time: 0.95,
                automatic: true,
                pellets: 1,
                base_spread: 0.009,
                move_spread: 0.048,
                air_spread: 0.15,
                kick: KickBackParams {
                    up_base: 1.0,
                    lateral_base: 0.45,
                    up_modifier: 0.275,
                    lateral_modifier: 0.05,
                    up_max: 4.0,
                    lateral_max: 2.5,
                    direction_change: 7,
                },
                has_silencer: false,
                has_burst: true,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_famas.mdl",
                p_model_path: "models/p_famas.mdl",
                anim_suffix: "carbine",
                fire_sound: "weapons/famas-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/famas_clipin.wav",
                draw_sound: "weapons/famas_forearm.wav",
            },
            Self::Ak47 => WeaponSpec {
                id: self,
                display_name: "CV-47",
                console_name: "ak47",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Terrorist,
                price: 2500,
                kill_reward: 300,
                max_speed: 221.0,
                scoped_max_speed: 221.0,
                damage: 36.0,
                armor_ratio: 1.55,
                range_modifier: 0.98,
                penetration_power: 2.0,
                cycle_time: 0.0955,
                clip_size: 30,
                max_reserve: 90,
                reload_time: 2.45,
                draw_time: 0.95,
                automatic: true,
                pellets: 1,
                base_spread: 0.0055,
                move_spread: 0.065,
                air_spread: 0.18,
                // Exact ReGameDLL_CS AK-47 standing KickBack(1.25, 0.45, 0.225, 0.18, 5.5, 4.0, 5)
                kick: KickBackParams {
                    up_base: 1.25,
                    lateral_base: 0.45,
                    up_modifier: 0.225,
                    lateral_modifier: 0.18,
                    up_max: 5.5,
                    lateral_max: 4.0,
                    direction_change: 5,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_ak47.mdl",
                p_model_path: "models/p_ak47.mdl",
                anim_suffix: "ak47",
                fire_sound: "weapons/ak47-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/ak47_clipin.wav",
                draw_sound: "weapons/ak47_boltpull.wav",
            },
            Self::M4a1 => WeaponSpec {
                id: self,
                display_name: "Maverick M4A1 Carbine",
                console_name: "m4a1",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::CounterTerrorist,
                price: 3100,
                kill_reward: 300,
                max_speed: 230.0,
                scoped_max_speed: 230.0,
                damage: 32.0,
                armor_ratio: 1.4,
                range_modifier: 0.97,
                penetration_power: 2.0,
                cycle_time: 0.0875,
                clip_size: 30,
                max_reserve: 90,
                reload_time: 3.05,
                draw_time: 0.95,
                automatic: true,
                pellets: 1,
                base_spread: 0.005,
                move_spread: 0.055,
                air_spread: 0.16,
                // Exact ReGameDLL_CS M4A1 standing KickBack(1.0, 0.45, 0.28, 0.045, 3.75, 3.0, 7)
                kick: KickBackParams {
                    up_base: 1.0,
                    lateral_base: 0.45,
                    up_modifier: 0.28,
                    lateral_modifier: 0.045,
                    up_max: 3.75,
                    lateral_max: 3.0,
                    direction_change: 7,
                },
                has_silencer: true,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_m4a1.mdl",
                p_model_path: "models/p_m4a1.mdl",
                anim_suffix: "carbine",
                fire_sound: "weapons/m4a1_unsil-1.wav",
                silenced_sound: Some("weapons/m4a1-1.wav"),
                reload_sound: "weapons/m4a1_clipin.wav",
                draw_sound: "weapons/m4a1_deploy.wav",
            },
            Self::Sg552 => WeaponSpec {
                id: self,
                display_name: "Krieg 552",
                console_name: "sg552",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Terrorist,
                price: 3500,
                kill_reward: 300,
                max_speed: 235.0,
                scoped_max_speed: 200.0,
                damage: 33.0,
                armor_ratio: 1.4,
                range_modifier: 0.955,
                penetration_power: 2.0,
                cycle_time: 0.0825,
                clip_size: 30,
                max_reserve: 90,
                reload_time: 3.0,
                draw_time: 0.95,
                automatic: true,
                pellets: 1,
                base_spread: 0.005,
                move_spread: 0.050,
                air_spread: 0.16,
                kick: KickBackParams {
                    up_base: 1.0,
                    lateral_base: 0.45,
                    up_modifier: 0.28,
                    lateral_modifier: 0.04,
                    up_max: 4.25,
                    lateral_max: 2.5,
                    direction_change: 7,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: true,
                double_zoom: false,
                viewmodel_path: "models/v_sg552.mdl",
                p_model_path: "models/p_sg552.mdl",
                anim_suffix: "mp5",
                fire_sound: "weapons/sg552-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/sg552_clipin.wav",
                draw_sound: "weapons/sg552_boltpull.wav",
            },
            Self::Aug => WeaponSpec {
                id: self,
                display_name: "Bullpup",
                console_name: "aug",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::CounterTerrorist,
                price: 3500,
                kill_reward: 300,
                max_speed: 240.0,
                scoped_max_speed: 200.0,
                damage: 32.0,
                armor_ratio: 1.4,
                range_modifier: 0.96,
                penetration_power: 2.0,
                cycle_time: 0.0825,
                clip_size: 30,
                max_reserve: 90,
                reload_time: 3.3,
                draw_time: 0.95,
                automatic: true,
                pellets: 1,
                base_spread: 0.005,
                move_spread: 0.048,
                air_spread: 0.16,
                kick: KickBackParams {
                    up_base: 1.0,
                    lateral_base: 0.45,
                    up_modifier: 0.275,
                    lateral_modifier: 0.05,
                    up_max: 4.0,
                    lateral_max: 2.5,
                    direction_change: 7,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: true,
                double_zoom: false,
                viewmodel_path: "models/v_aug.mdl",
                p_model_path: "models/p_aug.mdl",
                anim_suffix: "carbine",
                fire_sound: "weapons/aug-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/aug_clipin.wav",
                draw_sound: "weapons/aug_forearm.wav",
            },
            Self::Scout => WeaponSpec {
                id: self,
                display_name: "Schmidt Scout",
                console_name: "scout",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Any,
                price: 2750,
                kill_reward: 300,
                max_speed: 260.0,
                scoped_max_speed: 220.0,
                damage: 75.0,
                armor_ratio: 1.7,
                range_modifier: 0.98,
                penetration_power: 2.5,
                cycle_time: 1.25,
                clip_size: 10,
                max_reserve: 90,
                reload_time: 2.0,
                draw_time: 1.0,
                automatic: false,
                pellets: 1,
                base_spread: 0.001,
                move_spread: 0.030,
                air_spread: 0.06,
                kick: KickBackParams {
                    up_base: 2.0,
                    lateral_base: 0.2,
                    up_modifier: 0.0,
                    lateral_modifier: 0.0,
                    up_max: 2.5,
                    lateral_max: 0.5,
                    direction_change: 4,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: true,
                double_zoom: true,
                viewmodel_path: "models/v_scout.mdl",
                p_model_path: "models/p_scout.mdl",
                anim_suffix: "rifle",
                fire_sound: "weapons/scout_fire-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/scout_clipin.wav",
                draw_sound: "weapons/scout_bolt.wav",
            },
            Self::Awp => WeaponSpec {
                id: self,
                display_name: "Magnum Sniper Rifle",
                console_name: "awp",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Any,
                price: 4750,
                kill_reward: 300,
                max_speed: 210.0,
                scoped_max_speed: 150.0,
                damage: 115.0,
                armor_ratio: 1.95,
                range_modifier: 0.99,
                penetration_power: 3.0,
                cycle_time: 1.45,
                clip_size: 10,
                max_reserve: 30,
                reload_time: 2.9,
                draw_time: 1.0,
                automatic: false,
                pellets: 1,
                base_spread: 0.0005,
                move_spread: 0.085,
                air_spread: 0.25,
                kick: KickBackParams {
                    up_base: 2.0,
                    lateral_base: 0.25,
                    up_modifier: 0.0,
                    lateral_modifier: 0.0,
                    up_max: 3.0,
                    lateral_max: 0.6,
                    direction_change: 4,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: true,
                double_zoom: true,
                viewmodel_path: "models/v_awp.mdl",
                p_model_path: "models/p_awp.mdl",
                anim_suffix: "rifle",
                fire_sound: "weapons/awp1.wav",
                silenced_sound: None,
                reload_sound: "weapons/awp_clipin.wav",
                draw_sound: "weapons/awp_deploy.wav",
            },
            Self::G3sg1 => WeaponSpec {
                id: self,
                display_name: "D3/AU-1",
                console_name: "g3sg1",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Terrorist,
                price: 5000,
                kill_reward: 300,
                max_speed: 210.0,
                scoped_max_speed: 150.0,
                damage: 80.0,
                armor_ratio: 1.65,
                range_modifier: 0.98,
                penetration_power: 2.5,
                cycle_time: 0.25,
                clip_size: 20,
                max_reserve: 90,
                reload_time: 3.5,
                draw_time: 1.0,
                automatic: true,
                pellets: 1,
                base_spread: 0.002,
                move_spread: 0.075,
                air_spread: 0.22,
                kick: KickBackParams {
                    up_base: 2.25,
                    lateral_base: 0.45,
                    up_modifier: 0.35,
                    lateral_modifier: 0.08,
                    up_max: 5.5,
                    lateral_max: 2.0,
                    direction_change: 4,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: true,
                double_zoom: true,
                viewmodel_path: "models/v_g3sg1.mdl",
                p_model_path: "models/p_g3sg1.mdl",
                anim_suffix: "mp5",
                fire_sound: "weapons/g3sg1-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/g3sg1_clipin.wav",
                draw_sound: "items/gunpickup2.wav",
            },
            Self::Sg550 => WeaponSpec {
                id: self,
                display_name: "Krieg 550 Commando",
                console_name: "sg550",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::CounterTerrorist,
                price: 4200,
                kill_reward: 300,
                max_speed: 210.0,
                scoped_max_speed: 150.0,
                damage: 70.0,
                armor_ratio: 1.45,
                range_modifier: 0.98,
                penetration_power: 2.5,
                cycle_time: 0.25,
                clip_size: 30,
                max_reserve: 90,
                reload_time: 3.35,
                draw_time: 1.0,
                automatic: true,
                pellets: 1,
                base_spread: 0.002,
                move_spread: 0.070,
                air_spread: 0.20,
                kick: KickBackParams {
                    up_base: 1.85,
                    lateral_base: 0.40,
                    up_modifier: 0.30,
                    lateral_modifier: 0.06,
                    up_max: 4.5,
                    lateral_max: 1.8,
                    direction_change: 5,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: true,
                double_zoom: true,
                viewmodel_path: "models/v_sg550.mdl",
                p_model_path: "models/p_sg550.mdl",
                anim_suffix: "rifle",
                fire_sound: "weapons/sg550-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/sg550_boltpull.wav",
                draw_sound: "items/gunpickup2.wav",
            },
            Self::M249 => WeaponSpec {
                id: self,
                display_name: "M249",
                console_name: "m249",
                slot: WeaponSlot::Primary,
                team: TeamRestriction::Any,
                price: 5750,
                kill_reward: 300,
                max_speed: 220.0,
                scoped_max_speed: 220.0,
                damage: 32.0,
                armor_ratio: 1.5,
                range_modifier: 0.97,
                penetration_power: 2.0,
                cycle_time: 0.10,
                clip_size: 100,
                max_reserve: 200,
                reload_time: 4.7,
                draw_time: 1.0,
                automatic: true,
                pellets: 1,
                base_spread: 0.015,
                move_spread: 0.075,
                air_spread: 0.20,
                // Exact ReGameDLL_CS M249 KickBack(1.6, 0.65, 0.35, 0.0125, 6.5, 4.0, 8)
                kick: KickBackParams {
                    up_base: 1.6,
                    lateral_base: 0.65,
                    up_modifier: 0.35,
                    lateral_modifier: 0.0125,
                    up_max: 6.5,
                    lateral_max: 4.0,
                    direction_change: 8,
                },
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_m249.mdl",
                p_model_path: "models/p_m249.mdl",
                anim_suffix: "m249",
                fire_sound: "weapons/m249-1.wav",
                silenced_sound: None,
                reload_sound: "weapons/m249_coverdown.wav",
                draw_sound: "items/gunpickup2.wav",
            },
            Self::HeGrenade => WeaponSpec {
                id: self,
                display_name: "HE Grenade",
                console_name: "hegren",
                slot: WeaponSlot::Grenade,
                team: TeamRestriction::Any,
                price: 300,
                kill_reward: 300,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 98.0,
                armor_ratio: 1.0,
                range_modifier: 1.0,
                penetration_power: 0.0,
                cycle_time: 0.9,
                clip_size: 1,
                max_reserve: 0,
                reload_time: 0.0,
                draw_time: 0.65,
                automatic: false,
                pellets: 0,
                base_spread: 0.0,
                move_spread: 0.0,
                air_spread: 0.0,
                kick: KickBackParams::ZERO,
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_hegrenade.mdl",
                p_model_path: "models/p_hegrenade.mdl",
                anim_suffix: "grenade",
                fire_sound: "weapons/pinpull.wav",
                silenced_sound: None,
                reload_sound: "",
                draw_sound: "",
            },
            Self::Flashbang => WeaponSpec {
                id: self,
                display_name: "Flashbang",
                console_name: "flash",
                slot: WeaponSlot::Grenade,
                team: TeamRestriction::Any,
                price: 200,
                kill_reward: 0,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 0.0,
                armor_ratio: 1.0,
                range_modifier: 1.0,
                penetration_power: 0.0,
                cycle_time: 0.9,
                clip_size: 1,
                max_reserve: 1,
                reload_time: 0.0,
                draw_time: 0.65,
                automatic: false,
                pellets: 0,
                base_spread: 0.0,
                move_spread: 0.0,
                air_spread: 0.0,
                kick: KickBackParams::ZERO,
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_flashbang.mdl",
                p_model_path: "models/p_flashbang.mdl",
                anim_suffix: "grenade",
                fire_sound: "weapons/pinpull.wav",
                silenced_sound: None,
                reload_sound: "",
                draw_sound: "",
            },
            Self::SmokeGrenade => WeaponSpec {
                id: self,
                display_name: "Smoke Grenade",
                console_name: "sgren",
                slot: WeaponSlot::Grenade,
                team: TeamRestriction::Any,
                price: 300,
                kill_reward: 0,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 0.0,
                armor_ratio: 1.0,
                range_modifier: 1.0,
                penetration_power: 0.0,
                cycle_time: 0.9,
                clip_size: 1,
                max_reserve: 0,
                reload_time: 0.0,
                draw_time: 0.65,
                automatic: false,
                pellets: 0,
                base_spread: 0.0,
                move_spread: 0.0,
                air_spread: 0.0,
                kick: KickBackParams::ZERO,
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_smokegrenade.mdl",
                p_model_path: "models/p_smokegrenade.mdl",
                anim_suffix: "grenade",
                fire_sound: "weapons/pinpull.wav",
                silenced_sound: None,
                reload_sound: "",
                draw_sound: "",
            },
            Self::C4 => WeaponSpec {
                id: self,
                display_name: "C4 Explosive",
                console_name: "c4",
                slot: WeaponSlot::C4,
                team: TeamRestriction::Terrorist,
                price: 0,
                kill_reward: 0,
                max_speed: 250.0,
                scoped_max_speed: 250.0,
                damage: 500.0,
                armor_ratio: 1.0,
                range_modifier: 1.0,
                penetration_power: 0.0,
                cycle_time: 0.5,
                clip_size: 0,
                max_reserve: 0,
                reload_time: 0.0,
                draw_time: 0.65,
                automatic: false,
                pellets: 0,
                base_spread: 0.0,
                move_spread: 0.0,
                air_spread: 0.0,
                kick: KickBackParams::ZERO,
                has_silencer: false,
                has_burst: false,
                shell_reload: false,
                has_scope: false,
                double_zoom: false,
                viewmodel_path: "models/v_c4.mdl",
                p_model_path: "models/p_c4.mdl",
                anim_suffix: "c4",
                fire_sound: "weapons/c4_plant.wav",
                silenced_sound: None,
                reload_sound: "",
                draw_sound: "",
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct WeaponInstance {
    pub id: WeaponId,
    pub clip: u16,
    pub reserve: u16,
    pub silenced: bool,
    pub burst_mode: bool,
}

impl WeaponInstance {
    pub fn new(id: WeaponId) -> Self {
        let spec = id.spec();
        Self {
            id,
            clip: spec.clip_size,
            reserve: spec.max_reserve,
            silenced: false,
            burst_mode: false,
        }
    }
}

/// Exact ReGameDLL_CS `CBasePlayerWeapon::KickBack` pitch/yaw recoil state step!
/// Updates `(punch_pitch, punch_yaw, recoil_dir)` in-place using CS 1.6 movement/stance multipliers.
#[allow(clippy::too_many_arguments)]
pub fn apply_regamedll_kickback(
    kick: KickBackParams,
    shots_fired: u32,
    horiz_speed: f32,
    on_ground: bool,
    crouched: bool,
    punch_pitch: &mut f32,
    punch_yaw: &mut f32,
    recoil_dir: &mut i8,
    rand_u32: u32,
) {
    // Stance multipliers matching ReGameDLL_CS per-weapon branching (air > moving > standing > crouched)
    let stance = if !on_ground {
        1.45
    } else if horiz_speed > 140.0 {
        1.20
    } else if crouched {
        0.78
    } else {
        1.0
    };

    let (kick_up, kick_lat) = if shots_fired <= 1 {
        (kick.up_base * stance, kick.lateral_base * stance)
    } else {
        (
            (kick.up_base + (shots_fired as f32) * kick.up_modifier) * stance,
            (kick.lateral_base + (shots_fired as f32) * kick.lateral_modifier) * stance,
        )
    };

    // Pitch kicks upward (negative pitch in GoldSrc) clamped at `-up_max * stance`
    let max_up = kick.up_max * stance;
    *punch_pitch -= kick_up;
    if *punch_pitch < -max_up {
        *punch_pitch = -max_up;
    }

    // Horizontal recoil walks in `recoil_dir` and flips cleanly at `lateral_max` or `1 / direction_change`
    let max_lat = kick.lateral_max * stance;
    if *recoil_dir == 0 {
        *recoil_dir = 1;
    }
    if *recoil_dir > 0 {
        *punch_yaw += kick_lat;
        if *punch_yaw > max_lat {
            *punch_yaw = max_lat;
            *recoil_dir = -1;
        }
    } else {
        *punch_yaw -= kick_lat;
        if *punch_yaw < -max_lat {
            *punch_yaw = -max_lat;
            *recoil_dir = 1;
        }
    }

    if kick.direction_change > 0 && (rand_u32 as i32 % kick.direction_change) == 0 {
        *recoil_dir = -*recoil_dir;
    }
}

/// Exact Half-Life / GoldSrc `PM_DropPunchAngle` smooth spring decay (`len -= (10 + len * 0.5) * dt`).
pub fn pm_drop_punch_angle(punch_pitch: &mut f32, punch_yaw: &mut f32, dt: f32) {
    let len = (*punch_pitch * *punch_pitch + *punch_yaw * *punch_yaw).sqrt();
    if len <= 1e-4 {
        *punch_pitch = 0.0;
        *punch_yaw = 0.0;
        return;
    }
    let next_len = (len - (10.0 + len * 0.5) * dt).max(0.0);
    let scale = next_len / len;
    *punch_pitch *= scale;
    *punch_yaw *= scale;
}

/// Compute authentic CS 1.6 final health & armor damage using ReGameDLL_CS armor ratio math.
/// Returns `(hp_damage, armor_damage)`.
pub fn compute_cs16_damage(
    base_damage: f32,
    distance: f32,
    range_modifier: f32,
    hitgroup: HitGroup,
    armor_ratio: f32,
    victim_armor: f32,
    victim_helmet: bool,
) -> (f32, f32) {
    let dist_falloff = range_modifier.powf(distance / 500.0);
    let mut dmg = base_damage * dist_falloff * hitgroup.damage_multiplier();

    if victim_armor > 0.0 && hitgroup.is_armored(victim_helmet) {
        let ratio = armor_ratio * 0.5;
        let bonus = 0.5f32;
        let new_dmg = dmg * ratio;
        let mut armor_dmg = (dmg - new_dmg) * bonus;
        if armor_dmg > victim_armor {
            armor_dmg = victim_armor;
            dmg -= armor_dmg / bonus;
        } else {
            dmg = new_dmg;
        }
        return (dmg.max(1.0), armor_dmg.max(0.0));
    }

    (dmg.max(1.0), 0.0)
}

/// The variants of a weapon's shot that change its damage or range falloff, with the retail
/// values of the game (`cs-game` `weapons/*.rs`, ReGameDLL `wpn_*.cpp`): the USP and the M4A1
/// without and with the silencer, the Famas in full auto and as the first shot of a burst.
pub const USP_SILENCED_DAMAGE: f32 = 30.0;
/// `M4A1_DAMAGE_SIL`.
pub const M4A1_SILENCED_DAMAGE: f32 = 33.0;
/// `M4A1_RANGE_MODIFER_SIL`.
pub const M4A1_SILENCED_RANGE_MODIFIER: f32 = 0.95;
/// `FAMAS_DAMAGE_BURST`: the first shot of a Famas burst; the later ones do 30.
pub const FAMAS_BURST_FIRST_DAMAGE: f32 = 34.0;
/// Seconds between the shots of a Glock burst (`m_flGlock18Shoot = time + 0.1`).
pub const GLOCK_BURST_INTERVAL: f32 = 0.1;
/// Seconds the Glock waits after the first shot of a burst (the burst mode's cycle time).
pub const GLOCK_BURST_COOLDOWN: f32 = 0.5;
/// Seconds between the shots of a Famas burst (`famas_shoot = time + 0.05`).
pub const FAMAS_BURST_INTERVAL: f32 = 0.05;
/// Seconds the Famas waits after the first shot of a burst.
pub const FAMAS_BURST_COOLDOWN: f32 = 0.55;

/// The `iDamage` and `flRangeModifier` of one shot of `id` (`spec.damage` and
/// `spec.range_modifier` unless the silencer or the burst changes them).
pub fn shot_damage_and_range(
    id: WeaponId,
    silenced: bool,
    burst_mode: bool,
    first_of_burst: bool,
) -> (f32, f32) {
    let spec = id.spec();
    match id {
        WeaponId::Usp if silenced => (USP_SILENCED_DAMAGE, spec.range_modifier),
        WeaponId::M4a1 if silenced => (M4A1_SILENCED_DAMAGE, M4A1_SILENCED_RANGE_MODIFIER),
        WeaponId::Famas if burst_mode && first_of_burst => {
            (FAMAS_BURST_FIRST_DAMAGE, spec.range_modifier)
        }
        _ => (spec.damage, spec.range_modifier),
    }
}

/// What `FireBullets3` takes from a weapon: the passes through surfaces (`iPenetration`), the
/// bullet type's penetration power and distance, and how far the shot flies (`flDistance`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BulletProfile {
    pub penetration: i32,
    pub power: i32,
    pub pen_distance: f32,
    pub max_distance: f32,
}

/// `FireBullets3`'s first `switch` (power, distance) of a bullet type.
const fn bullet(power: i32, pen_distance: f32) -> (i32, f32) {
    (power, pen_distance)
}

impl WeaponId {
    /// The bullet of the weapon in the game's `wpn_*` files: `iPenetration` (the call's
    /// argument), the bullet type's `(power, distance)` (`Player9mm` 21/800, `Player45acp`
    /// 15/500, `Player50ae` 30/1000, `Player762mm` 39/5000, `Player556mm` 35/4000,
    /// `Player338mag` 45/8000, `Player57mm` 30/2000, `Player357sig` 25/800) and the range of the
    /// shot. `None` for the knife, the grenades and the C4. The shotguns (`FireBullets`, no
    /// penetration) have one pass.
    pub fn bullet_profile(self) -> Option<BulletProfile> {
        let (penetration, (power, pen_distance), max_distance) = match self {
            Self::Glock18 => (1, bullet(21, 800.0), 8192.0),
            Self::Usp => (1, bullet(15, 500.0), 4096.0),
            Self::P228 => (1, bullet(25, 800.0), 4096.0),
            Self::Deagle => (2, bullet(30, 1000.0), 4096.0),
            Self::FiveSeven => (1, bullet(30, 2000.0), 4096.0),
            Self::Elite => (1, bullet(21, 800.0), 8192.0),
            Self::Mac10 | Self::Ump45 => (1, bullet(15, 500.0), 8192.0),
            Self::Tmp | Self::Mp5 => (1, bullet(21, 800.0), 8192.0),
            Self::P90 => (1, bullet(30, 2000.0), 8192.0),
            Self::Galil | Self::Famas | Self::M4a1 | Self::Sg552 | Self::Aug | Self::M249 => {
                (2, bullet(35, 4000.0), 8192.0)
            }
            Self::Ak47 => (2, bullet(39, 5000.0), 8192.0),
            Self::Scout | Self::G3sg1 => (3, bullet(39, 5000.0), 8192.0),
            Self::Awp => (3, bullet(45, 8000.0), 8192.0),
            Self::Sg550 => (2, bullet(35, 4000.0), 8192.0),
            Self::M3 | Self::Xm1014 => (1, bullet(21, 800.0), 3000.0),
            _ => return None,
        };
        Some(BulletProfile {
            penetration,
            power,
            pen_distance,
            max_distance,
        })
    }
}

/// What a surface does to a bullet that goes through it (the `switch` on the texture type in
/// `FireBullets3`): the factor of the penetration power (the product is truncated back to an
/// `int`) and the damage modifier it sets, if any. The same table as `cs-game`'s
/// `penetration_material`.
pub fn penetration_effect(
    material: cs_assets::materials::SurfaceMaterial,
) -> (Option<f64>, Option<f32>) {
    use cs_assets::materials::SurfaceMaterial as M;
    match material {
        M::Metal => (Some(0.15), Some(0.2)),
        M::Concrete => (Some(0.25), None),
        M::Grate => (Some(0.5), Some(0.4)),
        M::Vent => (Some(0.5), Some(0.45)),
        M::Tile => (Some(0.65), Some(0.3)),
        M::Computer => (Some(0.4), Some(0.45)),
        M::Wood => (None, Some(0.6)),
        M::Dirt | M::Slosh | M::Glass | M::Snow | M::Grass | M::Flesh => (None, None),
    }
}

/// The passes of one `FireBullets3` shot (`cbase.cpp`, as `cs-game` `bullets::fire_bullets3`): the
/// state that goes from pass to pass.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BulletState {
    /// `iPenetration`: surfaces the bullet may still go through.
    pub penetration: i32,
    /// `iPenetrationPower`, lowered by the surfaces it passed.
    pub power: i32,
    /// `flPenetrationDistance`.
    pub pen_distance: f32,
    /// `iCurrentDamage`.
    pub damage: i32,
    /// `flDamageModifier` (0.5 until a surface or a pass sets another).
    pub damage_modifier: f32,
    /// `flDistance`: what is left of the shot's range.
    pub distance: f32,
    /// `flRangeModifier`.
    pub range_modifier: f32,
}

/// What one pass that hit something does: the damage the hit target takes and where the bullet
/// goes on from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PassHit {
    /// `iCurrentDamage` at the hit (after the range falloff), the damage of `TraceAttack`.
    pub damage: i32,
    /// How far past the hit point the bullet goes on from (`vecSrc = tr.vecEndPos + vecDir *
    /// iPenetrationPower`).
    pub advance: f32,
}

impl BulletState {
    pub fn new(profile: BulletProfile, damage: f32, range_modifier: f32) -> Self {
        Self {
            penetration: profile.penetration,
            power: profile.power,
            pen_distance: profile.pen_distance,
            damage: damage as i32,
            damage_modifier: 0.5,
            distance: profile.max_distance,
            range_modifier,
        }
    }

    /// The texture of a pass lowers the power and sets the modifier (it applies even when the
    /// pass hits nothing).
    pub fn apply_material(&mut self, material: cs_assets::materials::SurfaceMaterial) {
        let (factor, modifier) = penetration_effect(material);
        if let Some(factor) = factor {
            self.power = (f64::from(self.power) * factor) as i32;
        }
        if let Some(modifier) = modifier {
            self.damage_modifier = modifier;
        }
    }

    /// A pass whose line hit something at `fraction` of the range left: the pass is used up, the
    /// damage falls with `range_modifier ^ (distance / 500)` (a `double` product truncated to
    /// `int`), too far a hit (past `flPenetrationDistance`) ends the shot, and a hit on a
    /// player (not a brush) or on the last pass sets power 42 and modifier 0.75; the range left
    /// shrinks by 0.5 (0.75 for those). The damage for the next pass is multiplied by the
    /// modifier (`float` product, truncated).
    pub fn hit(&mut self, fraction: f32, hit_is_brush: bool) -> PassHit {
        self.penetration -= 1;
        let current_distance = fraction * self.distance;
        self.damage = (f64::from(self.damage)
            * f64::from(self.range_modifier).powf(f64::from(current_distance / 500.0)))
            as i32;
        if current_distance > self.pen_distance {
            self.penetration = 0;
        }
        let distance_modifier = if !hit_is_brush || self.penetration == 0 {
            self.power = 42;
            self.damage_modifier = 0.75;
            0.75
        } else {
            0.5
        };
        let hit = PassHit {
            damage: self.damage,
            advance: self.power as f32,
        };
        self.distance = (self.distance - current_distance) * distance_modifier;
        self.damage = (self.damage as f32 * self.damage_modifier) as i32;
        hit
    }
}

/// Compute effective angular spread (radians) for a shot given movement, air state, crouching, zoom, and spray count.
pub fn compute_shot_spread(
    spec: &WeaponSpec,
    horiz_speed: f32,
    on_ground: bool,
    crouched: bool,
    zoom_level: u8,
    shots_fired: u32,
) -> f32 {
    let mut spread = spec.base_spread;
    if spec.has_scope && spec.double_zoom && zoom_level == 0 {
        spread += 0.075;
    }
    if !on_ground {
        spread += spec.air_spread;
    } else if horiz_speed > 25.0 {
        let move_factor = (horiz_speed / spec.max_speed.max(1.0)).clamp(0.0, 1.2);
        spread += spec.move_spread * move_factor;
    }
    if crouched && on_ground {
        spread *= 0.72;
    }
    if shots_fired > 0 {
        let spray = (shots_fired as f32).min(12.0) * 0.0052;
        spread += spray;
    }
    spread
}
