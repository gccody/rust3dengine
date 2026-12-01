//! Behaviour tests of the audio system on the silent (mock) backend.

use super::*;

/// Builds a mono 16-bit PCM WAV file in memory.
pub(crate) fn wav(seconds: f32, sample_rate: u32) -> Vec<u8> {
    let samples = (seconds * sample_rate as f32) as u32;
    let data_len = samples * 2;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&sample_rate.to_le_bytes());
    b.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..samples {
        let t = i as f32 / sample_rate as f32;
        let s = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
        b.extend_from_slice(&s.to_le_bytes());
    }
    b
}

fn audio_with(clips: &[(&str, f32)]) -> Audio {
    let mut a = Audio::silent();
    for (name, secs) in clips {
        a.load_clip(name, wav(*secs, 8000)).unwrap();
    }
    a
}

fn on_bus(bus: &str) -> PlayParams {
    PlayParams {
        bus: bus.to_string(),
        ..PlayParams::default()
    }
}

#[test]
fn db_conversion() {
    assert_eq!(linear_to_db(1.0), 0.0);
    assert!((linear_to_db(0.5) + 6.0206).abs() < 1e-3);
    assert_eq!(linear_to_db(0.0), -60.0);
    assert_eq!(linear_to_db(-1.0), -60.0);
    assert_eq!(linear_to_db(f32::NAN), -60.0);
    assert!(linear_to_db(2.0) > 0.0);
    assert_eq!(db_to_linear(0.0), 1.0);
    assert!((db_to_linear(-6.0206) - 0.5).abs() < 1e-4);
    assert_eq!(db_to_linear(-60.0), 0.0);
    assert_eq!(db_to_linear(f32::NAN), 0.0);
}

#[test]
fn ramps_interpolate_in_decibels() {
    let mut r = Ramp::new(1.0);
    r.start(0.0, 1.0);
    assert_eq!(r.value(), 1.0);
    r.advance(0.5);
    // Halfway between 0 dB and -60 dB.
    assert!((r.value() - db_to_linear(-30.0)).abs() < 1e-5);
    r.advance(0.6);
    assert_eq!(r.value(), 0.0);
    assert_eq!(r.target(), 0.0);
}

#[test]
fn load_and_decode() {
    let mut a = Audio::silent();
    assert!(!a.has_device());
    a.load_clip("sfx/beep.wav", wav(0.5, 22050)).unwrap();
    assert!(a.has_clip("sfx/beep.wav"));
    assert_eq!(a.is_clip_streamed("sfx/beep.wav"), Some(false));
    let d = a.clip_duration("sfx/beep.wav").unwrap();
    assert!((d.as_secs_f64() - 0.5).abs() < 0.01, "{d:?}");
    let err = a.load_clip("bad.wav", b"not audio".to_vec()).unwrap_err();
    assert!(matches!(err, AudioError::Decode { .. }));
    assert!(!a.has_clip("bad.wav"));
    a.unload_clip("sfx/beep.wav").unwrap();
    assert!(!a.has_clip("sfx/beep.wav"));
    assert_eq!(
        a.unload_clip("sfx/beep.wav"),
        Err(AudioError::UnknownClip("sfx/beep.wav".into()))
    );
    let missing = a.load_clip_from(
        "gone.wav",
        ClipSource::File("/definitely/not/here.wav".into()),
        LoadMode::Auto,
    );
    assert!(
        matches!(missing, Err(AudioError::Decode { .. })),
        "{missing:?}"
    );
}

#[test]
fn invalid_play_requests_are_errors() {
    let mut a = audio_with(&[("beep", 0.1)]);
    assert_eq!(
        a.play("missing.wav", PlayParams::default()),
        Err(AudioError::UnknownClip("missing.wav".into()))
    );
    assert!(matches!(
        a.play("beep", on_bus("nope")),
        Err(AudioError::UnknownBus { .. })
    ));
    let nan_pos = PlayParams {
        position: Some(Vec3::new(f32::NAN, 0.0, 0.0)),
        ..PlayParams::default()
    };
    assert!(matches!(
        a.play("beep", nan_pos),
        Err(AudioError::InvalidValue { .. })
    ));
    assert_eq!(a.voice_count(), 0, "failed requests leave no voices");
}

#[test]
fn invalid_params_are_sanitized() {
    let mut a = audio_with(&[("beep", 0.1)]);
    let v = a
        .play(
            "beep",
            PlayParams {
                pitch: f32::NAN,
                volume: f32::INFINITY,
                fade_in: f32::NAN,
                doppler: f32::NAN,
                direction: Vec3::splat(f32::NAN),
                attenuation: Attenuation {
                    max_distance: -5.0,
                    ..Attenuation::default()
                },
                position: Some(Vec3::ZERO),
                ..PlayParams::default()
            },
        )
        .unwrap();
    assert!(a.is_playing(v));
    assert_eq!(a.voice_pitch(v), Some(1.0));
    assert_eq!(a.voice_volume(v), Some(1.0));
    a.update(f64::NAN);
    assert!(a.is_playing(v));
    a.set_voice_volume(v, f32::NAN);
    assert_eq!(a.voice_volume(v), Some(1.0), "NaN volume ignored");
    assert!(a.fade_voice(v, f32::NAN, 1.0).is_err());
    assert!(a.fade_voice(v, 0.5, -1.0).is_err());
    assert!(a.stop_with_fade(v, f32::INFINITY).is_err());
    assert!(a.set_voice_doppler(v, -1.0).is_err());
    assert!(a.set_voice_direction(v, Vec3::splat(f32::NAN)).is_err());
    a.set_voice_position(v, Vec3::splat(f32::NAN));
    assert_eq!(
        a.voice_position(v),
        Some(Vec3::ZERO),
        "NaN position ignored"
    );
    let flat = a.play("beep", PlayParams::default()).unwrap();
    assert_eq!(
        a.set_voice_cone(flat, Cone::default()),
        Err(AudioError::NotSpatial(flat.0))
    );
    // Finished or unknown voices are ignored.
    assert_eq!(a.set_voice_doppler(VoiceId(999), 1.0), Ok(()));
}

#[test]
fn bus_volume_multiplies_voice_volume() {
    let mut a = audio_with(&[("beep", 5.0)]);
    let config = AudioConfig {
        buses: vec![BusConfig {
            name: "footsteps".into(),
            parent: Some("sfx".into()),
            volume: 0.5,
            ..BusConfig::default()
        }],
        ..AudioConfig::default()
    };
    assert!(a.configure(&config).is_empty());
    let v = a
        .play(
            "beep",
            PlayParams {
                volume: 0.8,
                ..on_bus("footsteps")
            },
        )
        .unwrap();
    assert_eq!(a.voice_bus(v), Some("footsteps"));
    let gain = |a: &Audio| a.voice_output_gain(v).unwrap();
    assert!((gain(&a) - 0.4).abs() < 1e-6);
    a.set_bus_volume("sfx", 0.5).unwrap();
    assert!((gain(&a) - 0.2).abs() < 1e-6, "parent bus multiplies");
    a.set_master_volume(0.5);
    assert!((gain(&a) - 0.1).abs() < 1e-6, "master multiplies");
    a.set_listener_volume(0.5);
    assert!((gain(&a) - 0.05).abs() < 1e-6, "listener multiplies");
    a.set_bus_muted("sfx", true).unwrap();
    assert_eq!(gain(&a), 0.0, "muting a parent silences children");
    a.set_bus_muted("sfx", false).unwrap();
    a.set_bus_volume_db("footsteps", 0.0).unwrap();
    assert!((gain(&a) - 0.8 * 0.5 * 0.5 * 0.5).abs() < 1e-5);
}

#[test]
fn pausing_the_game_freezes_pausable_buses_at_their_position() {
    let mut a = audio_with(&[("loop", 10.0), ("click", 0.5)]);
    let game = a
        .play(
            "loop",
            PlayParams {
                looping: true,
                ..PlayParams::default()
            },
        )
        .unwrap();
    let shot = a.play("click", PlayParams::default()).unwrap();
    let menu = a
        .play(
            "loop",
            PlayParams {
                looping: true,
                ..on_bus("ui")
            },
        )
        .unwrap();
    a.update(0.25);
    let before = a.voice_playback_position(game).unwrap();
    assert!((before - 0.25).abs() < 1e-6);
    a.set_game_paused(true);
    for _ in 0..10 {
        a.update(0.25);
    }
    assert_eq!(a.voice_playback_position(game), Some(before), "frozen");
    assert!(a.is_playing(shot), "a paused one-shot does not expire");
    assert!(
        (a.voice_playback_position(menu).unwrap() - 2.75).abs() < 1e-5,
        "the ui bus keeps playing"
    );
    let state = a.state();
    let game_info = state.voices.iter().find(|v| v.id == game.0).unwrap();
    assert_eq!(game_info.state, "bus_paused");
    a.set_game_paused(false);
    a.update(0.1);
    assert!((a.voice_playback_position(game).unwrap() - (before + 0.1)).abs() < 1e-5);
    a.update(0.2);
    assert!(!a.is_playing(shot), "resumed one-shot finishes");
}

#[test]
fn stealing_picks_lowest_priority_then_oldest() {
    let mut a = audio_with(&[("beep", 5.0)]);
    a.configure(&AudioConfig {
        max_voices: 8,
        ..AudioConfig::default()
    });
    assert_eq!(a.max_voices(), MIN_VOICES);
    let priorities = [5, 1, 3, 1, 5, 2, 1, 4];
    let ids: Vec<VoiceId> = priorities
        .iter()
        .map(|p| {
            a.play(
                "beep",
                PlayParams {
                    priority: *p,
                    ..PlayParams::default()
                },
            )
            .unwrap()
        })
        .collect();
    let play = |a: &mut Audio, priority| {
        a.play(
            "beep",
            PlayParams {
                priority,
                ..PlayParams::default()
            },
        )
        .unwrap()
    };
    // The three priority-1 voices go first, oldest first.
    play(&mut a, 2);
    assert!(!a.is_playing(ids[1]));
    assert!(a.is_playing(ids[3]) && a.is_playing(ids[6]));
    play(&mut a, 2);
    assert!(!a.is_playing(ids[3]));
    play(&mut a, 2);
    assert!(!a.is_playing(ids[6]));
    // Next the oldest priority-2 voice (the pre-existing one).
    play(&mut a, 2);
    assert!(!a.is_playing(ids[5]));
    assert_eq!(a.stolen_voice_count(), 4);
    assert_eq!(a.audible_voice_count(), 8);
    // A sound weaker than everything audible plays virtually.
    let weak = play(&mut a, 0);
    assert!(a.is_playing(weak) && a.is_virtual(weak));
    assert_eq!(a.dropped_voice_count(), 1);
    assert_eq!(a.audible_voice_count(), 8);
    // A fading-out voice is stolen before anything else.
    a.stop_with_fade(ids[0], 2.0).unwrap();
    let strong = play(&mut a, -5);
    assert!(!a.is_virtual(strong), "took the stopping voice's slot");
    assert_eq!(a.voice_count(), 9, "8 audible + the virtual one");
    assert!(a.voices().contains(&ids[4]), "priority 5 survives");
}

#[test]
fn busy_scenes_never_run_out_of_voices() {
    let mut a = audio_with(&[("shot", 0.2)]);
    // Far more simultaneous spatial and plain sounds than the cap: each new
    // one steals the oldest.
    for i in 0..(MAX_VOICES * 2) {
        let params = PlayParams {
            position: (i % 2 == 0).then_some(Vec3::new(i as f32, 0.0, 0.0)),
            ..PlayParams::default()
        };
        a.play("shot", params).unwrap();
    }
    assert_eq!(a.voice_count(), MAX_VOICES);
    assert_eq!(a.stolen_voice_count(), MAX_VOICES as u64);
    assert_eq!(a.dropped_voice_count(), 0, "equal priority always steals");
    // Over a long game the backend resources are reclaimed every frame.
    for _ in 0..20 {
        a.update(0.25);
        for _ in 0..200 {
            a.play(
                "shot",
                PlayParams {
                    position: Some(Vec3::ONE),
                    ..PlayParams::default()
                },
            )
            .unwrap();
        }
        assert_eq!(a.dropped_voice_count(), 0, "resources were reclaimed");
    }
}

#[test]
fn clip_instance_limit_recycles_the_oldest() {
    let mut a = audio_with(&[("shot", 2.0)]);
    a.set_clip_max_instances("shot", 3).unwrap();
    let ids: Vec<VoiceId> = (0..5)
        .map(|_| a.play("shot", PlayParams::default()).unwrap())
        .collect();
    assert_eq!(a.clip_voice_count("shot"), 3);
    assert!(!a.is_playing(ids[0]) && !a.is_playing(ids[1]));
    assert!(ids[2..].iter().all(|v| a.is_playing(*v)));
    assert_eq!(a.recycled_voice_count(), 2);
    // A per-play limit overrides the clip's.
    a.play(
        "shot",
        PlayParams {
            max_instances: 1,
            ..PlayParams::default()
        },
    )
    .unwrap();
    assert_eq!(a.clip_voice_count("shot"), 1);
    a.set_clip_max_instances("shot", 0).unwrap();
    for _ in 0..4 {
        a.play("shot", PlayParams::default()).unwrap();
    }
    assert_eq!(a.clip_voice_count("shot"), 5, "limit removed");
    for i in 0..MAX_CLIP_LIMITS {
        a.set_clip_max_instances(&format!("clip{i}"), 1).unwrap();
    }
    assert!(a.set_clip_max_instances("one_more", 1).is_err(), "bounded");
    a.set_clip_max_instances("clip0", 2).unwrap();
    a.set_clip_max_instances("one_more", 0).unwrap();
}

#[test]
fn fades_in_out_and_stop_with_fade() {
    let mut a = audio_with(&[("pad", 10.0)]);
    let v = a
        .play(
            "pad",
            PlayParams {
                volume: 0.8,
                fade_in: 1.0,
                ..PlayParams::default()
            },
        )
        .unwrap();
    assert_eq!(a.voice_volume(v), Some(0.0));
    a.update(0.5);
    let mid = a.voice_volume(v).unwrap();
    assert!(mid > 0.0 && mid < 0.8, "{mid}");
    a.update(0.6);
    assert_eq!(a.voice_volume(v), Some(0.8));
    a.fade_voice(v, 0.2, 0.5).unwrap();
    a.update(0.5);
    assert!((a.voice_volume(v).unwrap() - 0.2).abs() < 1e-6);

    a.stop_with_fade(v, 1.0).unwrap();
    assert!(!a.is_playing(v), "stopped immediately for scripts");
    assert_eq!(a.voice_count(), 1, "but keeps its slot while fading");
    assert_eq!(a.state().voices[0].state, "stopping");
    a.fade_voice(v, 1.0, 0.0).unwrap(); // ignored while stopping
    a.update(0.6);
    assert_eq!(a.voice_count(), 1);
    a.update(0.6);
    assert_eq!(a.voice_count(), 0);
    a.stop_with_fade(v, 1.0).unwrap(); // finished voices are ignored
}

#[test]
fn one_shot_voices_finish() {
    let mut a = audio_with(&[("beep", 0.25)]);
    let v = a.play("beep", PlayParams::default()).unwrap();
    assert!(a.is_playing(v));
    assert_eq!(a.voice_clip(v), Some("beep"));
    assert_eq!(a.voice_bus(v), Some("sfx"), "default bus");
    a.update(0.1);
    assert!(a.is_playing(v));
    a.update(0.2);
    assert!(!a.is_playing(v));
    assert_eq!(a.voice_count(), 0);
}

#[test]
fn pitch_scales_duration() {
    let mut a = audio_with(&[("beep", 0.4)]);
    let v = a
        .play(
            "beep",
            PlayParams {
                pitch: 2.0,
                ..PlayParams::default()
            },
        )
        .unwrap();
    a.update(0.25);
    assert!(!a.is_playing(v), "double speed finishes in 0.2s");
}

#[test]
fn voice_pitch_changes_while_playing() {
    let mut a = audio_with(&[("beep", 0.4)]);
    let v = a.play("beep", PlayParams::default()).unwrap();
    assert_eq!(a.voice_pitch(v), Some(1.0));
    a.update(0.1);
    // 0.3 s of clip left; at double speed that is 0.15 s.
    a.set_voice_pitch(v, 2.0);
    assert_eq!(a.voice_pitch(v), Some(2.0));
    a.update(0.1);
    assert!(a.is_playing(v));
    a.update(0.1);
    assert!(!a.is_playing(v), "rescaled remaining time expired");

    let looped = a
        .play(
            "beep",
            PlayParams {
                looping: true,
                ..PlayParams::default()
            },
        )
        .unwrap();
    a.set_voice_pitch(looped, f32::NAN);
    a.set_voice_pitch(looped, -1.0);
    assert_eq!(a.voice_pitch(looped), Some(1.0), "invalid rates ignored");
    a.set_voice_pitch(looped, 100.0);
    assert_eq!(a.voice_pitch(looped), Some(MAX_PITCH));
    a.set_voice_pitch(looped, 0.001);
    assert_eq!(a.voice_pitch(looped), Some(MIN_PITCH));
    a.set_voice_pitch(VoiceId(999), 2.0); // unknown voices are ignored
    assert_eq!(a.voice_pitch(VoiceId(999)), None);
}

#[test]
fn looping_spatial_voice_lives_until_stopped() {
    let mut a = audio_with(&[("hum", 0.1)]);
    let v = a
        .play(
            "hum",
            PlayParams {
                looping: true,
                position: Some(Vec3::new(3.0, 0.0, 0.0)),
                volume: 0.5,
                ..PlayParams::default()
            },
        )
        .unwrap();
    a.update(5.0);
    assert!(a.is_playing(v));
    let pos = a.voice_playback_position(v).unwrap();
    assert!((0.0..0.1).contains(&pos), "looping wraps: {pos}");
    a.set_voice_position(v, Vec3::new(-3.0, 0.0, 1.0));
    a.set_voice_volume(v, 0.2);
    a.set_listener(Vec3::new(0.0, 1.0, 0.0), Quat::from_rotation_y(1.0));
    a.pause(v);
    assert!(a.is_paused(v));
    a.resume(v);
    a.stop(v);
    assert!(!a.is_playing(v));
    a.stop(v); // idempotent
}

#[test]
fn stop_all_and_master_volume() {
    let mut a = audio_with(&[("beep", 1.0)]);
    let ids: Vec<_> = (0..5)
        .map(|_| a.play("beep", PlayParams::default()).unwrap())
        .collect();
    assert_eq!(a.voice_count(), 5);
    assert_eq!(
        ids.iter().collect::<std::collections::HashSet<_>>().len(),
        5
    );
    a.set_master_volume(0.5);
    assert_eq!(a.master_volume(), 0.5);
    assert_eq!(a.bus_volume("master").unwrap(), 0.5);
    a.set_master_volume(-1.0);
    assert_eq!(a.master_volume(), 0.0);
    a.set_master_volume(0.5);
    a.set_listener_volume(0.5);
    assert_eq!(a.output_volume(), 0.25);
    a.set_listener_volume(f32::NAN);
    assert_eq!(a.listener_volume(), 1.0);
    a.stop_all();
    assert_eq!(a.voice_count(), 0);
}

#[test]
fn paused_voices_do_not_expire() {
    let mut a = audio_with(&[("beep", 0.1)]);
    let v = a.play("beep", PlayParams::default()).unwrap();
    a.pause(v);
    assert!(a.is_paused(v));
    a.update(1.0);
    assert!(a.is_playing(v), "paused voices are kept");
    a.resume(v);
    assert!(!a.is_paused(v));
    a.update(1.0);
    assert!(!a.is_playing(v));
}

#[test]
fn long_clips_stream_with_bounded_memory() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("music.wav");
    // Ten minutes: 9.6 MB encoded, 38 MB if it were decoded to frames.
    let seconds = 600.0;
    std::fs::write(&file, wav(seconds, 8000)).unwrap();
    let decoded_bytes = (seconds * 8000.0) as usize * size_of::<kira::Frame>();

    let mut a = Audio::silent();
    a.load_clip_from("music.wav", ClipSource::File(file.clone()), LoadMode::Auto)
        .unwrap();
    assert_eq!(a.is_clip_streamed("music.wav"), Some(true));
    let d = a.clip_duration("music.wav").unwrap().as_secs_f64();
    assert!((d - 600.0).abs() < 0.01, "{d}");
    assert_eq!(a.clip_cache_bytes(), 0, "file streams hold no data");

    let v = a.play_music("music.wav", 0.0).unwrap();
    let bound = clip::STREAM_VOICE_BYTES;
    for _ in 0..100 {
        a.update(0.1);
        assert!(a.resident_bytes() <= bound, "{}", a.resident_bytes());
    }
    assert!(a.resident_bytes() < decoded_bytes / 50);
    assert!(a.is_playing(v));
    assert!((a.voice_playback_position(v).unwrap() - 10.0).abs() < 1e-3);
    let info = &a.state().voices[0];
    assert!(info.streamed && info.persistent && info.looping);

    // The same file from memory (packed bundles) keeps only encoded bytes.
    let bytes = std::fs::read(&file).unwrap();
    let encoded = bytes.len();
    a.load_clip("packed.wav", bytes).unwrap();
    assert_eq!(a.is_clip_streamed("packed.wav"), Some(true));
    assert_eq!(a.clip_cache_bytes(), encoded);
    assert!(encoded < decoded_bytes / 3);

    // Short clips are decoded unless streaming is forced.
    a.load_clip("short.wav", wav(1.0, 8000)).unwrap();
    assert_eq!(a.is_clip_streamed("short.wav"), Some(false));
    a.load_clip_from(
        "forced.wav",
        ClipSource::Bytes(wav(1.0, 8000)),
        LoadMode::Stream,
    )
    .unwrap();
    assert_eq!(a.is_clip_streamed("forced.wav"), Some(true));
    let forced = a.play("forced.wav", PlayParams::default()).unwrap();
    a.update(0.5);
    assert!(a.is_playing(forced));
    a.update(0.6);
    assert!(!a.is_playing(forced), "streamed one-shots finish too");
    a.load_clip_from("static.wav", ClipSource::File(file), LoadMode::Static)
        .unwrap();
    assert_eq!(a.is_clip_streamed("static.wav"), Some(false));
    assert!(a.clip_cache_bytes() >= decoded_bytes);
    a.unload_clip("static.wav").unwrap();
}

#[test]
fn unused_clips_unload_but_playing_and_pinned_ones_stay() {
    let mut a = audio_with(&[("a", 2.0), ("b", 2.0), ("c", 2.0), ("d", 2.0)]);
    let playing = a.play("a", PlayParams::default()).unwrap();
    let music = a.play_music("b", 0.0).unwrap();
    a.set_clip_keep_loaded("c", true).unwrap();
    assert!(a.set_clip_keep_loaded("zzz", true).is_err());
    assert_eq!(
        a.unload_clip("a"),
        Err(AudioError::ClipInUse {
            path: "a".into(),
            voices: 1
        })
    );
    // A scene change: scene voices stop, persistent music keeps playing.
    assert_eq!(a.stop_scene_voices(), 1);
    assert!(!a.is_playing(playing));
    assert!(a.is_playing(music));
    assert_eq!(
        a.unload_unused_clips(),
        vec!["a".to_string(), "d".to_string()]
    );
    assert_eq!(a.loaded_clips(), vec!["b".to_string(), "c".to_string()]);
    // Reloading keeps the pin.
    a.load_clip("c", wav(1.0, 8000)).unwrap();
    assert!(
        a.state()
            .clips
            .iter()
            .any(|c| c.path == "c" && c.keep_loaded)
    );
}

#[test]
fn music_crossfades_and_stops() {
    let mut a = audio_with(&[("m1", 20.0), ("m2", 20.0)]);
    assert!(a.play_music("nope", 1.0).is_err());
    assert!(a.play_music("m1", -1.0).is_err());
    let first = a.play_music("m1", 0.0).unwrap();
    assert_eq!(a.music_voice(), Some(first));
    assert_eq!(a.voice_bus(first), Some("music"));
    let second = a.play_music("m2", 1.0).unwrap();
    assert!(!a.is_playing(first), "the old track fades out");
    assert_eq!(a.voice_count(), 2);
    assert_eq!(a.voice_volume(second), Some(0.0), "the new one fades in");
    a.update(1.1);
    assert_eq!(a.voice_count(), 1);
    assert_eq!(a.voice_volume(second), Some(1.0));
    a.stop_music(0.5).unwrap();
    assert_eq!(a.music_voice(), None);
    a.update(0.6);
    assert_eq!(a.voice_count(), 0);
    assert!(a.stop_music(f32::NAN).is_err());
}

#[test]
fn spatial_attenuation_cone_and_doppler() {
    let mut a = audio_with(&[("engine", 5.0)]);
    a.set_listener(Vec3::ZERO, Quat::IDENTITY);
    let far = a
        .play(
            "engine",
            PlayParams {
                looping: true,
                position: Some(Vec3::new(0.0, 0.0, -11.0)),
                attenuation: Attenuation {
                    rolloff: Rolloff::Inverse,
                    factor: 1.0,
                    min_distance: 1.0,
                    max_distance: 100.0,
                },
                ..PlayParams::default()
            },
        )
        .unwrap();
    assert!((a.voice_spatial_gain(far).unwrap() - 1.0 / 11.0).abs() < 1e-4);
    // Beyond max distance: silent.
    a.set_voice_attenuation(
        far,
        Attenuation {
            rolloff: Rolloff::Linear,
            factor: 1.0,
            min_distance: 1.0,
            max_distance: 10.0,
        },
    )
    .unwrap();
    a.update(0.0);
    assert_eq!(a.voice_spatial_gain(far), Some(0.0));
    assert_eq!(a.voice_output_gain(far), Some(0.0));

    // A cone facing away from the listener.
    let horn = a
        .play(
            "engine",
            PlayParams {
                looping: true,
                position: Some(Vec3::new(0.0, 0.0, -2.0)),
                direction: Vec3::NEG_Z,
                cone: Cone {
                    inner_angle: 60.0,
                    outer_angle: 120.0,
                    outer_volume: 0.25,
                },
                attenuation: Attenuation {
                    min_distance: 5.0,
                    ..Attenuation::default()
                },
                ..PlayParams::default()
            },
        )
        .unwrap();
    assert_eq!(a.voice_spatial_gain(horn), Some(0.25), "listener behind");
    a.set_voice_direction(horn, Vec3::Z).unwrap();
    a.update(0.0);
    assert_eq!(a.voice_spatial_gain(horn), Some(1.0), "facing the listener");

    // Doppler: a source approaching at 40 m/s sounds higher.
    let car = a
        .play(
            "engine",
            PlayParams {
                looping: true,
                pitch: 1.0,
                doppler: 1.0,
                position: Some(Vec3::new(0.0, 0.0, -80.0)),
                attenuation: Attenuation {
                    max_distance: 500.0,
                    ..Attenuation::default()
                },
                ..PlayParams::default()
            },
        )
        .unwrap();
    let mut z = -80.0;
    for _ in 0..30 {
        z += 40.0 / 60.0;
        a.set_voice_position(car, Vec3::new(0.0, 0.0, z));
        a.update(1.0 / 60.0);
    }
    let rate = a.voice_rate(car).unwrap();
    let expected = spatial::SPEED_OF_SOUND / (spatial::SPEED_OF_SOUND - 40.0);
    assert!((rate - expected).abs() < 0.01, "{rate} vs {expected}");
    assert_eq!(a.voice_pitch(car), Some(1.0), "base pitch unchanged");
    // Turning doppler off restores the pitch.
    a.set_voice_doppler(car, 0.0).unwrap();
    a.update(1.0 / 60.0);
    assert_eq!(a.voice_rate(car), Some(1.0));

    // The listener's velocity comes from its motion.
    let mut x = 0.0;
    for _ in 0..30 {
        x += 0.1;
        a.set_listener(Vec3::new(x, 0.0, 0.0), Quat::IDENTITY);
        a.update(0.05);
    }
    assert!((a.listener_velocity().x - 2.0).abs() < 0.05);
}

#[test]
fn configure_builds_project_buses_and_reports_problems() {
    let mut a = Audio::silent();
    let bus = |name: &str, parent: Option<&str>| BusConfig {
        name: name.into(),
        parent: parent.map(str::to_string),
        ..BusConfig::default()
    };
    let config = AudioConfig {
        max_voices: 10_000,
        stream_min_seconds: f64::NAN,
        buses: vec![
            // Declared before its parent: resolved by dependency order.
            bus("steps", Some("ambience")),
            BusConfig {
                volume: 0.5,
                pausable: Some(false),
                delay_time: 1.0,
                effects: vec![
                    EffectConfig {
                        kind: "reverb".into(),
                        params: [("mix".to_string(), 0.6), ("size".to_string(), 1.0)]
                            .into_iter()
                            .collect(),
                    },
                    EffectConfig {
                        kind: "flanger".into(),
                        params: Default::default(),
                    },
                ],
                ..bus("ambience", None)
            },
            bus("orphan", Some("missing")),
            bus("loop_a", Some("loop_b")),
            bus("loop_b", Some("loop_a")),
            bus("Bad Name", None),
            bus("ambience", None),
            BusConfig {
                volume: f32::NAN,
                pausable: Some(true),
                ..bus("ui", None)
            },
            BusConfig {
                pausable: Some(true),
                ..bus("master", None)
            },
            BusConfig {
                delay_time: 100.0,
                ..bus("echo", None)
            },
        ],
    };
    let warnings = a.configure(&config);
    let has = |needle: &str| warnings.iter().any(|w| w.contains(needle));
    assert!(has("max_voices"), "{warnings:?}");
    assert!(has("stream_min_seconds"));
    assert!(has("`orphan`: parent `missing`"));
    assert!(has("cycle"));
    assert!(has("Bad Name"));
    assert!(has("declared twice"));
    assert!(has("flanger"));
    assert!(has("size"));
    assert!(has("`ui`"));
    assert!(has("master bus cannot pause"));
    assert!(has("delay_time 100"));
    assert_eq!(a.max_voices(), MAX_VOICES);

    let state = a.state();
    let info = |n: &str| state.buses.iter().find(|b| b.name == n).unwrap();
    assert_eq!(info("steps").parent.as_deref(), Some("ambience"));
    assert_eq!(info("ambience").parent.as_deref(), Some("master"));
    assert_eq!(info("orphan").parent.as_deref(), Some("master"));
    assert_eq!(info("loop_a").parent.as_deref(), Some("master"));
    assert_eq!(info("ambience").volume, 0.5);
    assert!(!info("ambience").pausable);
    assert_eq!(info("ambience").delay_time, 1.0);
    assert_eq!(info("ambience").effects["reverb"]["mix"], 0.6);
    assert!(info("ui").pausable, "built-ins can be made pausable");
    assert!(info("steps").pausable, "project buses pause by default");
    assert!(!a.has_bus("Bad Name"));
    assert!(!info("master").pausable);
    assert_eq!(info("echo").delay_time, 4.0);

    // While sounds play, configuration updates buses in place.
    a.load_clip("beep", wav(5.0, 8000)).unwrap();
    let v = a.play("beep", on_bus("steps")).unwrap();
    let warnings = a.configure(&AudioConfig {
        buses: vec![
            BusConfig {
                volume: 0.25,
                ..bus("steps", Some("ambience"))
            },
            bus("late", Some("steps")),
        ],
        ..AudioConfig::default()
    });
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(a.is_playing(v), "voices survive reconfiguration");
    assert_eq!(a.bus_volume("steps").unwrap(), 0.25);
    assert!(a.has_bus("late"));
}

#[test]
fn bus_limit_is_enforced() {
    let mut a = Audio::silent();
    let buses = (0..MAX_BUSES)
        .map(|i| BusConfig {
            name: format!("bus_{i}"),
            ..BusConfig::default()
        })
        .collect();
    let warnings = a.configure(&AudioConfig {
        buses,
        ..AudioConfig::default()
    });
    assert_eq!(a.bus_names().len(), MAX_BUSES);
    assert!(
        warnings.iter().any(|w| w.contains("at most")),
        "{warnings:?}"
    );
}

#[test]
fn state_snapshot_serializes() {
    let mut a = audio_with(&[("beep", 1.0)]);
    a.add_bus_effect("sfx", "low_pass").unwrap();
    let v = a
        .play(
            "beep",
            PlayParams {
                position: Some(Vec3::new(2.0, 0.0, 0.0)),
                owner: Some(42),
                ..PlayParams::default()
            },
        )
        .unwrap();
    a.set_voice_owner(v, Some(7));
    let json = serde_json::to_value(a.state()).unwrap();
    assert_eq!(json["device"], false);
    assert_eq!(json["voices"][0]["owner"], 7);
    assert_eq!(json["voices"][0]["virtual"], false);
    assert_eq!(json["voices"][0]["bus"], "sfx");
    assert_eq!(json["voices"][0]["world_position"][0], 2.0);
    assert!(json["buses"][2]["effects"]["low_pass"]["cutoff"].is_number());
    assert_eq!(json["clips"][0]["path"], "beep");
}
