//! Records a part of the screen to a file. `slurp` selects the part, and `wf-recorder` records it.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, ensure};
use smithay::reexports::rustix::process::{
    Pid, Signal, kill_process, set_parent_process_death_signal,
};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use zbus::Connection;

use super::State;
use super::notifications::{self, Message};
use crate::projection::select_region;

const PROGRAM: &str = "wf-recorder";
/// The directory in the home directory.
const DIRECTORY: &str = "Videos/Recordings";
const NAME: &str = "Recording from %Y-%m-%d %H-%M-%S.mp4";

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    /// The user selects an area, or the program writes the end of the file.
    Busy,
    /// A message on the channel stops the recording.
    Recording(oneshot::Sender<()>),
}

#[derive(Clone)]
pub struct Recorder {
    state: State,
    phase: Arc<Mutex<Phase>>,
}

impl Recorder {
    pub fn new(state: State) -> Self {
        Self {
            state,
            phase: Arc::default(),
        }
    }

    fn phase(&self) -> MutexGuard<'_, Phase> {
        self.phase.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts a recording, or stops the current one.
    pub async fn toggle(&self) -> Result<()> {
        match std::mem::replace(&mut *self.phase(), Phase::Busy) {
            Phase::Idle => {}
            Phase::Busy => return Ok(()),
            Phase::Recording(stop) => {
                let _ = stop.send(());
                return Ok(());
            }
        }
        let result = self.start().await;
        if !matches!(result, Ok(true)) {
            *self.phase() = Phase::Idle;
        }
        result.map(drop)
    }

    pub fn stop(&self) {
        let mut phase = self.phase();
        if matches!(*phase, Phase::Recording(_))
            && let Phase::Recording(stop) = std::mem::replace(&mut *phase, Phase::Busy)
        {
            let _ = stop.send(());
        }
    }

    /// Returns `false` if the user cancels.
    async fn start(&self) -> Result<bool> {
        // With `-o`, a click selects the full display.
        let Some(region) = select_region(&["-o"]).await? else {
            return Ok(false);
        };
        let home = std::env::home_dir().context("there is no home directory")?;
        let directory = home.join(DIRECTORY);
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("cannot create {}", directory.display()))?;
        let path = directory.join(chrono::Local::now().format(NAME).to_string());
        let area = format!(
            "{},{} {}x{}",
            region.x, region.y, region.width, region.height
        );
        let child = record(&area, &path)?;
        let (stop, stopped) = oneshot::channel();
        *self.phase() = Phase::Recording(stop);
        self.state.update(|system| system.recording = true);
        let recorder = self.clone();
        tokio::spawn(async move {
            let result = finish(child, stopped, &path).await;
            recorder.state.update(|system| system.recording = false);
            *recorder.phase() = Phase::Idle;
            if let Err(error) = &result {
                tracing::warn!("the recording failed: {error:#}");
            }
            if let Err(error) = tell(result, &path, &home).await {
                tracing::info!("cannot show a notification: {error:#}");
            }
        });
        Ok(true)
    }
}

fn record(area: &str, path: &Path) -> Result<Child> {
    let mut command = std::process::Command::new(PROGRAM);
    // Browsers and phones can only play this pixel format. The default speed of the encoder is too
    // low for a large display.
    command
        .args(["-c", "libx264", "-x", "yuv420p", "-p", "preset=veryfast"])
        // Without `-D`, the program waits for a change in the area, and cannot stop before that.
        .args(["-D", "-r", "60"])
        .args(["-g", area, "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // Nobody could see or stop the recording after the end of the core.
    // SAFETY: `prctl` is safe between `fork` and `exec`.
    unsafe {
        command
            .pre_exec(|| set_parent_process_death_signal(Some(Signal::TERM)).map_err(Into::into));
    }
    let child = Command::from(command).spawn();
    child.with_context(|| format!("cannot start {PROGRAM}"))
}

/// Waits for the end of the program, and stops it when the user wants this.
async fn finish(child: Child, stopped: oneshot::Receiver<()>, path: &Path) -> Result<()> {
    let id = child.id().and_then(|id| Pid::from_raw(id as i32));
    let output = child.wait_with_output();
    tokio::pin!(output);
    let output = tokio::select! {
        biased;
        output = &mut output => output,
        _ = stopped => {
            // The program is not finished, so the ID still belongs to it.
            if let Some(id) = id {
                kill_process(id, Signal::TERM)?;
            }
            output.await
        }
    };
    check(&output?, path)
}

fn check(output: &Output, path: &Path) -> Result<()> {
    let errors = String::from_utf8_lossy(&output.stderr);
    let error = errors.lines().rfind(|line| !line.trim().is_empty());
    let error = error.unwrap_or("there is no video");
    let has_video = std::fs::metadata(path).is_ok_and(|file| file.len() > 0);
    ensure!(output.status.success() && has_video, "{PROGRAM}: {error}");
    Ok(())
}

async fn tell(result: Result<()>, path: &Path, home: &Path) -> Result<()> {
    let (title, text) = match result {
        Ok(()) => ("Recording saved", short(path, home).display().to_string()),
        Err(error) => ("The recording failed", format!("{error:#}")),
    };
    let message = Message {
        app: "Tatami",
        icon: "video-x-generic",
        title,
        text: &text,
        ..Message::default()
    };
    notifications::send(&Connection::session().await?, message).await?;
    Ok(())
}

/// The path from the home directory.
fn short(path: &Path, home: &Path) -> PathBuf {
    path.strip_prefix(home)
        .map_or_else(|_| path.into(), |path| Path::new("~").join(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(script: &str) -> Child {
        let mut command = Command::new("sh");
        let command = command.args(["-c", script]).stdin(Stdio::null());
        let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
        command.spawn().unwrap()
    }

    #[tokio::test]
    async fn the_program_can_write_the_end_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("video");
        let script = format!(
            "trap 'echo end > {}; exit 0' TERM; echo ready; while :; do sleep 0.01; done",
            path.display()
        );
        let mut child = program(&script);
        // The program must have its trap before the signal.
        let mut ready = [0; 5];
        let mut stdout = child.stdout.take().unwrap();
        tokio::io::AsyncReadExt::read_exact(&mut stdout, &mut ready)
            .await
            .unwrap();
        let (stop, stopped) = oneshot::channel();
        stop.send(()).unwrap();
        finish(child, stopped, &path).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"end\n");
    }

    #[tokio::test]
    async fn an_error_has_the_last_message_of_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let (_stop, stopped) = oneshot::channel();
        let child = program("echo first >&2; echo 'no encoder' >&2; echo >&2; exit 1");
        let error = finish(child, stopped, &dir.path().join("video")).await;
        assert_eq!(error.unwrap_err().to_string(), "wf-recorder: no encoder");
    }

    #[test]
    fn a_path_starts_at_the_home_directory() {
        let short = |path: &str| short(Path::new(path), Path::new("/home/user"));
        assert_eq!(
            short("/home/user/Videos/a.mp4"),
            Path::new("~/Videos/a.mp4")
        );
        assert_eq!(short("/tmp/a.mp4"), Path::new("/tmp/a.mp4"));
    }
}
