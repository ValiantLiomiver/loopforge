use loopforge::{
    audio::{AudioSettings, MAX_MASTER_DB, MIN_MASTER_DB},
    project::{self, PREVIOUS_FILE, SESSION_FILE},
    session::Session,
    timeline::{ClipId, SlotId, SlotType, TrackId},
    transport::{LoopWindow, Tick},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Configure {
    name: Option<String>,
    bpm: Option<u32>,
    looping: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    folder: String,
    #[serde(default)]
    discard_unsaved: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    folder: String,
    #[serde(default)]
    overwrite: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Folder {
    folder: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MasterConfig {
    gain_db: f32,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Play,
    Pause,
    Stop,
    Seek,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Transport {
    action: Action,
    tick: Option<Tick>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackUpdate {
    track_id: TrackId,
    name: Option<String>,
    color: Option<[u8; 3]>,
    gain_db: Option<f32>,
    pan: Option<f32>,
    muted: Option<bool>,
    solo: Option<bool>,
    armed: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotAdd {
    track_id: TrackId,
    start_bar: Option<u32>,
    duration_bars: Option<u32>,
    start_tick: Option<Tick>,
    duration_ticks: Option<Tick>,
    kind: SlotType,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotMove {
    slot_id: SlotId,
    start_tick: Tick,
    track_id: Option<TrackId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotDuplicate {
    slot_id: SlotId,
    start_tick: Option<Tick>,
    track_id: Option<TrackId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotDelete {
    slot_id: SlotId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordStart {
    track_id: TrackId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayClip {
    clip_id: ClipId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SchedulerConfigure {
    recording_enabled: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoopConfigure {
    start_tick: Option<Tick>,
    end_tick: Option<Tick>,
    enabled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MetronomeConfigure {
    enabled: Option<bool>,
}

pub(super) fn tools() -> Value {
    let folder = json!({"type":"string","description":"Single project folder name inside the server's project root"});
    let flag = json!({"type":"boolean"});
    let positive = json!({"type":"integer","minimum":1});
    let tool = |name, description, properties, required| {
        json!({
            "name": name, "description": description,
            "inputSchema": {"type":"object", "properties":properties,
                            "required":required, "additionalProperties":false}
        })
    };
    let tick = json!({"type":"integer","minimum":0});
    let mut slot_add = tool(
        "slot_add",
        "Add a recording, playback, or empty slot. Supply 1-based bars or exact ticks (960 per quarter note).",
        json!({"track_id":positive,"start_bar":positive,"duration_bars":positive,
            "start_tick":tick,"duration_ticks":positive,
            "kind":{"enum":["recording_target","playback_slot","empty_slot"]}}),
        &["track_id", "kind"][..],
    );
    slot_add["inputSchema"]["oneOf"] = json!([
        {"required":["start_bar","duration_bars"],"not":{"anyOf":[{"required":["start_tick"]},{"required":["duration_ticks"]}]}},
        {"required":["start_tick","duration_ticks"],"not":{"anyOf":[{"required":["start_bar"]},{"required":["duration_bars"]}]}}
    ]);
    json!([
        tool(
            "project_status",
            "Read the current project, all tracks and slots, and transport position.",
            json!({}),
            &[][..]
        ),
        tool(
            "project_configure",
            "Change project name, tempo, or arrangement looping.",
            json!({"name":{"type":"string"},"bpm":{"type":"integer","minimum":20,"maximum":400},"looping":flag}),
            &[][..]
        ),
        tool(
            "project_open",
            "Open a saved project folder. Explicitly discard any unsaved edits if intended.",
            json!({"folder":folder,"discard_unsaved":flag}),
            &["folder"][..]
        ),
        tool(
            "project_save",
            "Save the current project. Set overwrite to replace a different saved session.",
            json!({"folder":folder,"overwrite":flag}),
            &["folder"][..]
        ),
        tool(
            "project_check",
            "Check the primary and previous manifests and report unavailable media without modifying the project.",
            json!({"folder":folder}),
            &["folder"][..]
        ),
        tool(
            "project_recover",
            "Load the previous valid save as unsaved edits. Use project_save to publish it.",
            json!({"folder":folder,"discard_unsaved":flag}),
            &["folder"][..]
        ),
        tool(
            "loop_configure",
            "Set an inclusive loop start and exclusive loop end in ticks. Supply both boundaries, or omit both to read the current range or change only enabled.",
            json!({"start_tick":tick,"end_tick":positive,"enabled":flag}),
            &[][..]
        ),
        tool(
            "metronome_configure",
            "Enable the transport click, or omit enabled to read the current setting.",
            json!({"enabled":flag}),
            &[][..]
        ),
        tool(
            "transport",
            "Play, pause, stop (rewind), or seek. Seek takes a tick at 960 ticks per quarter note.",
            json!({"action":{"enum":["play","pause","stop","seek"]},"tick":{"type":"integer","minimum":0}}),
            &["action"][..]
        ),
        tool(
            "audio_devices",
            "List input and output devices with IDs and default formats.",
            json!({}),
            &[][..]
        ),
        tool(
            "audio_status",
            "Read audio settings, device activity, and any stream error.",
            json!({}),
            &[][..]
        ),
        tool(
            "audio_master",
            "Change the saved project master gain for scheduled and manual playback, including during playback.",
            json!({"gain_db":{"type":"number","minimum":MIN_MASTER_DB,"maximum":MAX_MASTER_DB}}),
            &["gain_db"][..]
        ),
        tool(
            "audio_diagnostics",
            "Read the output peak, audio frame and fault counters, and the last audio error.",
            json!({}),
            &[][..]
        ),
        tool(
            "audio_configure",
            "Replace audio settings. Omitted values restore device defaults; input channel is 1-based.",
            json!({"input_device":{"type":["string","null"]},"output_device":{"type":["string","null"]},
                "sample_rate":{"type":["integer","null"],"minimum":8000,"maximum":384000},
                "buffer_frames":{"type":["integer","null"],"minimum":16,"maximum":8192},
                "input_channel":{"type":"integer","minimum":1,"maximum":65535},
                "recording_offset_ms":{"type":"integer","minimum":-500,"maximum":500,"description":"Advances scheduled recordings by this many milliseconds when positive"}}),
            &[][..]
        ),
        tool(
            "audio_record_start",
            "Record a mono WAV from the selected input into a saved project's media folder.",
            json!({"track_id":positive}),
            &["track_id"][..]
        ),
        tool(
            "audio_record_stop",
            "Finish the WAV and add its clip reference to the current project.",
            json!({}),
            &[][..]
        ),
        tool(
            "audio_play",
            "Preview a saved project clip through the selected output device.",
            json!({"clip_id":positive}),
            &["clip_id"][..]
        ),
        tool(
            "audio_stop",
            "Stop audio clip playback.",
            json!({}),
            &[][..]
        ),
        tool(
            "scheduler_configure",
            "Enable or disable scheduled recording while the transport is stopped. Arm individual tracks with track_update.",
            json!({"recording_enabled":flag}),
            &["recording_enabled"][..]
        ),
        tool(
            "scheduler_status",
            "Read the scheduled recording switch, sample clock, active slots, and take errors.",
            json!({}),
            &[][..]
        ),
        tool(
            "track_add",
            "Add an audio track and return its ID.",
            json!({}),
            &[][..]
        ),
        tool(
            "track_update",
            "Set an audio track's name, RGB color, gain, pan, mute, solo, or record arm.",
            json!({"track_id":positive,"name":{"type":"string"},
                "color":{"type":"array","minItems":3,"maxItems":3,"items":{"type":"integer","minimum":0,"maximum":255}},
                "gain_db":{"type":"number","minimum":-60,"maximum":12},
                "pan":{"type":"number","minimum":-1,"maximum":1},
                "muted":flag,"solo":flag,"armed":flag}),
            &["track_id"][..]
        ),
        slot_add,
        tool(
            "slot_move",
            "Move an existing slot to an exact tick. Optionally move it to a different track.",
            json!({"slot_id":positive,"start_tick":tick,"track_id":positive}),
            &["slot_id", "start_tick"][..]
        ),
        tool(
            "slot_duplicate",
            "Duplicate a slot with its clip reference. Defaults to the same track immediately after the source.",
            json!({"slot_id":positive,"start_tick":tick,"track_id":positive}),
            &["slot_id"][..]
        ),
        tool(
            "slot_delete",
            "Remove a slot from the arrangement while preserving project clips and media.",
            json!({"slot_id":positive}),
            &["slot_id"][..]
        ),
    ])
}

pub fn execute(
    session: &mut Session,
    root: &Path,
    name: &str,
    arguments: Value,
) -> Result<Value, String> {
    fn args<T: serde::de::DeserializeOwned>(arguments: Value) -> Result<T, String> {
        serde_json::from_value(arguments).map_err(|error| error.to_string())
    }

    session.sync_timeline();
    match name {
        "project_status" => {
            let _: Empty = args(arguments)?;
            Ok(
                json!({"project":session.project,"transport":session.status(),"audio":session.audio.status(),"unsaved":session.dirty}),
            )
        }
        "project_configure" => {
            let config: Configure = args(arguments)?;
            if (config.bpm.is_some() || config.looping.is_some())
                && session.needs_audio_project()
                && session.is_playing()
            {
                require_audio_project(session, root)?;
            }
            session
                .configure(config.name, config.bpm, config.looping)
                .map_err(|error| error.to_string())?;
            Ok(
                json!({"name":session.project.metadata.name,"bpm":session.project.bpm,
                "looping":session.project.timeline.looping}),
            )
        }
        "project_open" => {
            let input: Open = args(arguments)?;
            session
                .open(&project_folder(root, &input.folder)?, input.discard_unsaved)
                .map_err(|error| error.to_string())?;
            Ok(json!({"folder":input.folder, "name":session.project.metadata.name}))
        }
        "project_save" => {
            let input: Save = args(arguments)?;
            if !session.project.clips.is_empty() {
                require_audio_project(session, root)?;
            }
            session
                .save(&project_folder(root, &input.folder)?, input.overwrite)
                .map_err(|error| error.to_string())?;
            Ok(json!({"folder":input.folder}))
        }
        "project_check" => {
            let input: Folder = args(arguments)?;
            Ok(json!(project::check(&project_folder(root, &input.folder)?)))
        }
        "project_recover" => {
            let input: Open = args(arguments)?;
            session
                .recover(&project_folder(root, &input.folder)?, input.discard_unsaved)
                .map_err(|error| error.to_string())?;
            Ok(
                json!({"folder":input.folder,"name":session.project.metadata.name,"unsaved":session.dirty}),
            )
        }
        "loop_configure" => {
            let input: LoopConfigure = args(arguments)?;
            let window = match (input.start_tick, input.end_tick) {
                (Some(start), Some(end)) => Some(LoopWindow { start, end }),
                (None, None) => None,
                _ => return Err("Supply both start_tick and end_tick".into()),
            };
            if window.is_some() || input.enabled.is_some() {
                if session.needs_audio_project() && session.is_playing() {
                    require_audio_project(session, root)?;
                }
                session
                    .configure_loop(window, input.enabled)
                    .map_err(|error| error.to_string())?;
            }
            let window = session.project.loop_window();
            Ok(
                json!({"start_tick":window.start,"end_tick":window.end,"enabled":session.project.timeline.looping}),
            )
        }
        "metronome_configure" => {
            let input: MetronomeConfigure = args(arguments)?;
            if let Some(enabled) = input.enabled {
                if enabled
                    && session.is_playing()
                    && session.can_edit_slots()
                    && session.needs_audio_project()
                {
                    require_audio_project(session, root)?;
                }
                session
                    .configure_metronome(enabled)
                    .map_err(|error| error.to_string())?;
            }
            Ok(json!({"enabled":session.project.timeline.metronome}))
        }
        "transport" => {
            let input: Transport = args(arguments)?;
            if matches!(input.action, Action::Play | Action::Seek) && session.needs_audio_project()
            {
                require_audio_project(session, root)?;
            }
            match (input.action, input.tick) {
                (Action::Play, None) => session.play(),
                (Action::Pause, None) => session.pause(),
                (Action::Stop, None) => session.stop(),
                (Action::Seek, Some(tick)) if tick <= session.project.end() => session.seek(tick),
                (Action::Seek, _) => {
                    return Err("Seek requires a tick inside the arrangement".into());
                }
                _ => return Err("A tick is only valid for seek".into()),
            }
            .map_err(|error| error.to_string())?;
            Ok(json!(session.status()))
        }
        "audio_devices" => {
            let _: Empty = args(arguments)?;
            let devices = session.audio.devices().map_err(|error| error.to_string())?;
            Ok(json!(devices))
        }
        "audio_status" => {
            let _: Empty = args(arguments)?;
            Ok(json!(session.audio.status()))
        }
        "audio_master" => {
            let input: MasterConfig = args(arguments)?;
            session
                .configure_master(input.gain_db)
                .map_err(|error| error.to_string())?;
            Ok(json!({"gain_db":session.project.master_gain_db,"unsaved":session.dirty}))
        }
        "audio_diagnostics" => {
            let _: Empty = args(arguments)?;
            Ok(json!({
                "master_gain_db":session.project.master_gain_db,
                "counters":session.audio.diagnostics(),
                "last_error":session.audio.status().last_error
            }))
        }
        "audio_configure" => {
            let settings: AudioSettings = args(arguments)?;
            session
                .audio
                .configure(settings)
                .map_err(|error| error.to_string())?;
            Ok(json!(session.audio.status()))
        }
        "audio_record_start" => {
            let input: RecordStart = args(arguments)?;
            require_audio_project(session, root)?;
            session
                .record_audio(input.track_id)
                .map_err(|error| error.to_string())?;
            Ok(json!(session.audio.status()))
        }
        "audio_record_stop" => {
            let _: Empty = args(arguments)?;
            require_audio_project(session, root)?;
            let id = session
                .finish_recording()
                .map_err(|error| error.to_string())?;
            Ok(json!({"clip_id":id,"unsaved":true}))
        }
        "audio_play" => {
            let input: PlayClip = args(arguments)?;
            require_audio_project(session, root)?;
            session
                .play_audio(input.clip_id)
                .map_err(|error| error.to_string())?;
            Ok(json!(session.audio.status()))
        }
        "audio_stop" => {
            let _: Empty = args(arguments)?;
            session
                .audio
                .stop_playback()
                .map_err(|error| error.to_string())?;
            Ok(json!(session.audio.status()))
        }
        "scheduler_configure" => {
            let input: SchedulerConfigure = args(arguments)?;
            session
                .configure_scheduler(input.recording_enabled)
                .map_err(|error| error.to_string())?;
            Ok(json!({"recording_enabled":session.scheduled_recording}))
        }
        "scheduler_status" => {
            let _: Empty = args(arguments)?;
            let audio = session.audio.status();
            Ok(json!({
                "recording_enabled":session.scheduled_recording,
                "transport":session.status(),
                "timeline":audio.timeline,
                "audio_error":audio.last_error,
                "take_error":session.last_take_error
            }))
        }
        "track_add" => {
            let _: Empty = args(arguments)?;
            let id = session.project.add_track()?;
            session.dirty = true;
            Ok(json!({"track_id":id}))
        }
        "track_update" => {
            let input: TrackUpdate = args(arguments)?;
            if input
                .gain_db
                .is_some_and(|gain| !(-60.0..=12.0).contains(&gain))
                || input.pan.is_some_and(|pan| !(-1.0..=1.0).contains(&pan))
            {
                return Err("Track gain or pan is out of range".into());
            }
            if let Some(armed) = input.armed {
                if armed
                    && session.scheduled_recording
                    && (session.is_playing() || !session.can_edit_slots())
                {
                    require_audio_project(session, root)?;
                }
                session
                    .set_track_arm(input.track_id, armed)
                    .map_err(|error| error.to_string())?;
            }
            let track = session
                .project
                .tracks
                .iter_mut()
                .find(|track| track.id == input.track_id)
                .ok_or("Track does not exist")?;
            if let Some(name) = input.name {
                track.name = name;
            }
            if let Some(color) = input.color {
                track.color = color;
            }
            if let Some(gain_db) = input.gain_db {
                track.gain_db = gain_db;
            }
            if let Some(pan) = input.pan {
                track.pan = pan;
            }
            if let Some(muted) = input.muted {
                track.muted = muted;
            }
            if let Some(solo) = input.solo {
                track.solo = solo;
            }
            session.dirty = true;
            Ok(json!({"track_id":track.id}))
        }
        "slot_add" => {
            let input: SlotAdd = args(arguments)?;
            let (start, duration) = match (input.start_bar, input.duration_bars, input.start_tick, input.duration_ticks) {
                (Some(bar), Some(duration), None, None) => {
                    let start = bar.checked_sub(1).ok_or("Start bar must be at least 1")?;
                    let bar_ticks = session.project.time_signature.bar_ticks();
                    (Tick(u64::from(start) * bar_ticks), Tick(u64::from(duration) * bar_ticks))
                }
                (None, None, Some(start), Some(duration)) => (start, duration),
                _ => return Err("Supply both start_bar and duration_bars, or both start_tick and duration_ticks".into()),
            };
            let id = session.add_slot(input.track_id, start, duration, input.kind)?;
            Ok(json!({"slot_id":id}))
        }
        "slot_move" => {
            let input: SlotMove = args(arguments)?;
            session.move_slot(input.slot_id, input.track_id, input.start_tick)?;
            Ok(json!({"slot_id":input.slot_id}))
        }
        "slot_duplicate" => {
            let input: SlotDuplicate = args(arguments)?;
            let id = session.duplicate_slot(input.slot_id, input.track_id, input.start_tick)?;
            Ok(json!({"slot_id":id}))
        }
        "slot_delete" => {
            let input: SlotDelete = args(arguments)?;
            session.delete_slot(input.slot_id)?;
            Ok(json!({"slot_id":input.slot_id}))
        }
        _ => Err("Unknown tool".into()),
    }
}

fn require_audio_project(session: &Session, root: &Path) -> Result<(), String> {
    let directory = session
        .saved_directory
        .as_deref()
        .ok_or("Save the project in a project folder first")?;
    if directory.parent() != Some(root) {
        return Err("Audio operations through MCP require a project folder inside the server's project root".into());
    }
    Ok(())
}

fn project_folder(root: &Path, name: &str) -> Result<PathBuf, String> {
    let path = Path::new(name);
    let mut parts = path.components();
    if !matches!(parts.next(), Some(Component::Normal(part)) if part == name)
        || parts.next().is_some()
        || name.contains(['\\', ':'])
        || name.trim().is_empty()
    {
        return Err("Provide a single project folder name".into());
    }
    let folder = root.join(path);
    for path in [
        &folder,
        &folder.join("media"),
        &folder.join(SESSION_FILE),
        &folder.join(PREVIOUS_FILE),
    ] {
        match path.symlink_metadata() {
            Ok(info) if info.is_symlink() => {
                return Err("Symbolic links are unavailable through MCP".into());
            }
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(folder)
}
