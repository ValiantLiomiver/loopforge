use super::{Result, playback::read_mono};
use crate::project;
use std::path::Path;

const MAX_PEAKS: usize = 2048;

pub struct Waveform {
    pub sample_rate: u32,
    pub frames: u64,
    pub frames_per_peak: u64,
    pub peaks: Vec<[f32; 2]>,
}

impl Waveform {
    pub fn from_project_media(directory: &Path, relative_path: &Path) -> Result<Self> {
        let path = project::media_path(directory, relative_path, false)?;
        let mut waveform = Self {
            sample_rate: 0,
            frames: 0,
            frames_per_peak: 32,
            peaks: Vec::new(),
        };
        waveform.sample_rate = read_mono(&path, |sample| {
            waveform.push(sample);
            Ok(())
        })?;
        Ok(waveform)
    }

    fn push(&mut self, sample: f32) {
        if self.frames / self.frames_per_peak >= MAX_PEAKS as u64 {
            for index in 0..MAX_PEAKS / 2 {
                let [low, high] = self.peaks[index * 2];
                let [next_low, next_high] = self.peaks[index * 2 + 1];
                self.peaks[index] = [low.min(next_low), high.max(next_high)];
            }
            self.peaks.truncate(MAX_PEAKS / 2);
            self.frames_per_peak *= 2;
        }
        let index = (self.frames / self.frames_per_peak) as usize;
        if let Some([low, high]) = self.peaks.get_mut(index) {
            *low = low.min(sample);
            *high = high.max(sample);
        } else {
            self.peaks.push([sample, sample]);
        }
        self.frames += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn streams_waveform_peaks_and_preserves_transients_when_reducing_resolution() {
        let directory = std::env::temp_dir().join(format!(
            "loopforge-waveform-{}-{}",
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
        fs::create_dir_all(directory.join("media")).unwrap();
        let relative = Path::new("media/waveform.wav");
        let frames = 32 * MAX_PEAKS + 3;
        let mut samples = vec![0.0; frames];
        samples[0] = -0.75;
        samples[40] = 0.25;
        samples[frames - 1] = -0.5;
        super::super::record::write_take(directory.join(relative), 48_000, &samples).unwrap();

        let waveform = Waveform::from_project_media(&directory, relative).unwrap();
        assert_eq!(waveform.sample_rate, 48_000);
        assert_eq!(waveform.frames, frames as u64);
        assert_eq!(waveform.frames_per_peak, 64);
        assert_eq!(waveform.peaks.len(), MAX_PEAKS / 2 + 1);
        assert_eq!(waveform.peaks[0], [-0.75, 0.25]);
        assert_eq!(waveform.peaks.last(), Some(&[-0.5, 0.0]));
    }
}
