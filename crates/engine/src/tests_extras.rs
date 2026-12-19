//! Track heights in points, and the browser's favourite items and tags.

use loopcraft_project::{TRACK_H, Track};
use serde_json::json;

use crate::{Session, library};

#[test]
fn a_track_height_is_points_one_undo_step_a_gesture_and_old_names_still_load() {
    let mut s = Session::default();
    assert_eq!(s.project.tracks[2].height, TRACK_H);
    // A wheel turned notch after notch is one gesture: one undo step.
    for notch in 1..=3 {
        s.execute("playlist.trackHeight", &json!({"track": 2, "height": TRACK_H + 6.0 * notch as f32, "drag": "trackHeight#1"})).unwrap();
    }
    assert_eq!(s.project.tracks[2].height, 66.0);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.project.tracks[2].height, TRACK_H, "the whole turn undoes at once");

    // Held to its range; without a track, every track; by name as the track menu offers.
    s.execute("playlist.trackHeight", &json!({"track": 0, "height": 1000})).unwrap();
    assert_eq!(s.project.tracks[0].height, 280.0);
    s.execute("playlist.trackHeight", &json!({"height": 2})).unwrap();
    assert!(s.project.tracks.iter().all(|track| track.height == 16.0));
    s.execute("playlist.track", &json!({"track": 1, "height": "small"})).unwrap();
    assert_eq!(s.project.tracks[1].height, 24.0);
    let before = s.project.clone();
    for bad in [json!({"track": 0}), json!({"track": 0, "height": "huge"}), json!({"track": 999, "height": 40}), json!({"track": 0, "height": [1]})] {
        assert!(s.execute("playlist.trackHeight", &bad).is_err(), "{bad}");
    }
    assert_eq!(s.project, before, "a refused command changes nothing");

    // A project from before heights in points, and a damaged one.
    let old: Track = serde_json::from_str(r#"{"name": "Old", "height": "large"}"#).unwrap();
    assert_eq!(old.height, 80.0);
    let saved: Track = serde_json::from_str(&serde_json::to_string(&Track { height: 52.0, ..Track::default() }).unwrap()).unwrap();
    assert_eq!(saved.height, 52.0);
    let mut damaged = s.project.as_ref().clone();
    damaged.tracks[0].height = f32::NAN;
    damaged.tracks[1].height = 9000.0;
    assert!(!damaged.sanitise().is_empty());
    assert_eq!((damaged.tracks[0].height, damaged.tracks[1].height), (TRACK_H, 280.0));
}

#[test]
fn favourite_items_and_tags_are_kept_in_the_library_and_read_again_on_a_new_start() {
    let mut s = Session::default();
    assert_eq!(s.execute("browser.favorite", &json!({"item": "browser.plugin.reverb"})).unwrap(), json!(["browser.plugin.reverb"]));
    assert_eq!(s.execute("browser.tag", &json!({"key": "browser.plugin.reverb", "tag": " Space "})).unwrap(), json!(["Space"]));
    s.execute("browser.tag", &json!({"key": "C:/Samples/kick.wav", "tag": "Drums"})).unwrap();
    library::reload();
    assert_eq!(library::favorite_items(), ["browser.plugin.reverb"]);
    assert_eq!(library::tags().get("C:/Samples/kick.wav").cloned(), Some(vec!["Drums".to_string()]));
    assert!(s.execute("browser.favorites", &json!({})).unwrap().as_array().unwrap().contains(&json!("browser.plugin.reverb")));
    // Again takes it off; a key left with no tags goes.
    s.execute("browser.favorite", &json!({"item": "browser.plugin.reverb"})).unwrap();
    s.execute("browser.tag", &json!({"key": "C:/Samples/kick.wav", "tag": "Drums"})).unwrap();
    assert!(library::favorite_items().is_empty() && !library::tags().contains_key("C:/Samples/kick.wav"));
    for bad in [json!({"key": "x"}), json!({"tag": "x"}), json!({"key": "x", "tag": "  "})] {
        assert!(s.execute("browser.tag", &bad).is_err(), "{bad}");
    }
    assert!(!s.can_undo(), "starring and tagging are not edits");
}

/// A SoundFont of preset headers only, as a search and the browser read it: the presets
/// `(name, bank, program)` in the order given, a sample chunk to skip and the closing record.
fn font(presets: &[(&str, u16, u16)]) -> Vec<u8> {
    font_padded(presets, 0)
}

/// [`font`], with `extra` bytes after its preset headers' last whole record.
fn font_padded(presets: &[(&str, u16, u16)], extra: usize) -> Vec<u8> {
    let chunk = |id: &[u8; 4], body: &[u8]| [&id[..], &(body.len() as u32).to_le_bytes(), body, if body.len() % 2 == 1 { &[0][..] } else { &[] }].concat();
    let list = |form: &[u8; 4], body: &[u8]| chunk(b"LIST", &[&form[..], body].concat());
    let mut phdr = Vec::new();
    for (name, bank, program) in presets.iter().chain([&("EOP", 0, 0)]) {
        let mut record = [0u8; 38];
        record[..name.len()].copy_from_slice(name.as_bytes());
        record[20..22].copy_from_slice(&program.to_le_bytes());
        record[22..24].copy_from_slice(&bank.to_le_bytes());
        phdr.extend_from_slice(&record);
    }
    phdr.resize(phdr.len() + extra, 0);
    let body = [&b"sfbk"[..], &list(b"sdta", &chunk(b"smpl", &[0; 1001])), &list(b"pdta", &chunk(b"phdr", &phdr))].concat();
    chunk(b"RIFF", &body)
}

#[test]
fn a_soundfont_lists_its_presets_by_bank_and_program_and_a_search_finds_them_by_name() {
    let dir = std::env::temp_dir().join(format!("loopcraft-sf2-presets-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("General.sf2");
    std::fs::write(&path, font(&[("Standard Kit", 128, 0), ("Grand Piano", 0, 0), ("Marimba", 0, 12), ("Bright Piano", 0, 1)])).unwrap();
    std::fs::write(dir.join("broken.sf2"), b"RIFF\x04\0\0\0sfbk").unwrap();
    let path = path.to_str().unwrap();

    let mut s = Session::default();
    let listed = s.execute("browser.soundfont", &json!({"path": path})).unwrap();
    let names: Vec<(u64, &str)> = listed["presets"].as_array().unwrap().iter().map(|p| (p["index"].as_u64().unwrap(), p["name"].as_str().unwrap())).collect();
    assert_eq!(names, [(0, "Grand Piano"), (1, "Bright Piano"), (2, "Marimba"), (3, "Standard Kit")], "numbered as the player counts them");
    assert!(s.execute("browser.soundfont", &json!({"path": dir.join("broken.sf2").to_str().unwrap()})).is_err());

    s.execute("browser.addFolder", &json!({"path": dir.to_str().unwrap()})).unwrap();
    let found = s.execute("browser.search", &json!({"query": "piano"})).unwrap();
    let presets: Vec<(&str, u64)> = found["matches"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["kind"] == "soundfont-preset")
        .map(|m| (m["name"].as_str().unwrap(), m["preset"].as_u64().unwrap()))
        .collect();
    assert_eq!(presets, [("Grand Piano", 0), ("Bright Piano", 1)]);
    // Past the limit, the search says there is more.
    let one = s.execute("browser.search", &json!({"query": "piano", "limit": 1})).unwrap();
    assert_eq!((one["matches"].as_array().unwrap().len(), &one["truncated"]), (1, &json!(true)));
    s.execute("browser.removeFolder", &json!({"path": dir.to_str().unwrap()})).unwrap();

    // What is no plain file, or a font whose chunks run past its end, lists nothing.
    std::fs::create_dir_all(dir.join("folder.sf2")).unwrap();
    assert!(s.execute("browser.soundfont", &json!({"path": dir.join("folder.sf2").to_str().unwrap()})).is_err());
    let whole = font(&[("Grand Piano", 0, 0)]);
    std::fs::write(dir.join("cut.sf2"), &whole[..whole.len() - 10]).unwrap();
    assert!(s.execute("browser.soundfont", &json!({"path": dir.join("cut.sf2").to_str().unwrap()})).is_err());

    // A channel starts on the preset.
    s.execute("channel.add", &json!({"kind": "sound-font", "sample": path, "name": "Marimba", "preset": 2})).unwrap();
    assert_eq!(loopcraft_project::soundfont::preset(&s.project.channels[s.channel].plugin), 2);
    s.execute("channel.add", &json!({"kind": "sound-font", "sample": path, "preset": 274})).unwrap();
    assert_eq!(loopcraft_project::soundfont::preset(&s.project.channels[s.channel].plugin), 274, "on the second page");
    assert!(s.execute("channel.add", &json!({"kind": "sound-font", "sample": path, "preset": 2048})).is_err(), "past the last page");

    // Read again after the file changed, the players play what it holds now; a file that no
    // longer reads leaves them on what they had, and once mended the next reload takes it.
    let path_buf = dir.join("General.sf2");
    let tiny = crate::tests::sf2_fixture::tiny();
    std::fs::write(&path_buf, &tiny).unwrap();
    s.add_soundfont(path, loopcraft_dsp::SoundFont { name: "Before".into(), ..Default::default() });
    let reread = s.execute("browser.soundfont", &json!({"path": path, "reload": true})).unwrap();
    assert!(reread["problems"].as_array().unwrap().is_empty(), "{reread}");
    assert_ne!(s.soundfont(path).map(|font| font.name.as_str()), Some("Before"));
    let good = s.soundfont(path).cloned().unwrap();
    std::fs::write(&path_buf, font(&[("Organ", 0, 16)])).unwrap();
    let reread = s.execute("browser.soundfont", &json!({"path": path, "reload": true})).unwrap();
    assert_eq!(reread["problems"].as_array().unwrap().len(), 1, "{reread}");
    assert_eq!(reread["presets"][0]["name"], "Organ", "the list follows the file");
    assert!(std::sync::Arc::ptr_eq(s.soundfont(path).unwrap(), &good), "the players keep the font they had");
    std::fs::write(&path_buf, &tiny).unwrap();
    let reread = s.execute("browser.soundfont", &json!({"path": path, "reload": true})).unwrap();
    assert!(reread["problems"].as_array().unwrap().is_empty() && !std::sync::Arc::ptr_eq(s.soundfont(path).unwrap(), &good));

    // Bad presets are refused, not taken for none or wrapped.
    for bad in [json!(-1), json!(1.5), json!("2"), json!(u64::MAX)] {
        assert!(s.execute("channel.add", &json!({"kind": "sound-font", "sample": path, "preset": bad})).is_err(), "{bad}");
    }
    // A preset list of a broken record is no list.
    std::fs::write(dir.join("odd.sf2"), font_padded(&[("Grand Piano", 0, 0)], 2)).unwrap();
    assert!(s.execute("browser.soundfont", &json!({"path": dir.join("odd.sf2").to_str().unwrap()})).is_err());
    let _ = std::fs::remove_dir_all(dir);
}
