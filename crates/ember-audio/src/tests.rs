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
    // The three priority-1 voices lose their slots first, oldest first; they
    // become virtual (still tracked), not stopped.
    play(&mut a, 2);
    assert!(a.is_virtual(ids[1]) && a.is_playing(ids[1]));
    assert!(!a.is_virtual(ids[3]) && !a.is_virtual(ids[6]));
    play(&mut a, 2);
    assert!(a.is_virtual(ids[3]));
    play(&mut a, 2);
    assert!(a.is_virtual(ids[6]));
    // Next the oldest priority-2 voice (the pre-existing one).
    play(&mut a, 2);
    assert!(a.is_virtual(ids[5]));
    assert_eq!(a.stolen_voice_count(), 4);
    assert_eq!(a.audible_voice_count(), 8);
    // A sound weaker than everything audible starts virtual.
    let weak = play(&mut a, 0);
    assert!(a.is_playing(weak) && a.is_virtual(weak));
    assert_eq!(a.dropped_voice_count(), 1);
    assert_eq!(a.audible_voice_count(), 8);
}

#[test]
fn quieter_voices_lose_at_equal_priority() {
    let mut a = audio_with(&[("beep", 5.0)]);
    a.configure(&AudioConfig {
        max_voices: 8,
        ..AudioConfig::default()
    });
    let loud: Vec<VoiceId> = (0..7)
        .map(|_| a.play("beep", PlayParams::default()).unwrap())
        .collect();
    let quiet = a
        .play(
            "beep",
            PlayParams {
                volume: 0.1,
                ..PlayParams::default()
            },
        )
        .unwrap();
    let newcomer = a.play("beep", PlayParams::default()).unwrap();
    assert!(
        a.is_virtual(quiet),
        "the quietest equal-priority voice goes"
    );
    assert!(!a.is_virtual(newcomer));
    assert!(loud.iter().all(|v| !a.is_virtual(*v)));
    // A newcomer quieter than everything audible does not steal.
    let whisper = a
        .play(
            "beep",
            PlayParams {
                volume: 0.05,
                ..PlayParams::default()
            },
        )
        .unwrap();
    assert!(a.is_virtual(whisper));
}

#[test]
fn fading_out_voices_keep_their_priority() {
    let mut a = audio_with(&[("beep", 5.0), ("music", 30.0)]);
    a.configure(&AudioConfig {
        max_voices: 8,
        ..AudioConfig::default()
    });
    let music = a.play_music("music", 0.0).unwrap();
    for _ in 0..7 {
        a.play(
            "beep",
            PlayParams {
                looping: true,
                priority: 950,
                ..PlayParams::default()
            },
        )
        .unwrap();
    }
    a.stop_music(5.0).unwrap();
    // A trivial sound must not cut a priority-900 crossfade.
    let junk = a
        .play(
            "beep",
            PlayParams {
                priority: -1000,
                ..PlayParams::default()
            },
        )
        .unwrap();
    assert!(a.is_virtual(junk));
    assert!(a.voices().contains(&music), "the fade continues");
    a.update(1.0);
    assert!(a.voices().contains(&music));
    // An equally important sound takes the fading voice's slot.
    let next = a.play_music("beep", 0.0).unwrap();
    assert!(!a.is_virtual(next));
    assert!(!a.voices().contains(&music), "stopped, not virtualized");
}

#[test]
fn stolen_loops_come_back_when_slots_free() {
    let mut a = audio_with(&[("amb", 4.0), ("shot", 0.3)]);
    a.configure(&AudioConfig {
        max_voices: 8,
        ..AudioConfig::default()
    });
    let amb = a
        .play(
            "amb",
            PlayParams {
                looping: true,
                ..PlayParams::default()
            },
        )
        .unwrap();
    a.update(0.5);
    // A burst of more important gunshots takes every slot.
    for _ in 0..20 {
        a.play(
            "shot",
            PlayParams {
                priority: 10,
                ..PlayParams::default()
            },
        )
        .unwrap();
    }
    assert!(a.is_virtual(amb) && a.is_playing(amb), "silent but alive");
    a.update(0.1);
    let pos = a.voice_playback_position(amb).unwrap();
    assert!((pos - 0.6).abs() < 1e-6, "virtual voices keep time: {pos}");
    // The shots end; the ambience is promoted and resumes where it is.
    a.update(0.3);
    assert!(!a.is_virtual(amb), "promoted");
    assert!(a.promoted_voice_count() >= 1);
    assert!((a.voice_playback_position(amb).unwrap() - 0.9).abs() < 1e-6);
}

#[test]
fn inaudible_voices_give_up_their_slots() {
    let mut a = audio_with(&[("hum", 4.0)]);
    a.configure(&AudioConfig {
        max_voices: 8,
        ..AudioConfig::default()
    });
    let far = |x: f32| PlayParams {
        looping: true,
        position: Some(Vec3::new(x, 0.0, 0.0)),
        attenuation: Attenuation {
            max_distance: 20.0,
            ..Attenuation::default()
        },
        ..PlayParams::default()
    };
    let distant: Vec<VoiceId> = (0..20)
        .map(|i| a.play("hum", far(30.0 + i as f32)).unwrap())
        .collect();
    assert!(
        distant.iter().all(|v| a.is_virtual(*v)),
        "beyond max distance"
    );
    assert_eq!(a.audible_voice_count(), 0);
    assert_eq!(a.dropped_voice_count(), 0, "not a shortage");
    // Walking up to one makes it audible again.
    a.set_voice_position(distant[0], Vec3::new(5.0, 0.0, 0.0));
    a.update(0.1);
    assert!(!a.is_virtual(distant[0]));
    // ...and walking away culls it.
    a.set_voice_position(distant[0], Vec3::new(50.0, 0.0, 0.0));
    a.update(0.1);
    assert!(a.is_virtual(distant[0]));
    // Muting a bus culls its voices; unmuting brings them back.
    let near = a.play("hum", far(2.0)).unwrap();
    assert!(!a.is_virtual(near));
    a.set_bus_muted("sfx", true).unwrap();
    a.update(0.1);
    assert!(a.is_virtual(near));
    a.set_bus_muted("sfx", false).unwrap();
    a.update(0.1);
    assert!(!a.is_virtual(near));
}

#[test]
fn virtual_voices_are_capped() {
    let mut a = audio_with(&[("hum", 4.0)]);
    a.configure(&AudioConfig {
        max_voices: 8,
        ..AudioConfig::default()
    });
    let looped = |priority| PlayParams {
        looping: true,
        priority,
        ..PlayParams::default()
    };
    for _ in 0..8 {
        a.play("hum", looped(100)).unwrap();
    }
    for _ in 0..24 {
        a.play("hum", looped(10)).unwrap();
    }
    assert_eq!(a.voice_count(), a.voice_cap());
    let start = std::time::Instant::now();
    // A runaway script: less important than everything alive is refused.
    for _ in 0..1000 {
        assert_eq!(
            a.play("hum", looped(0)),
            Err(AudioError::VoiceLimit { limit: 32 })
        );
    }
    assert_eq!(a.voice_count(), a.voice_cap());
    assert_eq!(a.refused_voice_count(), 1000);
    // Equal or higher priority replaces the weakest silent voice instead (a
    // burst of shots replaces the shots it already silenced).
    let same = a.play("hum", looped(10)).unwrap();
    let vip = a.play("hum", looped(50)).unwrap();
    assert!(a.is_playing(same) && a.is_playing(vip));
    assert_eq!(a.voice_count(), a.voice_cap());
    for _ in 0..60 {
        a.update(1.0 / 60.0);
    }
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "bounded cost: {:?}",
        start.elapsed()
    );
}

#[test]
fn a_damaged_tail_still_loads() {
    // The header promises 0.2 s more than the data holds: the full decode
    // may reject it, the validated stream plays what is there.
    let mut a = Audio::silent();
    let mut bytes = wav(2.0, 8000);
    bytes.truncate(bytes.len() - 3200);
    a.load_clip("tail", bytes).unwrap();
    let v = a.play("tail", PlayParams::default()).unwrap();
    assert!(a.is_playing(v));
}

#[test]
fn stopping_a_paused_voice_never_leaks() {
    let mut a = audio_with(&[("loop", 1.0), ("beep", 1.0)]);
    let v = a
        .play(
            "loop",
            PlayParams {
                looping: true,
                ..PlayParams::default()
            },
        )
        .unwrap();
    a.pause(v);
    a.stop_with_fade(v, 0.5).unwrap();
    assert_eq!(a.voice_count(), 0, "a paused voice cannot fade audibly");
    // A fade in progress when the game pauses.
    let w = a.play("beep", PlayParams::default()).unwrap();
    a.stop_with_fade(w, 0.2).unwrap();
    a.set_game_paused(true);
    assert_eq!(a.voice_count(), 0);
    // Stopping with a fade on a paused bus.
    let x = a
        .play(
            "loop",
            PlayParams {
                looping: true,
                ..PlayParams::default()
            },
        )
        .unwrap();
    a.stop_with_fade(x, 1.0).unwrap();
    for _ in 0..600 {
        a.update(1.0 / 60.0);
    }
    assert_eq!(a.voice_count(), 0);
}

#[test]
fn play_music_with_the_same_track_continues() {
    let mut a = audio_with(&[("m", 20.0), ("n", 20.0)]);
    let m = a.play_music("m", 1.0).unwrap();
    a.update(2.0);
    assert_eq!(a.play_music("m", 1.0).unwrap(), m);
    assert_eq!(a.voice_count(), 1);
    assert!((a.voice_playback_position(m).unwrap() - 2.0).abs() < 1e-6);
    let n = a.play_music("n", 1.0).unwrap();
    assert_ne!(n, m);
}

#[test]
fn instance_limit_can_refuse_new_sounds() {
    let mut a = audio_with(&[("step", 1.0)]);
    a.set_clip_instance_limit("step", 2, InstancePolicy::RefuseNew)
        .unwrap();
    let first = a.play("step", PlayParams::default()).unwrap();
    a.play("step", PlayParams::default()).unwrap();
    let third = a.play("step", PlayParams::default()).unwrap();
    assert_eq!(third, VoiceId::NONE);
    assert!(!a.is_playing(third));
    assert!(a.is_playing(first), "the old ones keep playing");
    assert_eq!(a.refused_voice_count(), 1);
    a.stop(VoiceId::NONE); // a no-op
}

#[test]
fn reloading_a_playing_clip_is_refused() {
    let mut a = audio_with(&[("c", 2.0)]);
    let _v = a.play("c", PlayParams::default()).unwrap();
    assert!(matches!(
        a.load_clip_from("c", ClipSource::Bytes(wav(2.0, 8000)), LoadMode::Stream),
        Err(AudioError::ClipInUse { .. })
    ));
    assert_eq!(a.is_clip_streamed("c"), Some(false));
}

#[test]
fn explicit_velocities_drive_doppler() {
    let mut a = audio_with(&[("engine", 5.0)]);
    let v = a
        .play(
            "engine",
            PlayParams {
                looping: true,
                doppler: 1.0,
                position: Some(Vec3::new(0.0, 0.0, -20.0)),
                attenuation: Attenuation {
                    max_distance: 200.0,
                    ..Attenuation::default()
                },
                ..PlayParams::default()
            },
        )
        .unwrap();
    a.set_voice_velocity(v, Some(Vec3::new(0.0, 0.0, 40.0)))
        .unwrap();
    a.update(1.0 / 144.0);
    let expect = spatial::SPEED_OF_SOUND / (spatial::SPEED_OF_SOUND - 40.0);
    assert!((a.voice_rate(v).unwrap() - expect).abs() < 1e-4);
    assert!(a.set_voice_velocity(v, Some(Vec3::NAN)).is_err());
    // The listener running at the same speed cancels it.
    a.set_listener_velocity(Some(Vec3::new(0.0, 0.0, 40.0)));
    a.update(1.0 / 144.0);
    assert!((a.voice_rate(v).unwrap() - 1.0).abs() < 1e-3);
    a.set_listener_velocity(None);
    a.set_voice_velocity(v, None).unwrap();
    a.update(1.0 / 144.0);
    assert!(
        (a.voice_rate(v).unwrap() - 1.0).abs() < 1e-3,
        "estimated: at rest"
    );
}

#[test]
fn simulated_device_trusts_kira() {
    let mut a = Audio::simulated_device();
    assert!(a.has_device());
    a.load_clip("beep", wav(0.25, 8000)).unwrap();
    a.load_clip("loop", wav(0.5, 8000)).unwrap();
    let v = a.play("beep", PlayParams::default()).unwrap();
    // Real playback, not the logical clock, ends the one-shot.
    a.update(0.1);
    let p = a.voice_playback_position(v).unwrap();
    assert!(p > 0.05 && p < 0.15, "real position {p}");
    a.update(0.3);
    assert!(!a.is_playing(v), "kira finished it");
    // A real stop fade: the voice keeps its slot until kira says it stopped.
    let l = a
        .play(
            "loop",
            PlayParams {
                looping: true,
                ..PlayParams::default()
            },
        )
        .unwrap();
    a.update(0.05);
    a.stop_with_fade(l, 0.2).unwrap();
    a.update(0.1);
    assert_eq!(a.voice_count(), 1, "still fading");
    a.update(0.2);
    assert_eq!(a.voice_count(), 0, "faded out and stopped");
    // Pausing the game freezes the real position.
    let g = a
        .play(
            "loop",
            PlayParams {
                looping: true,
                ..PlayParams::default()
            },
        )
        .unwrap();
    a.update(0.1);
    a.set_game_paused(true);
    a.update(0.05); // the 10 ms pause fade
    let frozen = a.voice_playback_position(g).unwrap();
    for _ in 0..20 {
        a.update(0.1);
    }
    assert!((a.voice_playback_position(g).unwrap() - frozen).abs() < 1e-9);
    assert!(a.is_playing(g), "paused voices do not stall out");
    a.set_game_paused(false);
    a.update(0.1);
    assert!(a.voice_playback_position(g).unwrap() > frozen);
}

#[test]
fn failing_streams_stop_and_report() {
    // Valid when loaded, truncated on disk afterwards (as if edited while
    // the game runs): the decode thread errors and the voice stops, loops
    // included, with the error forwarded.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("m.wav");
    std::fs::write(&file, wav(30.0, 8000)).unwrap();
    for device in [false, true] {
        let mut a = if device {
            Audio::simulated_device()
        } else {
            Audio::silent()
        };
        std::fs::write(&file, wav(30.0, 8000)).unwrap();
        a.load_clip_from("m", ClipSource::File(file.clone()), LoadMode::Stream)
            .unwrap();
        let mut short = wav(30.0, 8000);
        short.truncate(44 + 4000);
        std::fs::write(&file, short).unwrap();
        let v = a
            .play(
                "m",
                PlayParams {
                    looping: true,
                    ..PlayParams::default()
                },
            )
            .unwrap();
        // Generous: the loop ends as soon as the voice stops; the limit only
        // matters on a heavily loaded machine.
        let start = std::time::Instant::now();
        while a.is_playing(v) && start.elapsed() < Duration::from_secs(30) {
            a.update(0.02);
            std::thread::yield_now();
        }
        assert!(!a.is_playing(v), "device={device}: the failed loop stopped");
        let errors = a.take_errors();
        assert!(
            errors.iter().any(|e| e.contains("ends at")),
            "device={device}: {errors:?}"
        );
        // A deleted file cannot start silently.
        std::fs::remove_file(&file).unwrap();
        assert!(matches!(
            a.play("m", PlayParams::default()),
            Err(AudioError::Decode { .. })
        ));
    }
}

#[test]
fn streams_are_capped() {
    let mut a = Audio::silent();
    a.configure(&AudioConfig {
        max_streams: 4,
        ..AudioConfig::default()
    });
    a.load_clip_from("m", ClipSource::Bytes(wav(3.0, 8000)), LoadMode::Stream)
        .unwrap();
    a.load_clip_from("n", ClipSource::Bytes(wav(3.0, 8000)), LoadMode::Stream)
        .unwrap();
    for _ in 0..10 {
        a.play(
            "m",
            PlayParams {
                looping: true,
                ..PlayParams::default()
            },
        )
        .unwrap();
    }
    assert_eq!(a.streaming_voice_count(), 4);
    assert_eq!(a.voice_count(), 10);
    // Crossfade spam keeps the number of decoders bounded.
    for i in 0..200 {
        a.play_music(if i % 2 == 0 { "m" } else { "n" }, 3.0)
            .unwrap();
        a.update(1.0 / 60.0);
        assert!(a.streaming_voice_count() <= 4);
    }
    assert!(a.is_playing(a.music_voice().unwrap()));
    assert!(!a.is_virtual(a.music_voice().unwrap()), "music outranks");
}

#[test]
fn busy_scenes_never_run_out_of_voices() {
    let mut a = audio_with(&[("shot", 0.2)]);
    // Far more simultaneous equal sounds than the limit: each new one takes
    // the oldest one's slot (which goes virtual and expires with its clip).
    for _ in 0..(MAX_VOICES * 2) {
        a.play("shot", PlayParams::default()).unwrap();
    }
    assert_eq!(a.audible_voice_count(), MAX_VOICES);
    assert_eq!(a.voice_count(), MAX_VOICES * 2, "all tracked");
    assert_eq!(a.stolen_voice_count(), MAX_VOICES as u64);
    assert_eq!(a.dropped_voice_count(), 0, "equal sounds always steal");
    // Over a long game the backend resources are reclaimed every frame.
    for _ in 0..20 {
        a.update(0.25);
        assert_eq!(a.voice_count(), 0, "expired");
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
        assert_eq!(a.audible_voice_count(), 200);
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
    let bound = AudioFormat::Wav.stream_bytes();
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
        max_streams: 1000,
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
    assert!(has("max_streams"));
    assert_eq!(a.max_streams(), MAX_STREAMS);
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
    assert_eq!(a.voice_owner(v), Some(42));
    a.set_voice_owner(v, Some(7));
    assert_eq!(a.voice_owner(v), Some(7));
    assert_eq!(a.voice_owner(VoiceId::NONE), None);
    let json = serde_json::to_value(a.state()).unwrap();
    assert_eq!(json["device"], false);
    assert_eq!(json["voices"][0]["owner"], 7);
    assert_eq!(json["voices"][0]["virtual"], false);
    assert_eq!(json["voices"][0]["bus"], "sfx");
    assert_eq!(json["voices"][0]["world_position"][0], 2.0);
    assert!(json["buses"][2]["effects"]["low_pass"]["cutoff"].is_number());
    assert_eq!(json["clips"][0]["path"], "beep");
}

#[test]
fn stalled_device_voices_are_stopped_and_reported() {
    let mut a = Audio::simulated_device();
    a.load_clip("loop", wav(1.0, 8000)).unwrap();
    let looped = || PlayParams {
        looping: true,
        ..PlayParams::default()
    };
    let v = a.play("loop", looped()).unwrap();
    a.update(0.1);
    // Stop the kira sound behind the audio system's back: on a device the
    // real state is authoritative, loops included.
    if let Some(voice) = a.voices.get_mut(&v)
        && let Some(sound) = &mut voice.sound
    {
        sound.stop(Tween::default());
    }
    a.update(0.1);
    assert!(!a.is_playing(v), "a stopped device sound ends its voice");

    // Freeze one instead (a starved decoder or wedged backend looks like
    // this): it is stopped and reported after the stall limit.
    let w = a.play("loop", looped()).unwrap();
    a.update(0.1);
    if let Some(voice) = a.voices.get_mut(&w)
        && let Some(sound) = &mut voice.sound
    {
        sound.pause(Tween::default());
    }
    for _ in 0..45 {
        a.update(0.1);
    }
    assert!(a.is_playing(w), "not before {} s", voice::STALL_LIMIT);
    for _ in 0..15 {
        a.update(0.1);
    }
    assert!(!a.is_playing(w), "stalled for {} s", voice::STALL_LIMIT);
    assert!(
        a.take_errors()
            .iter()
            .any(|e| e.contains("produced no audio"))
    );
}

#[test]
fn recorded_starts_outlive_their_voices() {
    let mut a = audio_with(&[("click", 0.01), ("hum", 1.0)]);
    // Off by default: nothing is kept.
    a.play("click", PlayParams::default()).unwrap();
    assert_eq!(a.started_voices().count(), 0);
    a.record_starts(true);
    let click = a.play("click", PlayParams::default()).unwrap();
    let hum = a
        .play(
            "hum",
            PlayParams {
                bus: "music".into(),
                position: Some(Vec3::X),
                looping: true,
                owner: Some(7),
                volume: 0.5,
                ..PlayParams::default()
            },
        )
        .unwrap();
    // The click ends within the frame; its start is still on record.
    a.update(0.1);
    assert!(!a.voices().contains(&click));
    let starts: Vec<&StartedVoice> = a.started_voices().collect();
    assert_eq!(starts.len(), 2);
    assert_eq!((starts[0].id, starts[0].clip.as_str()), (click, "click"));
    assert_eq!(starts[0].bus, "sfx");
    assert_eq!(
        starts[1],
        &StartedVoice {
            id: hum,
            clip: "hum".into(),
            bus: "music".into(),
            spatial: true,
            looping: true,
            owner: Some(7),
            volume: 0.5,
        }
    );
    // An owner tagged after the start is on record too.
    a.set_voice_owner(hum, Some(9));
    assert_eq!(a.started_voices().nth(1).unwrap().owner, Some(9));
    // Bounded: the oldest are forgotten.
    for _ in 0..MAX_RECORDED_STARTS + 10 {
        a.play("click", PlayParams::default()).unwrap();
        a.update(0.1);
    }
    assert_eq!(a.started_voices().count(), MAX_RECORDED_STARTS);
    assert!(a.started_voices().all(|s| s.clip == "click"));
    a.record_starts(false);
    assert_eq!(a.started_voices().count(), 0);
}

#[test]
fn voices_start_part_way_through_their_clip() {
    let mut a = Audio::simulated_device();
    a.load_clip("long", wav(2.0, 8000)).unwrap();
    let v = a
        .play(
            "long",
            PlayParams {
                start: 1.5,
                ..PlayParams::default()
            },
        )
        .unwrap();
    assert!((a.voice_playback_position(v).unwrap() - 1.5).abs() < 1e-9);
    a.update(0.25);
    let p = a.voice_playback_position(v).unwrap();
    assert!((1.6..1.9).contains(&p), "{p}");
    // The last half second plays, then the voice ends.
    a.update(0.5);
    a.update(0.1);
    assert!(!a.is_playing(v));
    // Past the end, negative or not finite: clamped.
    for (start, at) in [(9.0, 2.0), (-1.0, 0.0), (f64::NAN, 0.0)] {
        let mut a = audio_with(&[("long", 2.0)]);
        let v = a
            .play(
                "long",
                PlayParams {
                    start,
                    ..PlayParams::default()
                },
            )
            .unwrap();
        assert!(
            (a.voice_playback_position(v).unwrap() - at).abs() < 1e-3,
            "{start}"
        );
    }
}
