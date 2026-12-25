use super::*;
use std::{fs, path::PathBuf, sync::atomic::AtomicUsize};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "vm-media-unit-{}-{}.jpg",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let pixels = vec![128; 64 * 32 * 3];
        let image = turbojpeg::Image {
            pixels: pixels.as_slice(),
            width: 64,
            pitch: 64 * 3,
            height: 32,
            format: turbojpeg::PixelFormat::RGB,
        };
        let jpeg = turbojpeg::compress(image, 90, turbojpeg::Subsamp::Sub2x2).unwrap();
        fs::write(&path, &*jpeg).unwrap();
        Self(path)
    }

    fn decode(&self, reached: impl FnMut(Stage)) -> Result<Pixels, MediaError> {
        decode_observed(&self.0, 64, &AtomicBool::new(false), reached)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

const STAGES: [Stage; 3] = [Stage::Opened, Stage::Read, Stage::Decoded];

#[test]
fn a_file_changed_at_any_stage_is_reported_as_changed() {
    let rewrite = |path: &Path| {
        let mut bytes = fs::read(path).unwrap();
        bytes.push(0);
        fs::write(path, bytes).unwrap();
    };
    let truncate = |path: &Path| fs::write(path, []).unwrap();
    let delete = |path: &Path| fs::remove_file(path).unwrap();
    let replace = |path: &Path| {
        let other = Fixture::new();
        fs::rename(&other.0, path).unwrap();
    };
    let acts: [&dyn Fn(&Path); 4] = [&rewrite, &truncate, &delete, &replace];
    for (index, act) in acts.into_iter().enumerate() {
        for stage in STAGES {
            let fixture = Fixture::new();
            assert!(fixture.decode(|_| {}).is_ok());
            let result = fixture.decode(|reached| {
                if reached == stage {
                    act(&fixture.0);
                }
            });
            assert_eq!(
                result.err(),
                Some(MediaError::ChangedWhileReading),
                "{index} at {stage:?}"
            );
        }
    }
}

#[test]
fn cancelling_stops_at_the_next_stage() {
    for (index, stage) in STAGES.into_iter().enumerate() {
        let fixture = Fixture::new();
        let cancelled = AtomicBool::new(false);
        let mut reached = Vec::new();
        let result = decode_observed(&fixture.0, 64, &cancelled, |at| {
            reached.push(at);
            cancelled.store(at == stage, Ordering::Relaxed);
        });
        assert_eq!(result.err(), Some(MediaError::Cancelled));
        assert_eq!(reached, STAGES[..=index]);
    }
}
