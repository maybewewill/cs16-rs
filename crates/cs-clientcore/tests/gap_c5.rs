//! GAP-112: the weapon extras the server packs into `weapon_data_t` reach the prediction.

use std::collections::BTreeMap;

use cs_clientcore::Frame;
use cs_clientcore::predict::{Carried, LocalState};
use cs_clientcore::weapons_predict::PredictWeaponExtras;
use cs_proto48::delta::{GoldSrcClientData, GoldSrcWeaponData};

fn frame_with(slot: GoldSrcWeaponData) -> Frame {
    let mut weapon_data = BTreeMap::new();
    weapon_data.insert(slot.m_i_id as u8, slot);
    Frame {
        sequence: 1,
        valid: true,
        clientdata: Some(GoldSrcClientData::default()),
        weapon_data,
        ..Frame::default()
    }
}

#[test]
fn gap_112_from_frame_reconciles_shots_fired_swing_and_grenade_state() {
    let ak = GoldSrcWeaponData {
        m_i_id: 28,
        m_f_in_zoom: 6,
        m_f_aimed_damage: 4.5,
        iuser1: 3,
        ..Default::default()
    };
    // Nothing carried: the extras are created from the server's packing.
    let state = LocalState::from_frame(&frame_with(ak), 1, None).expect("clientdata present");
    let ex = state.weapon_extras[&28];
    assert_eq!((ex.shots_fired, ex.swing), (6, 3));
    assert_eq!(ex.last_fire, 4.5);
    assert!(!ex.grenade_start_throw);

    // Carried prediction state is overridden by the acknowledged server values for the
    // fields the server owns, while prediction-only bookkeeping (accuracy) is kept.
    let mut carried = Carried::default();
    carried.weapon_extras.insert(
        28,
        PredictWeaponExtras {
            shots_fired: 14,
            swing: 9,
            accuracy: 0.77,
            ..PredictWeaponExtras::default()
        },
    );
    let state = LocalState::from_frame(&frame_with(ak), 1, Some(&carried)).unwrap();
    let ex = state.weapon_extras[&28];
    assert_eq!((ex.shots_fired, ex.swing), (6, 3));
    assert_eq!(ex.accuracy, 0.77);

    // A grenade whose pin is pulled (`m_flStartThrow > 0`) and released.
    let he = GoldSrcWeaponData {
        m_i_id: 4,
        fuser2: 12.0,
        fuser3: 13.0,
        ..Default::default()
    };
    let state = LocalState::from_frame(&frame_with(he), 1, None).unwrap();
    let ex = state.weapon_extras[&4];
    assert!(ex.grenade_start_throw && ex.grenade_released);
}
