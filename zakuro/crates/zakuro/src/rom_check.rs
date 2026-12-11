//! the System view's ROM check: the game file hashed against the checksums
//! stored inside it, on a thread of its own, which tells a damaged dump or
//! copy apart from a bug in the emulator.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

use kiu_common::ReleaseMatch;
use zakuro_fs::verify::{Progress, Report};

/// what a finished check found, or why it could not run.
pub type Outcome = Result<Checked, String>;

/// a finished check, and which release the ROM is.
#[derive(Debug, Clone)]
pub struct Checked {
    pub report: Report,
    /// for an intact ROM, the release its vouched-for hashes are. for a
    /// damaged one, the release its recorded hashes claim it was.
    pub release: ReleaseMatch,
}

impl Checked {
    pub fn new(report: Report) -> Checked {
        let release = if report.is_damaged() {
            kiu_common::identify_release(report.recorded_exefs, report.recorded_romfs)
        } else {
            kiu_common::identify_release(report.vouched_exefs(), report.vouched_romfs())
        };
        Checked { report, release }
    }

    /// which release it is, a sentence for the System view.
    pub fn release_text(&self) -> Option<String> {
        let report = &self.report;
        if report.is_damaged() {
            return match self.release {
                ReleaseMatch::Official(r) | ReleaseMatch::ModifiedCode(r) | ReleaseMatch::ModifiedData(r) => Some(
                    format!("Its checksums are those of the official {} release, so that is what it was before it was damaged.", r.name),
                ),
                ReleaseMatch::Unknown => None,
            };
        }
        if !report.is_good() {
            return None;
        }
        Some(match self.release {
            ReleaseMatch::Official(r) => format!("Official {} release, unmodified.", r.name),
            ReleaseMatch::ModifiedData(r) => {
                format!("{} release with modified game data (an undub, translation or other mod).", r.name)
            }
            ReleaseMatch::ModifiedCode(r) => format!("{} release game data with modified code (a code patch).", r.name),
            ReleaseMatch::Unknown => {
                "Not an official release this version knows: a mod such as an undub, or a release not in its list yet."
                    .to_owned()
            }
        })
    }

    /// one line for the log and bug reports.
    pub fn summary(&self) -> String {
        let base = self.report.summary();
        let release = if self.report.is_damaged() {
            match self.release {
                ReleaseMatch::Official(r) | ReleaseMatch::ModifiedCode(r) | ReleaseMatch::ModifiedData(r) => {
                    format!("was official {}", r.name)
                }
                ReleaseMatch::Unknown => return base,
            }
        } else if self.report.is_good() {
            match self.release {
                ReleaseMatch::Official(r) => format!("official {}, unmodified", r.name),
                ReleaseMatch::ModifiedData(r) => format!("{} with modified game data", r.name),
                ReleaseMatch::ModifiedCode(r) => format!("{} with modified code", r.name),
                ReleaseMatch::Unknown => "unknown release".to_owned(),
            }
        } else {
            return base;
        };
        format!("{base}; release: {release}")
    }
}

struct Running {
    progress: Arc<Progress>,
    rx: Receiver<Outcome>,
    path: PathBuf,
}

#[derive(Default)]
pub struct RomCheckUiState {
    running: Option<Running>,
    /// the last check that finished, and the file it checked.
    pub last: Option<(PathBuf, Outcome)>,
}

impl RomCheckUiState {
    pub fn is_busy(&self) -> bool {
        self.running.is_some()
    }

    /// how far the running check is, 0 to 1.
    pub fn fraction(&self) -> f32 {
        self.running.as_ref().map_or(0.0, |running| running.progress.fraction())
    }

    /// starts checking the ROM at path, unless a check is running.
    pub fn start(&mut self, path: PathBuf) {
        if self.is_busy() {
            return;
        }
        let progress = Arc::new(Progress::default());
        let (tx, rx) = mpsc::channel();
        let thread_progress = progress.clone();
        let thread_path = path.clone();
        let spawned = std::thread::Builder::new().name("rom check".into()).spawn(move || {
            let _ = tx.send(check(&thread_path, &thread_progress));
        });
        match spawned {
            Ok(_) => {
                log::info!("rom check: checking {}", path.display());
                self.last = None;
                self.running = Some(Running { progress, rx, path });
            }
            Err(error) => self.last = Some((path, Err(format!("Could not start the check: {error}")))),
        }
    }

    pub fn cancel(&self) {
        if let Some(running) = &self.running {
            running.progress.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// takes in a check that finished since, returning it once.
    pub fn poll(&mut self) -> Option<&(PathBuf, Outcome)> {
        let running = self.running.as_ref()?;
        let outcome = match running.rx.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("The check stopped unexpectedly.".to_owned()),
        };
        let path = self.running.take().map(|running| running.path).unwrap_or_default();
        self.last = Some((path, outcome));
        self.last.as_ref()
    }

    /// the last result as one line for diagnostic reports, when there is one.
    pub fn report_line(&self) -> Option<String> {
        match &self.last {
            Some((_, Ok(checked))) => Some(checked.summary()),
            Some((_, Err(error))) => Some(format!("ROM check: failed, {error}")),
            None => None,
        }
    }
}

fn check(path: &Path, progress: &Progress) -> Outcome {
    let started = std::time::Instant::now();
    let title = zakuro_fs::Title::load(path).map_err(|error| format!("Could not open the ROM: {error}"))?;
    let checked = Checked::new(title.verify(progress));
    let line = checked.summary();
    if checked.report.is_damaged() {
        log::warn!("{line} ({})", path.display());
    } else {
        log::info!("{line} in {:.1} s", started.elapsed().as_secs_f64());
    }
    Ok(checked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(state: &mut RomCheckUiState) -> Outcome {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if let Some((_, outcome)) = state.poll() {
                return outcome.clone();
            }
            assert!(std::time::Instant::now() < deadline, "the check never finished");
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_check_runs_on_its_thread_and_reports_once() {
        let data = zakuro_fs::testing::hashed_ncch(0x0004_0000_0003_0100, &[7; 512], &[("a.bin", &[1; 9000])]);
        let path = zakuro_fs::testing::write("rom-check", "good.cxi", &data);
        let mut state = RomCheckUiState::default();
        state.start(path.clone());
        assert!(state.is_busy());
        let checked = wait(&mut state).expect("the ROM opens");
        assert!(checked.report.is_good(), "{checked:?}");
        assert_eq!(checked.release, ReleaseMatch::Unknown, "a test ROM is no release");
        assert!(!state.is_busy());
        assert!(state.poll().is_none(), "a result is taken in once");
        assert!(state
            .report_line()
            .is_some_and(|line| line.starts_with("ROM check: OK") && line.ends_with("release: unknown release")));
        let _ = std::fs::remove_file(path);
    }

    /// a real dump when ZAKURO_VERIFY_ROM names one, its release and all.
    #[test]
    #[ignore]
    fn a_real_rom_is_named() {
        let Ok(path) = std::env::var("ZAKURO_VERIFY_ROM") else { return };
        let mut state = RomCheckUiState::default();
        state.start(path.into());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
        let checked = loop {
            if let Some((_, outcome)) = state.poll() {
                break outcome.clone().unwrap();
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        println!("{}", checked.summary());
        println!("{:?}", checked.release_text());
    }

    #[test]
    fn a_file_that_is_no_rom_is_an_error() {
        let path = zakuro_fs::testing::write("rom-check", "junk.bin", &[0; 4096]);
        let mut state = RomCheckUiState::default();
        state.start(path.clone());
        assert!(wait(&mut state).is_err());
        assert!(state.report_line().is_some_and(|line| line.starts_with("ROM check: failed")));
        let _ = std::fs::remove_file(path);
    }
}
