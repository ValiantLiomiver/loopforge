use eframe::egui;
use loopforge::{
    audio::Waveform,
    timeline::{AudioClip, ClipId},
};
use std::{
    collections::{HashMap, hash_map::Entry},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender},
};

struct Job {
    generation: u64,
    directory: PathBuf,
    path: PathBuf,
    clip_id: ClipId,
}

type ResultMessage = (u64, ClipId, Result<Waveform, String>);

pub(super) enum Preview {
    Pending,
    Ready(Waveform),
    Failed(String),
}

pub(super) struct Waveforms {
    jobs: SyncSender<Job>,
    ready: Receiver<ResultMessage>,
    generation: u64,
    directory: Option<PathBuf>,
    previews: HashMap<ClipId, Preview>,
}

impl Waveforms {
    pub fn new(ctx: egui::Context) -> Self {
        let (jobs, requested) = mpsc::sync_channel::<Job>(4);
        let (finished, ready) = mpsc::channel();
        std::thread::spawn(move || {
            for job in requested {
                let waveform = Waveform::from_project_media(&job.directory, &job.path)
                    .map_err(|error| error.to_string());
                if finished
                    .send((job.generation, job.clip_id, waveform))
                    .is_err()
                {
                    break;
                }
                ctx.request_repaint();
            }
        });
        Self {
            jobs,
            ready,
            generation: 0,
            directory: None,
            previews: HashMap::new(),
        }
    }

    pub fn reset(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.previews.clear();
    }

    pub fn prepare(&mut self, directory: Option<&Path>) {
        if self.directory.as_deref() != directory {
            self.reset();
            self.directory = directory.map(Path::to_owned);
        }
        for (generation, id, result) in self.ready.try_iter() {
            if generation == self.generation {
                self.previews.insert(
                    id,
                    match result {
                        Ok(waveform) => Preview::Ready(waveform),
                        Err(message) => Preview::Failed(message),
                    },
                );
            }
        }
    }

    pub fn get(&mut self, clip: &AudioClip) -> Option<&Preview> {
        let directory = self.directory.as_ref()?;
        match self.previews.entry(clip.id) {
            Entry::Occupied(entry) => Some(entry.into_mut()),
            Entry::Vacant(entry) => {
                let job = Job {
                    generation: self.generation,
                    directory: directory.clone(),
                    path: clip.path.clone(),
                    clip_id: clip.id,
                };
                match self.jobs.try_send(job) {
                    Ok(()) => Some(entry.insert(Preview::Pending)),
                    Err(mpsc::TrySendError::Full(_)) => None,
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        Some(entry.insert(Preview::Failed("Waveform worker is unavailable".into())))
                    }
                }
            }
        }
    }
}
