use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use deckpad_core::config::AppConfig;
use deckpad_core::library::SoundLibrary;
use deckpad_core::sound::{RoutingTarget, SoundEdit, SoundEntry, SoundId};
use deckpad_daemon::remote_control::handle_request;
use deckpad_daemon::state::{DaemonState, PlayStatus};

static NEXT_WAV: AtomicU64 = AtomicU64::new(0);

fn temp_wav(samples: &[f32], sample_rate: u32, channels: u16) -> PathBuf {
    let data_len = (samples.len() * 2) as u32;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * u32::from(channels) * 2).to_le_bytes());
    bytes.extend_from_slice(&(channels * 2).to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for &sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    let path = std::env::temp_dir().join(format!(
        "deckpad-daemon-it-{}-{}-{}.wav",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        NEXT_WAV.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&path, bytes).expect("write temp wav");
    path
}

fn tone_wav(seconds: f32) -> PathBuf {
    let frames = (48_000.0 * seconds) as usize;
    let mut samples = Vec::with_capacity(frames * 2);
    for _ in 0..frames {
        samples.push(0.25);
        samples.push(-0.25);
    }
    temp_wav(&samples, 48_000, 2)
}

fn state_with_sound(path: PathBuf, edit: SoundEdit) -> DaemonState {
    DaemonState::with_library(
        AppConfig::default(),
        vec![SoundEntry {
            id: SoundId::new(),
            index: 1,
            title: "tone".into(),
            path,
            duration_ms: None,
            hotkey: None,
            category_id: None,
            edit,
        }],
        Vec::new(),
    )
}

fn render_speakers(state: &DaemonState, frames: usize) -> (Vec<f32>, Vec<f32>) {
    let mut engine = state.playback_engine.lock().expect("engine lock");
    let channels = engine.config().channels as usize;
    let samples = frames * channels;
    let mic_in = vec![0.0_f32; samples];
    let mut mic_out = vec![0.0_f32; samples];
    let mut speaker_out = vec![0.0_f32; samples];
    assert_eq!(
        engine.render_block(&mic_in, &mut mic_out, &mut speaker_out),
        frames
    );
    (mic_out, speaker_out)
}

#[test]
fn decodes_real_wav_plays_and_syncs_transport() {
    let wav = tone_wav(0.25);
    let mut state = state_with_sound(
        wav.clone(),
        SoundEdit {
            gain_db: -6.0206,
            ..SoundEdit::default()
        },
    );

    assert!(state.play_sound_index(1, Some(RoutingTarget::SpeakersOnly)));
    assert_eq!(state.playback.status, PlayStatus::Playing);
    assert_eq!(state.playback.duration_ms, 250);
    assert_eq!(state.routing, RoutingTarget::SpeakersOnly);
    {
        let engine = state.playback_engine.lock().unwrap();
        assert_eq!(engine.status(), deckpad_audio::PlaybackStatus::Playing);
        assert_eq!(engine.active_voice_count(), 1);
        assert_eq!(engine.config().sample_rate, 48_000);
        assert_eq!(engine.config().channels, 2);
        assert_eq!(
            engine.current_routing(),
            Some(RoutingTarget::SpeakersOnly)
        );
    }

    // Real audio samples are rendered, with the entry's -6.02 dB gain applied.
    let (_mic_out, speaker_out) = render_speakers(&state, 480);
    let peak = speaker_out
        .iter()
        .fold(0.0_f32, |max, &sample| max.max(sample.abs()));
    assert!((peak - 0.125).abs() < 0.01, "speaker peak = {peak}");
    assert!(speaker_out.iter().all(|&sample| sample.abs() > 0.1));

    // Repeated triggers reuse the cached decoded clip and stay audible.
    assert!(state.play_sound_index(1, Some(RoutingTarget::SpeakersOnly)));
    let (_, speaker_out) = render_speakers(&state, 64);
    assert!(speaker_out.iter().any(|&sample| sample.abs() > 0.1));

    state.seek_to_ms(100);
    assert_eq!(state.playback.position_ms, 100);
    assert_eq!(state.playback_engine.lock().unwrap().position_ms(), 100);

    assert!(state.toggle_pause());
    assert_eq!(state.playback.status, PlayStatus::Paused);
    assert_eq!(
        state.playback_engine.lock().unwrap().status(),
        deckpad_audio::PlaybackStatus::Paused
    );
    assert!(state.toggle_pause());
    assert_eq!(state.playback.status, PlayStatus::Playing);
    assert_eq!(
        state.playback_engine.lock().unwrap().status(),
        deckpad_audio::PlaybackStatus::Playing
    );

    state.set_master_volume_percent(50);
    assert!((state.playback_engine.lock().unwrap().config().monitor_volume - 0.5).abs() < 1e-6);
    state.set_master_volume_db(-6.0206);
    assert_eq!(state.master_volume, 50);
    assert!((state.playback_engine.lock().unwrap().config().monitor_volume - 0.5).abs() < 1e-6);

    state.set_mic_muted(true);
    assert!(state.mic_muted);
    assert!(state.playback_engine.lock().unwrap().config().block_voice);
    state.set_mic_muted(false);
    assert!(!state.playback_engine.lock().unwrap().config().block_voice);

    state.stop_playback();
    assert_eq!(state.playback.status, PlayStatus::Stopped);
    let engine = state.playback_engine.lock().unwrap();
    assert_eq!(engine.status(), deckpad_audio::PlaybackStatus::Stopped);
    assert_eq!(engine.active_voice_count(), 0);
    drop(engine);

    let _ = fs::remove_file(&wav);
}

#[test]
fn remote_control_commands_drive_real_playback_engine() {
    let wav = tone_wav(0.25);
    let mut state = state_with_sound(wav.clone(), SoundEdit::default());

    assert_eq!(handle_request(&mut state, "DoPlaySound(1)"), "R-200");
    assert_eq!(state.playback.status, PlayStatus::Playing);
    {
        let engine = state.playback_engine.lock().unwrap();
        assert_eq!(engine.status(), deckpad_audio::PlaybackStatus::Playing);
        assert_eq!(engine.active_voice_count(), 1);
        assert_eq!(
            engine.current_routing(),
            Some(RoutingTarget::MicAndSpeakers)
        );
    }
    let (mic_out, speaker_out) = render_speakers(&state, 240);
    assert!(speaker_out.iter().any(|&sample| sample.abs() > 0.2));
    assert!(!mic_out.is_empty());

    assert_eq!(handle_request(&mut state, "DoSeekMs(100)"), "R-200");
    assert_eq!(state.playback_engine.lock().unwrap().position_ms(), 100);
    assert_eq!(handle_request(&mut state, "DoTogglePause()"), "R-200");
    assert_eq!(
        state.playback_engine.lock().unwrap().status(),
        deckpad_audio::PlaybackStatus::Paused
    );
    assert_eq!(handle_request(&mut state, "DoTogglePause()"), "R-200");
    assert_eq!(
        state.playback_engine.lock().unwrap().status(),
        deckpad_audio::PlaybackStatus::Playing
    );
    assert_eq!(handle_request(&mut state, "SetVolume(42)"), "R-200");
    assert!((state.playback_engine.lock().unwrap().config().monitor_volume - 0.42).abs() < 1e-6);
    assert_eq!(handle_request(&mut state, "DoToggleMute()"), "R-200");
    assert!(state.playback_engine.lock().unwrap().config().block_voice);
    assert_eq!(handle_request(&mut state, "DoStopSound()"), "R-200");
    assert_eq!(
        state.playback_engine.lock().unwrap().status(),
        deckpad_audio::PlaybackStatus::Stopped
    );
    assert_eq!(state.playback_engine.lock().unwrap().active_voice_count(), 0);

    let _ = fs::remove_file(&wav);
}

#[test]
fn loads_full_featured_spl_fixture_into_daemon_state() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("tests")
        .join("fixtures")
        .join("full-featured.spl");
    let library = SoundLibrary::load_spl_file(&path).expect("load fixture spl");
    let state = DaemonState::with_library(
        AppConfig::default(),
        library.sounds,
        library.categories,
    );

    assert_eq!(state.sounds.len(), 3);
    assert_eq!(
        state
            .sounds
            .iter()
            .map(|sound| (sound.index, sound.title.as_str()))
            .collect::<Vec<_>>(),
        vec![(1, "intro"), (2, "outro"), (3, "Deckpad - Gamma")]
    );
    assert_eq!(
        state
            .categories
            .iter()
            .map(|category| category.name.as_str())
            .collect::<Vec<_>>(),
        vec!["My Sounds", "Effects"]
    );

    // Fixture paths do not exist on disk, so playback stays state-only without engine voices.
    let mut state = state;
    assert!(state.play_sound_index(1, None));
    assert_eq!(state.playback.status, PlayStatus::Playing);
    let engine = state.playback_engine.lock().unwrap();
    assert_eq!(engine.status(), deckpad_audio::PlaybackStatus::Stopped);
    assert_eq!(engine.active_voice_count(), 0);
}
