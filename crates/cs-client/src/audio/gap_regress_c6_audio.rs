//! C6 fix-round regression test for GAP-220 (`AudioEngine::sync_menu_music`).

use super::*;

#[test]
fn gap_220_audio_engine_sync_menu_music_loops_in_menu_and_stops_on_map_start() {
    let mut files = HashMap::new();
    files.insert("media/gamestartup.mp3".to_string(), vec![0u8; 4]);
    let vfs = Vfs::from_memory(files);

    let (mut engine, _offline) = AudioEngine::new_offline();
    assert!(
        engine.music.current_path().is_none(),
        "fresh AudioEngine must have no active music track"
    );

    // 1. In main menu with MP3Volume > 0 and bgmvolume = 0 (`bgm_enabled = false`):
    //    `AudioEngine::sync_menu_music` must start looping `media/gamestartup.mp3` at MP3Volume.
    engine.sync_menu_music(Some(&vfs), true, 0.8, false, 2.0, 0.01);
    assert_eq!(
        engine.music.current_path(),
        Some("media/gamestartup.mp3"),
        "menu music must select media/gamestartup.mp3 when MP3Volume > 0 even with bgmvolume = 0"
    );
    assert!(
        (engine.music.effective_volume() - 0.8).abs() < 1e-4,
        "menu music volume must follow MP3Volume=0.8, got {}",
        engine.music.effective_volume()
    );

    // Subsequent menu frames keep `gamestartup.mp3` active (looping) without dropping it.
    engine.sync_menu_music(Some(&vfs), true, 0.8, false, 2.0, 0.016);
    assert_eq!(
        engine.music.current_path(),
        Some("media/gamestartup.mp3"),
        "menu music must stay active across menu frames"
    );

    // 2. Setting MP3Volume = 0 (with 0 fade) stops menu music.
    engine.sync_menu_music(Some(&vfs), true, 0.0, false, 0.0, 0.016);
    assert!(
        engine.music.current_path().is_none(),
        "MP3Volume = 0 must stop menu music"
    );

    // 3. Restoring MP3Volume > 0 in menu resumes `media/gamestartup.mp3`.
    engine.sync_menu_music(Some(&vfs), true, 0.6, false, 2.0, 0.016);
    assert_eq!(
        engine.music.current_path(),
        Some("media/gamestartup.mp3"),
        "raising MP3Volume > 0 in menu must resume media/gamestartup.mp3"
    );
    assert!((engine.music.effective_volume() - 0.6).abs() < 1e-4);

    // 4. Joining/starting a map (`should_play = false`) stops menu music immediately.
    engine.sync_menu_music(Some(&vfs), false, 0.6, false, 2.0, 0.016);
    assert!(
        engine.music.current_path().is_none(),
        "leaving menu (map start) must stop gamestartup.mp3 immediately"
    );
    assert!(
        engine.music_player.is_none(),
        "music_player must be cleared when menu music stops"
    );
}
