use super::*;

/// A minimal MCP client over the line protocol.
struct Client {
    backend: Headless,
    next_id: u64,
}

impl Client {
    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let request = json!({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params});
        let mut out = Vec::new();
        serve(&mut self.backend, format!("{request}\n").as_bytes(), &mut out).unwrap();
        let reply: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(reply["id"], self.next_id);
        reply
    }

    /// Calls a tool and returns its parsed text content; panics when the tool reports an error.
    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.rpc("tools/call", json!({"name": name, "arguments": arguments}))["result"].clone();
        assert_eq!(result["isError"], false, "{name}: {result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    fn execute(&mut self, command: &str, params: Value) -> Value {
        self.tool("execute", json!({"command": command, "params": params}))
    }
}

fn client() -> Client {
    Client { backend: Headless(Session::default()), next_id: 0 }
}

#[test]
fn handshake_and_tool_schemas() {
    let mut c = client();
    let init = c.rpc("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}}));
    assert_eq!(init["result"]["serverInfo"]["name"], "loopcraft");
    let listed = c.rpc("tools/list", json!({}))["result"]["tools"].as_array().unwrap().clone();
    assert_eq!(listed.len(), tools().len());
    for tool in &listed {
        let schema = &tool["inputSchema"];
        for required in schema["required"].as_array().unwrap() {
            assert!(schema["properties"].get(required.as_str().unwrap()).is_some(), "{}: {required} is not a property", tool["name"]);
        }
    }
    assert!(listed.iter().find(|t| t["name"] == "ui_drag").unwrap()["inputSchema"]["properties"]["shift"].is_object());
}

/// An agent makes a beat, arranges it, checks its work and renders it, using only MCP.
#[test]
fn an_agent_makes_a_beat_end_to_end() {
    let mut c = client();
    let commands = c.tool("commands", json!({}));
    assert!(commands.as_array().unwrap().iter().any(|cmd| cmd["id"] == "channel.step"));

    c.execute("transport.tempo", json!({"bpm": 140}));
    for step in [0, 4, 8, 12] {
        c.execute("channel.step", json!({"channel": 0, "step": step}));
    }
    for step in [4, 12] {
        c.execute("channel.step", json!({"channel": 1, "step": step}));
    }
    let bass = c.execute("channel.add", json!({"kind": "triple-osc", "name": "Bass"}))["channel"].as_u64().unwrap();
    c.execute("channel.set", json!({"channel": bass, "insert": 5}));
    for (i, key) in [33, 33, 36, 31].into_iter().enumerate() {
        c.execute("note.add", json!({"channel": bass, "start": i * 96, "len": 72, "key": key}));
    }
    c.execute("mixer.addEffect", json!({"insert": 5, "kind": "distortion"}));
    for bar in 0..4 {
        c.execute("playlist.addClip", json!({"track": 0, "start": bar * 384}));
    }

    let state = c.tool("inspect", json!({}));
    let project = &state["project"];
    assert_eq!(project["tempo"], 140.0);
    assert_eq!(project["clips"].as_array().unwrap().len(), 4);
    assert_eq!(project["channels"][bass as usize]["name"], "Bass");
    assert_eq!(project["mixer"][5]["effects"][0]["plugin"]["kind"], "distortion");
    let bass_id = project["channels"][bass as usize]["id"].to_string();
    assert_eq!(project["patterns"][0]["notes"][&bass_id].as_array().unwrap().len(), 4);
    assert_eq!(state["transport"]["song_ticks"], 4 * 384);

    let wav = std::env::temp_dir().join(format!("loopcraft-mcp-test-{}.wav", std::process::id()));
    let export = c.execute("file.export", json!({"path": wav.to_str().unwrap(), "sample_rate": 22050, "tail": 0.5}));
    let seconds = export["seconds"].as_f64().unwrap();
    assert!((6.8..7.5).contains(&seconds), "four bars at 140 bpm: {seconds}");
    assert!(export["peak"].as_f64().unwrap() > 0.1);
    std::fs::remove_file(wav).unwrap();
}

/// A script runs whole as one tool call, and a bad one is an error naming its line.
#[test]
fn a_script_runs_in_one_call() {
    let mut c = client();
    let script = "transport.tempo {\"bpm\": 128}\nrepeat 4 {\n  channel.step {\"channel\": 0, \"step\": ${i}}\n}";
    let ran = c.tool("run_script", json!({"text": script}));
    assert_eq!((ran["commands"].as_u64(), ran["log"][0]["result"]["Ok"]["bpm"].as_f64()), (Some(5), Some(128.0)));
    let state = c.tool("inspect", json!({}));
    assert_eq!((state["project"]["tempo"].as_f64(), state["file"]["can_undo"].as_bool()), (Some(128.0), Some(true)));
    let result = c.rpc("tools/call", json!({"name": "run_script", "arguments": {"text": "transport.tempo {\"bpm\": 90}\nno.such"}}))["result"].clone();
    assert_eq!(result["isError"], true);
    assert!(result["content"][0]["text"].as_str().unwrap().starts_with("line 2: unknown command 'no.such'"), "{result}");
    assert_eq!(c.tool("inspect", json!({}))["project"]["tempo"], 128.0, "nothing of a script that fails is left");
}

#[test]
fn undo_after_a_script_that_steps_history_reverts_its_last_edit() {
    let mut c = client();
    c.execute("transport.tempo", json!({"bpm": 110}));
    c.tool("run_script", json!({"text": "edit.undo\ntransport.tempo {\"bpm\": 120}\ntransport.tempo {\"bpm\": 130}"}));
    assert_eq!(c.tool("inspect", json!({}))["project"]["tempo"], 130.0);
    c.execute("edit.undo", json!({}));
    assert_eq!(c.tool("inspect", json!({}))["project"]["tempo"], 120.0);
}

#[test]
fn errors_are_reported_not_fatal() {
    let mut c = client();
    for (name, arguments) in
        [("execute", json!({"command": "nope"})), ("execute", json!({})), ("ui_click", json!({"id": "rack.0.mute"})), ("no_such_tool", json!({}))]
    {
        let result = c.rpc("tools/call", json!({"name": name, "arguments": arguments}))["result"].clone();
        assert_eq!(result["isError"], true, "{name}");
        assert!(!result["content"][0]["text"].as_str().unwrap().is_empty());
    }
    assert_eq!(c.rpc("bogus/method", json!({}))["error"]["code"], -32601);

    let mut out = Vec::new();
    serve(&mut c.backend, &b"not json\n\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n[1,2]\n"[..], &mut out).unwrap();
    let lines: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(lines.len(), 1, "only the parse error gets a reply");
    assert_eq!(lines[0]["error"]["code"], -32700);
}

mod confinement {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    /// A folder holding `read`, `write` and `outside`, and the roots over the first two.
    fn folders(name: &str) -> (PathBuf, Arc<AutomationRoots>) {
        let base = std::env::temp_dir().join(format!("lc-roots-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        for d in ["read", "write", "outside"] {
            std::fs::create_dir_all(base.join(d)).unwrap();
        }
        let roots = AutomationRoots::new(&base.join("read"), &base.join("write")).unwrap();
        (base, roots)
    }

    fn text(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn a_command_reaches_only_the_files_inside_its_roots() {
        let (base, roots) = folders("inside");
        let (read, write, outside) = (base.join("read"), base.join("write"), base.join("outside"));
        let ok = |id: &str, p: Value| vet(&roots, id, &p);
        assert_eq!(ok("file.open", json!({"path": text(&read.join("a.loopproj"))})), Ok(()));
        assert_eq!(ok("file.saveAs", json!({"path": text(&write.join("new/deep/a.loopproj"))})), Ok(()));
        assert_eq!(ok("file.export", json!({"path": text(&write.join("a.wav")), "format": "wav"})), Ok(()));
        assert_eq!(ok("channel.step", json!({"step": 3})), Ok(()), "a command with no file is not touched");
        // Outside the root: refused, whichever way round.
        for (id, key, path) in [
            ("file.open", "path", outside.join("a.loopproj")),
            ("file.open", "path", write.join("a.loopproj")),
            ("file.saveAs", "path", outside.join("a.loopproj")),
            ("file.saveAs", "path", read.join("a.loopproj")),
            ("file.exportMidi", "path", outside.join("a.mid")),
            ("file.exportData", "path", outside.join("data")),
            ("channel.sample", "path", outside.join("kick.wav")),
            ("browser.list", "path", outside.clone()),
        ] {
            let e = ok(id, json!({ key: text(&path) })).unwrap_err();
            assert!(e.starts_with("automation path rejected: outside the"), "{id} {path:?}: {e}");
        }
        let e = ok("file.importMidi", json!({"path": text(&read.join("a.mid")), "soundfont": text(&outside.join("a.sf2"))})).unwrap_err();
        assert!(e.contains("outside the read root"), "{e}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_path_that_climbs_out_or_goes_through_a_link_is_refused() {
        let (base, roots) = folders("escape");
        let (read, write) = (base.join("read"), base.join("write"));
        std::fs::write(base.join("outside/secret.loopproj"), "x").unwrap();
        let climb = format!("{}/../outside/secret.loopproj", text(&read));
        assert!(vet(&roots, "file.open", &json!({"path": climb})).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base.join("outside"), read.join("door")).unwrap();
            std::os::unix::fs::symlink(base.join("outside/secret.loopproj"), read.join("secret.loopproj")).unwrap();
            std::os::unix::fs::symlink(base.join("outside"), write.join("door")).unwrap();
            // A link to a folder or to a file outside leads outside.
            for path in [read.join("door/secret.loopproj"), read.join("secret.loopproj")] {
                assert!(vet(&roots, "file.open", &json!({"path": text(&path)})).is_err(), "{path:?}");
            }
            assert!(vet(&roots, "file.saveAs", &json!({"path": text(&write.join("door/new.loopproj"))})).is_err());
            // A save with no extension adds one, so a link by that name is what is written.
            std::os::unix::fs::symlink(base.join("outside/target.loopproj"), write.join("song.loopproj")).unwrap();
            assert!(vet(&roots, "file.saveAs", &json!({"path": text(&write.join("song"))})).is_err());
            assert!(vet(&roots, "file.save", &json!({"path": text(&write.join("song"))})).is_err());
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn what_is_not_listed_or_writes_elsewhere_is_refused() {
        let (base, roots) = folders("unlisted");
        let inside = text(&base.join("read/a"));
        // A command that names a file but is not listed fails closed, and so does a file key it does not take.
        assert!(vet(&roots, "future.import", &json!({"path": inside})).unwrap_err().contains("not available under automation roots"));
        assert!(vet(&roots, "future.import", &json!({"deep": [{"sample": inside}]})).is_err());
        assert!(vet(&roots, "file.open", &json!({"path": inside, "folder": text(&base.join("outside"))})).is_err());
        // A save in place, or beside the project, goes where the project came from.
        assert!(vet(&roots, "file.save", &json!({})).is_err());
        assert!(vet(&roots, "file.saveNewVersion", &json!({})).is_err());
        // A package unpacks into a folder beside it, which is a write.
        let package = text(&base.join("read/pack.zip"));
        assert!(vet(&roots, "file.openZip", &json!({"path": package})).unwrap_err().contains("write root"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn the_calls_of_a_bridged_app_are_confined_too() {
        struct Recorder(Vec<String>);
        impl Backend for Recorder {
            fn call(&mut self, method: &str, _: &Value) -> Result<Value, String> {
                self.0.push(method.into());
                Ok(json!({}))
            }
        }
        let (base, roots) = folders("bridge");
        let mut app = Confined::new(Recorder(Vec::new()), roots);
        let shot = |dir: &str| json!({"path": text(&base.join(dir).join("s.png"))});
        assert!(app.call("ui.screenshot", &shot("write")).is_ok());
        assert!(app.call("ui.screenshot", &shot("outside")).is_err());
        assert!(app.call("ui.screenshot", &json!({})).is_err());
        assert!(app.call("engine.execute", &json!({"command": "file.open", "params": {"path": text(&base.join("outside/a"))}})).is_err());
        assert!(app.call("engine.execute", &json!({"command": "script.run", "params": {"text": "file.open {}"}})).is_err());
        assert!(app.call("engine.inspect", &json!({})).is_ok());
        assert_eq!(app.inner.0, ["ui.screenshot", "engine.inspect"], "nothing refused reached the app");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_headless_session_holds_scripts_and_projects_to_the_roots() {
        let (base, roots) = folders("headless");
        let mut session = Session::default();
        confine_session(&mut session, &roots);
        let outside = text(&base.join("outside/a.loopproj"));
        // A script runs commands one by one, each judged like one run alone.
        let script = format!(r#"file.saveAs {{"path": {}}}"#, json!(outside));
        let refused = session.execute("script.run", &json!({"text": script})).unwrap_err().to_string();
        assert!(refused.contains("outside the write root"), "{refused}");
        assert!(!base.join("outside/a.loopproj").exists());
        let direct = session.execute("file.saveAs", &json!({"path": outside})).unwrap_err().to_string();
        assert!(direct.contains("outside the write root"), "{direct}");
        let inside = text(&base.join("write/a.loopproj"));
        session.execute("file.saveAs", &json!({"path": inside})).unwrap();
        assert!(base.join("write/a.loopproj").exists());
        let _ = std::fs::remove_dir_all(base);
    }
}
