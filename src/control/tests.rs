use super::*;
use std::fs;

#[test]
fn http_and_stdio_bridge_control_the_same_session() {
    let root = env::temp_dir().join(format!(
        "loopforge-mcp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fs::create_dir(&root).unwrap();
    let _cleanup = Cleanup(root.clone());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let secret = "local-test-token-0123456789-abcdefgh";
    let control = Control {
        server: Server::from_listener(listener, None).unwrap(),
        address,
        token: Some(secret.into()),
        root: root.clone(),
    };
    let (sender, receiver) = mpsc::sync_channel::<Call>(1);
    let worker = std::thread::spawn(move || {
        let mut session = Session::default();
        for call in receiver {
            call.run(&mut session);
        }
        session
    });
    let (stop, done) = mpsc::channel();
    let http = std::thread::spawn(move || {
        let ctx = egui::Context::default();
        while done.try_recv().is_err() {
            if let Some(request) = control
                .server
                .recv_timeout(Duration::from_millis(20))
                .unwrap()
            {
                control.handle_request(request, &sender, &ctx).unwrap();
            }
        }
    });

    let endpoint = format!("http://{address}/mcp");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(3)))
        .build()
        .into();
    assert_eq!(agent.get(&endpoint).call().unwrap().status(), 401);
    assert_eq!(
        agent
            .get(&endpoint)
            .header("Authorization", format!("Bearer {secret}"))
            .header("Origin", "https://example.test")
            .call()
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        agent
            .get(&endpoint)
            .header("Authorization", format!("Bearer {secret}"))
            .call()
            .unwrap()
            .status(),
        405
    );

    let call = |id, name, arguments| {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":name,"arguments":arguments}})
    };
    let messages = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":VERSION,
            "capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        call(
            3,
            "project_configure",
            json!({"name":"MCP take","bpm":135,"looping":true}),
        ),
        call(4, "track_add", json!({})),
        call(
            5,
            "track_update",
            json!({"track_id":2,"name":"Mic","color":[30,60,90],
            "gain_db":-6,"pan":0.25,"muted":true,"solo":true,"armed":true}),
        ),
        call(
            6,
            "slot_add",
            json!({"track_id":2,"start_bar":2,"duration_bars":1,"kind":"recording_target"}),
        ),
        call(
            7,
            "slot_add",
            json!({"track_id":2,"start_bar":4,"duration_bars":1,"kind":"playback_slot"}),
        ),
        call(8, "transport", json!({"action":"play"})),
        call(9, "transport", json!({"action":"pause"})),
        call(10, "transport", json!({"action":"seek","tick":3840})),
        call(11, "project_save", json!({"folder":"../escape"})),
        call(12, "project_save", json!({"folder":"Test.loopforge"})),
        call(13, "project_configure", json!({"name":"Unsaved"})),
        call(14, "project_open", json!({"folder":"Test.loopforge"})),
        call(
            15,
            "project_open",
            json!({"folder":"Test.loopforge","discard_unsaved":true}),
        ),
        call(16, "transport", json!({"action":"stop"})),
        call(17, "project_status", json!({})),
        call(18, "audio_status", json!({})),
        call(
            19,
            "audio_configure",
            json!({"sample_rate":48000,"buffer_frames":256,"input_channel":2}),
        ),
        call(20, "audio_record_start", json!({"track_id":900})),
        call(21, "audio_record_stop", json!({})),
        call(22, "audio_play", json!({"clip_id":900})),
        call(23, "audio_stop", json!({})),
        call(24, "audio_devices", json!({})),
        call(25, "audio_configure", json!({"input_channel":0})),
        call(26, "scheduler_configure", json!({"recording_enabled":true})),
        call(27, "scheduler_status", json!({})),
    ];
    let mut input = String::new();
    for message in messages {
        input.push_str(&message.to_string());
        input.push('\n');
    }
    let mut output = Vec::new();
    let result = bridge(address, Some(secret), input.as_bytes(), &mut output);
    stop.send(()).unwrap();
    http.join().unwrap();
    let session = worker.join().unwrap();
    result.unwrap();

    let results: Vec<Value> = output
        .lines()
        .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
        .collect();
    assert_eq!(results.len(), 27);
    let result = |id: usize| &results[id - 1]["result"];
    assert_eq!(result(1)["protocolVersion"], VERSION);
    assert_eq!(result(2)["tools"].as_array().unwrap().len(), 17);
    assert_eq!(result(8)["structuredContent"]["state"], "playing");
    assert_eq!(result(9)["structuredContent"]["state"], "paused");
    assert_eq!(result(10)["structuredContent"]["bar"], 2);
    assert_eq!(result(11)["isError"], true);
    assert_eq!(result(14)["isError"], true);
    assert_eq!(result(16)["structuredContent"]["sample_frame"], 0);
    assert_eq!(
        result(17)["structuredContent"]["project"]["tracks"][1]["slots"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(result(18)["structuredContent"]["activity"]["state"], "idle");
    assert_eq!(
        result(19)["structuredContent"]["settings"]["input_channel"],
        2
    );
    for id in [20, 21, 22, 25] {
        assert_eq!(result(id)["isError"], true, "{id}");
    }
    assert_eq!(result(23)["structuredContent"]["activity"]["state"], "idle");
    assert!(result(24)["structuredContent"]["inputs"].is_array());
    assert!(result(24)["structuredContent"]["outputs"].is_array());
    assert_eq!(result(26)["structuredContent"]["recording_enabled"], true);
    assert_eq!(result(27)["structuredContent"]["recording_enabled"], true);
    assert_eq!(
        result(27)["structuredContent"]["transport"]["state"],
        "stopped"
    );
    assert_eq!(session.project.metadata.name, "MCP take");
    assert_eq!(session.project.tracks[1].name, "Mic");
    assert!(session.project.tracks[1].armed);
    assert!(root.join("Test.loopforge/session.json").is_file());
}
