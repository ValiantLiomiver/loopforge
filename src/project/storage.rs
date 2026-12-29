use super::Project;
use serde::Serialize;
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, BufReader, BufWriter, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub const SESSION_FILE: &str = "session.json";
pub const PREVIOUS_FILE: &str = "session.previous.json";
const LOCK_FILE: &str = ".session.lock";

pub fn load(directory: &Path) -> io::Result<Project> {
    load_manifest(&directory.join(SESSION_FILE))
}

pub fn load_previous(directory: &Path) -> io::Result<Project> {
    load_manifest(&directory.join(PREVIOUS_FILE))
}

fn load_manifest(path: &Path) -> io::Result<Project> {
    if !regular_file(path)? {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Project manifest is missing",
        ));
    }
    let file = File::open(path)?;
    let project: Project = serde_json::from_reader(BufReader::new(file)).map_err(|error| {
        io::Error::new(
            error.io_error_kind().unwrap_or(io::ErrorKind::InvalidData),
            error,
        )
    })?;
    validate(&project)?;
    Ok(project)
}

fn regular_file(path: &Path) -> io::Result<bool> {
    match path.symlink_metadata() {
        Ok(info) if info.is_file() => Ok(true),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected a regular project file, without symbolic links",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn lock_project(directory: &Path) -> io::Result<File> {
    fs::create_dir_all(directory)?;
    let path = directory.join(LOCK_FILE);
    regular_file(&path)?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "Another Loopforge instance is saving this project",
        )),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

pub fn save(directory: &Path, project: &Project) -> io::Result<()> {
    save_to(directory, project, true)
}

pub fn save_to(directory: &Path, project: &Project, replace: bool) -> io::Result<()> {
    validate(project)?;
    let _lock = lock_project(directory)?;
    save_locked(directory, project, replace)
}

fn save_locked(directory: &Path, project: &Project, replace: bool) -> io::Result<()> {
    let destination = directory.join(SESSION_FILE);
    let exists = regular_file(&destination)?;
    if exists && !replace {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "A session already exists in this folder",
        ));
    }
    let media = directory.join("media");
    match media.symlink_metadata() {
        Ok(info) if info.is_dir() => (),
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "The project media path must be a directory without symbolic links",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::create_dir(&media)?,
        Err(error) => return Err(error),
    }
    let temporary = write_manifest(directory, project)?;
    if exists {
        let previous = directory.join(PREVIOUS_FILE);
        regular_file(&previous)?;
        match load_manifest(&destination) {
            Ok(_) => {
                let (staged, mut file) = temporary_manifest(directory)?;
                io::copy(&mut File::open(&destination)?, &mut file)?;
                file.sync_all()?;
                drop(file);
                fs::rename(&staged.0, previous)?;
            }
            // Keep the last valid recovery point if the primary is corrupt.
            Err(error) if error.kind() == io::ErrorKind::InvalidData => (),
            Err(error) => return Err(error),
        }
    }
    if replace {
        fs::rename(&temporary.0, destination)?;
    } else {
        fs::hard_link(&temporary.0, destination)?;
    }
    // The manifest is committed. A metadata flush failure must not roll back its media.
    #[cfg(unix)]
    let _ = File::open(directory).and_then(|directory| directory.sync_all());
    Ok(())
}

struct TemporaryManifest(PathBuf);

impl Drop for TemporaryManifest {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn temporary_manifest(directory: &Path) -> io::Result<(TemporaryManifest, File)> {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = directory.join(format!(".session-{}-{nonce}.tmp", std::process::id()));
    let file = File::create_new(&path)?;
    Ok((TemporaryManifest(path), file))
}

fn write_manifest(directory: &Path, project: &Project) -> io::Result<TemporaryManifest> {
    let (temporary, file) = temporary_manifest(directory)?;
    let mut writer = BufWriter::new(file);
    serde_json::to_writer_pretty(&mut writer, project)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    writer.get_ref().sync_all()?;
    Ok(temporary)
}

#[derive(Serialize)]
pub struct ProjectCheck {
    pub primary: ManifestCheck,
    pub previous: ManifestCheck,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ManifestCheck {
    Missing,
    Unreadable { message: String },
    Valid { unavailable_media: Vec<PathBuf> },
}

pub fn check(directory: &Path) -> ProjectCheck {
    let inspect = |file| match load_manifest(&directory.join(file)) {
        Ok(project) => ManifestCheck::Valid {
            unavailable_media: project
                .clips
                .iter()
                .filter(|clip| media_path(directory, &clip.path, false).is_err())
                .map(|clip| clip.path.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect(),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => ManifestCheck::Missing,
        Err(error) => ManifestCheck::Unreadable {
            message: error.to_string(),
        },
    };
    ProjectCheck {
        primary: inspect(SESSION_FILE),
        previous: inspect(PREVIOUS_FILE),
    }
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
    let _lock = lock_project(destination)?;
    if !replace && regular_file(&destination.join(SESSION_FILE))? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "A session already exists in this folder",
        ));
    }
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
        save_locked(destination, project, replace)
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

    struct TempDirectory(PathBuf);

    impl TempDirectory {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "loopforge-project-test-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            Self(path)
        }
    }

    impl Drop for TempDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn saves_and_reopens_a_project_with_multiple_tracks_and_slots() {
        let temp = TempDirectory::new();
        let directory = temp.0.clone();
        let mut project = Project::default();
        project.add_track().unwrap();
        let mut effects = crate::audio::effects::preset::factory_preset("Vocal Presence").unwrap();
        effects.effects[1].bypassed = true;
        project.tracks[0].effects = effects;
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
    fn keeps_an_exact_previous_manifest_and_recovers_after_corruption() {
        let temp = TempDirectory::new();
        let directory = &temp.0;
        let primary = directory.join(SESSION_FILE);
        let previous = directory.join(PREVIOUS_FILE);
        let mut original = serde_json::to_value(Project::default()).unwrap();
        original.as_object_mut().unwrap().remove("master_gain_db");
        original["external_metadata"] = serde_json::json!({"keep": "verbatim"});
        let bytes = serde_json::to_vec_pretty(&original).unwrap();
        fs::create_dir(directory).unwrap();
        fs::write(&primary, &bytes).unwrap();
        assert_eq!(load(directory).unwrap().master_gain_db, 0.0);

        let mut updated = load(directory).unwrap();
        updated.metadata.name = "Updated".into();
        updated.master_gain_db = -6.0;
        save(directory, &updated).unwrap();
        assert_eq!(fs::read(&previous).unwrap(), bytes);
        assert_eq!(load(directory).unwrap(), updated);

        fs::write(&primary, b"{truncated").unwrap();
        let report = check(directory);
        assert!(matches!(report.primary, ManifestCheck::Unreadable { .. }));
        assert!(matches!(report.previous, ManifestCheck::Valid { .. }));
        let recovered = load_previous(directory).unwrap();
        assert_eq!(recovered, Project::default());
        assert_eq!(fs::read(&primary).unwrap(), b"{truncated");

        save(directory, &recovered).unwrap();
        assert_eq!(load(directory).unwrap(), recovered);
        assert_eq!(fs::read(&previous).unwrap(), bytes);
    }

    #[test]
    fn concurrent_save_is_rejected_without_changing_the_manifest() {
        let temp = TempDirectory::new();
        let directory = &temp.0;
        let original = Project::default();
        save(directory, &original).unwrap();
        let guard = lock_project(directory).unwrap();
        let mut revision = original.clone();
        revision.metadata.name = "Revision".into();
        let error = save(directory, &revision).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert_eq!(load(directory).unwrap(), original);
        drop(guard);
        save(directory, &revision).unwrap();
        assert_eq!(load(directory).unwrap(), revision);
    }

    #[test]
    fn reports_missing_media_and_rolls_back_an_incomplete_save_as() {
        let temp = TempDirectory::new();
        let directory = &temp.0;
        let mut project = Project::default();
        for (id, path) in [(1, "media/present.wav"), (2, "media/missing.wav")] {
            project.clips.push(AudioClip {
                id: ClipId(id),
                track_id: None,
                name: "Take".into(),
                path: path.into(),
            });
        }
        save(directory, &project).unwrap();
        fs::write(directory.join("media/present.wav"), b"original media").unwrap();
        match check(directory).primary {
            ManifestCheck::Valid { unavailable_media } => {
                assert_eq!(unavailable_media, [Path::new("media/missing.wav")])
            }
            _ => panic!("a missing clip must not invalidate manifest metadata"),
        }
        let destination = directory.join("Save-as.loopforge");
        assert!(save_with_media(directory, &destination, &project, false).is_err());
        assert!(!destination.join("media/present.wav").exists());
        assert!(!destination.join(SESSION_FILE).exists());
        assert_eq!(
            fs::read(directory.join("media/present.wav")).unwrap(),
            b"original media"
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_manifest_symlinks_for_reads_and_writes() {
        let temp = TempDirectory::new();
        let directory = &temp.0;
        fs::create_dir(directory).unwrap();
        let target = directory.join("unrelated.json");
        fs::write(&target, b"unrelated").unwrap();
        std::os::unix::fs::symlink(&target, directory.join(SESSION_FILE)).unwrap();
        assert_eq!(
            load(directory).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            save(directory, &Project::default()).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(fs::read(target).unwrap(), b"unrelated");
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
