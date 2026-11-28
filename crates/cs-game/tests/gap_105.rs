//! GAP-105: the legacy `cs-sim` weapon table agrees with the game's tables and constants (the
//! dependency runs the other way, `cs-game` uses `cs-sim`, so the check lives here).

use cs_game::weapons::info::{self, WeaponId as G};
use cs_game::weapons::{pistols as p, rifles as r, shotguns as sg, smgs as s, snipers as sn};
use cs_sim::weapons::WeaponId as S;

/// The damage and range modifier of each weapon the game fires, from its own constants.
fn game_shot(id: S) -> Option<(f32, f32)> {
    Some(match id {
        S::Glock18 => (
            cs_game::weapons::core::GLOCK18_DAMAGE,
            p::GLOCK18_RANGE_MODIFIER,
        ),
        S::Usp => (p::USP_DAMAGE, p::USP_RANGE_MODIFIER),
        S::P228 => (p::P228_DAMAGE, p::P228_RANGE_MODIFIER),
        S::Deagle => (p::DEAGLE_DAMAGE, p::DEAGLE_RANGE_MODIFIER),
        S::FiveSeven => (p::FIVESEVEN_DAMAGE, p::FIVESEVEN_RANGE_MODIFIER),
        S::Elite => (p::ELITE_DAMAGE, p::ELITE_RANGE_MODIFIER),
        S::Mac10 => (s::MAC10_DAMAGE, s::MAC10_RANGE_MODIFER),
        S::Tmp => (s::TMP_DAMAGE, s::TMP_RANGE_MODIFER),
        S::Mp5 => (s::MP5N_DAMAGE, s::MP5N_RANGE_MODIFER),
        S::Ump45 => (s::UMP45_DAMAGE, s::UMP45_RANGE_MODIFER),
        S::P90 => (s::P90_DAMAGE, s::P90_RANGE_MODIFER),
        S::Galil => (r::GALIL_DAMAGE, r::GALIL_RANGE_MODIFER),
        S::Famas => (r::FAMAS_DAMAGE, r::FAMAS_RANGE_MODIFER),
        S::Ak47 => (r::AK47_DAMAGE, r::AK47_RANGE_MODIFER),
        S::M4a1 => (r::M4A1_DAMAGE, r::M4A1_RANGE_MODIFER),
        S::Sg552 => (r::SG552_DAMAGE, r::SG552_RANGE_MODIFER),
        S::Aug => (r::AUG_DAMAGE, r::AUG_RANGE_MODIFER),
        S::M249 => (r::M249_DAMAGE, r::M249_RANGE_MODIFER),
        S::Scout => (sn::SCOUT_DAMAGE, sn::SCOUT_RANGE_MODIFER),
        S::Awp => (sn::AWP_DAMAGE, sn::AWP_RANGE_MODIFER),
        S::G3sg1 => (sn::G3SG1_DAMAGE, sn::G3SG1_RANGE_MODIFER),
        S::Sg550 => (sn::SG550_DAMAGE, sn::SG550_RANGE_MODIFER),
        // The shotguns' vanilla `FireBullets` has no range modifier: only the damage is compared.
        S::M3 => (sg::M3_DAMAGE, f32::NAN),
        S::Xm1014 => (sg::XM1014_DAMAGE, f32::NAN),
        _ => return None,
    })
}

/// The game's id of each gun of the legacy table.
fn game_id(id: S) -> G {
    match id {
        S::Glock18 => G::Glock18,
        S::Usp => G::Usp,
        S::P228 => G::P228,
        S::Deagle => G::Deagle,
        S::FiveSeven => G::FiveSeven,
        S::Elite => G::Elite,
        S::M3 => G::M3,
        S::Xm1014 => G::Xm1014,
        S::Mac10 => G::Mac10,
        S::Tmp => G::Tmp,
        S::Mp5 => G::Mp5n,
        S::Ump45 => G::Ump45,
        S::P90 => G::P90,
        S::Galil => G::Galil,
        S::Famas => G::Famas,
        S::Ak47 => G::Ak47,
        S::M4a1 => G::M4a1,
        S::Sg552 => G::Sg552,
        S::Aug => G::Aug,
        S::Scout => G::Scout,
        S::Awp => G::Awp,
        S::G3sg1 => G::G3sg1,
        S::Sg550 => G::Sg550,
        S::M249 => G::M249,
        other => panic!("not a gun: {other:?}"),
    }
}

/// Every gun of the legacy `cs-sim` table has the price, clip, reserve, damage and range
/// modifier of the game (GAP-105: FiveSeven 25 and XM1014 22 were the differences).
#[test]
fn gap_105_sim_weapon_table_matches_the_game() {
    let mut checked = 0;
    for &id in S::ALL_BUYABLE.iter().filter(|w| !w.is_grenade()) {
        let spec = id.spec();
        let game = info::weapon_info(game_id(id)).unwrap_or_else(|| panic!("{id:?} has no row"));
        assert_eq!(spec.price, game.cost, "{id:?} price");
        assert_eq!(i32::from(spec.clip_size), game.gun_clip_size, "{id:?} clip");
        assert_eq!(
            i32::from(spec.max_reserve),
            game.max_rounds,
            "{id:?} reserve"
        );
        let (damage, range) = game_shot(id).unwrap_or_else(|| panic!("{id:?} has no shot"));
        assert_eq!(spec.damage, damage, "{id:?} damage");
        if !range.is_nan() {
            assert_eq!(spec.range_modifier, range, "{id:?} range modifier");
        }
        checked += 1;
    }
    assert_eq!(checked, 24);
}

/// The knife: 15 swing, 65 stab (cs-game `knife.rs`), and the silenced and burst values of
/// the simulator are the game's constants.
#[test]
fn gap_105_sim_knife_silencer_and_burst_constants_match_the_game() {
    use cs_game::weapons::knife::{
        KNIFE_BACKSTAB_MULTIPLIER, KNIFE_STAB_DAMAGE, KNIFE_SWING_DAMAGE,
    };
    assert_eq!(S::Knife.spec().damage, KNIFE_SWING_DAMAGE);
    assert_eq!(KNIFE_STAB_DAMAGE * KNIFE_BACKSTAB_MULTIPLIER, 195.0);
    assert_eq!(cs_sim::weapons::USP_SILENCED_DAMAGE, p::USP_DAMAGE_SIL);
    assert_eq!(cs_sim::weapons::M4A1_SILENCED_DAMAGE, r::M4A1_DAMAGE_SIL);
    assert_eq!(
        cs_sim::weapons::M4A1_SILENCED_RANGE_MODIFIER,
        r::M4A1_RANGE_MODIFER_SIL
    );
    assert_eq!(
        cs_sim::weapons::FAMAS_BURST_FIRST_DAMAGE,
        r::FAMAS_DAMAGE_BURST
    );
}
