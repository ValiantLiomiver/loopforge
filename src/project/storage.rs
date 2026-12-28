use super::Project;
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const SESSION_FILE: &str = "session.json";

pub fn load(directory: &Path) -> io::Result<Project> {
    let file = File::open(directory.join(SESSION_FILE))?;
    let project: Project = serde_json::from_reader(BufReader::new(file))?;
    validate(&project)?;
    Ok(project)
}

pub fn save(directory: &Path, project: &Project) -> io::Result<()> {
    save_to(directory, project, true)
}

pub fn save_to(directory: &Path, project: &Project, replace: bool) -> io::Result<()> {
    validate(project)?;
    fs::create_dir_all(directory.join("media"))?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temporary = directory.join(format!(".session-{}-{nonce}.tmp", std::process::id()));
    let file = File::create_new(&temporary)?;
    let result = (|| {
        let mut writer = BufWriter::new(file);
        serde_json::to_writer_pretty(&mut writer, project)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        writer.get_ref().sync_all()?;
        drop(writer);
        let destination = directory.join(SESSION_FILE);
        if replace {
            fs::rename(&temporary, destination)
        } else {
            fs::hard_link(&temporary, destination)?;
            let _ = fs::remove_file(&temporary);
            Ok(())
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

pub(crate) fn media_path(directory: &Path, relative: &Path, create: bool) -> io::Result<PathBuf> {
    let mut parts = relative.components().peekable();
    if parts.peek() != Some(&Component::Normal("media".as_ref())) {
        return Err(io::Error::other(
            "Audio files must be inside the media directory",
        ));
    }
    let mut path = directory.to_owned();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(io::Error::other("Invalid audio path"));
        };
        path.push(name);
        let parent = parts.peek().is_some();
        match path.symlink_metadata() {
            Ok(info)
                if info.is_symlink()
                    || (parent && !info.is_dir())
                    || (!parent && !info.is_file()) =>
            {
                return Err(io::Error::other(
                    "Invalid file or symbolic link in the audio path",
                ));
            }
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound && create => {
                if parent {
                    fs::create_dir(&path)?;
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(path)
}

pub(crate) fn save_with_media(
    source: &Path,
    destination: &Path,
    project: &Project,
    replace: bool,
) -> io::Result<()> {
    validate(project)?;
    if !replace && destination.join(SESSION_FILE).exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "A session already exists in this folder",
        ));
    }
    fs::create_dir_all(destination)?;
    let mut copied = Vec::new();
    let mut seen = HashSet::new();
    let result = (|| {
        for clip in &project.clips {
            if seen.insert(&clip.path) {
                let mut input = File::open(media_path(source, &clip.path, false)?)?;
                let output = media_path(destination, &clip.path, true)?;
                let mut file = File::create_new(&output)?;
                copied.push(output);
                io::copy(&mut input, &mut file)?;
                file.sync_all()?;
            }
        }
        save_to(destination, project, replace)
    })();
    if result.is_err() {
        for path in copied {
            let _ = fs::remove_file(path);
        }
    }
    result
}

fn validate(project: &Project) -> io::Result<()> {
    project
        .validate()
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        timeline::{AudioClip, ClipId, RecordingState, SlotType, TrackId},
        transport::Tick,
    };

    #[test]
    fn saves_and_reopens_a_project_with_multiple_tracks_and_slots() {
        let directory = std::env::temp_dir().join(format!(
            "loopforge-project-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        struct Cleanup<'a>(&'a Path);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(self.0);
            }
        }
        let _cleanup = Cleanup(&directory);
        let mut project = Project::default();
        project.add_track().unwrap();
        for (track_id, start, kind) in [
            (TrackId(1), 0, SlotType::RecordingTarget),
            (TrackId(1), 3_840, SlotType::PlaybackSlot),
            (TrackId(2), 0, SlotType::RecordingTarget),
        ] {
            project
                .add_slot(track_id, Tick(start), Tick(3_840), kind)
                .unwrap();
        }
        project.clips.push(AudioClip {
            id: ClipId(1),
            track_id: Some(TrackId(1)),
            name: "Take 1".into(),
            path: "media/take.wav".into(),
        });
        project.tracks[0].slots[1].clip_id = Some(ClipId(1));
        project.tracks[0].slots[0].recording_state = RecordingState::Recording;
        save(&directory, &project).unwrap();
        project.tracks[0].slots[0].recording_state = RecordingState::Idle;
        assert!(directory.join("media").is_dir());
        assert_eq!(load(&directory).unwrap(), project);

        project.metadata.name = "Revised".into();
        save(&directory, &project).unwrap();
        assert_eq!(load(&directory).unwrap(), project);

        fs::write(directory.join("media/take.wav"), b"take data").unwrap();
        let other = directory.join("Save-as.loopforge");
        save_with_media(&directory, &other, &project, false).unwrap();
        assert_eq!(load(&other).unwrap(), project);
        assert_eq!(
            fs::read(other.join("media/take.wav")).unwrap(),
            b"take data"
        );
        assert_eq!(
            save_with_media(&directory, &other, &project, true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            fs::read(other.join("media/take.wav")).unwrap(),
            b"take data"
        );

        project.clips[0].path = "media/../outside.wav".into();
        assert_eq!(
            save(&directory, &project).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            load(&directory).unwrap().clips[0].path,
            Path::new("media/take.wav")
        );
    }

    #[test]
    fn rejects_invalid_slots_and_dangling_clips() {
        let mut project = Project::default();
        let end = project.end();
        assert!(
            project
                .add_slot(TrackId(1), end, Tick(1), SlotType::EmptySlot)
                .is_err()
        );
        assert!(
            project
                .add_slot(TrackId(2), Tick(0), Tick(1), SlotType::EmptySlot)
                .is_err()
        );
        project
            .add_slot(TrackId(1), Tick(0), Tick(1), SlotType::PlaybackSlot)
            .unwrap();
        project.tracks[0].slots[0].clip_id = Some(ClipId(123));
        assert!(project.validate().is_err());
    }
}
