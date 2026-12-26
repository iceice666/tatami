//! The mirror in niri. niri has no mirror of its own, so the program `wl-mirror` shows it.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{Mutex, Notify, oneshot};
use tokio::task::JoinHandle;

use super::{Mirror, Region};

#[derive(Default)]
pub struct WlMirror {
    running: Mutex<Option<Running>>,
    /// The user closed the window of the program, or it had an error.
    pub stopped: Arc<Notify>,
}

struct Running {
    mirror: Mirror,
    /// `Child::wait` closes the input that is inside `Child`, so the input must be separate.
    commands: ChildStdin,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl WlMirror {
    /// Starts, changes, or stops the mirror.
    pub async fn show(&self, mirror: Option<Mirror>) -> Result<()> {
        let mut running = self.running.lock().await;
        if let (Some(old), Some(new)) = (running.as_mut(), &mirror)
            && (&old.mirror.source, &old.mirror.target) == (&new.source, &new.target)
        {
            return old.change(new).await;
        }
        if let Some(old) = running.take() {
            drop(old.stop);
            let _ = old.task.await;
        }
        if let Some(mirror) = mirror {
            let mut new = self.start(&mirror).await?;
            new.change(&mirror).await?;
            *running = Some(new);
        }
        Ok(())
    }

    async fn start(&self, mirror: &Mirror) -> Result<Running> {
        let mut child = Command::new("wl-mirror")
            .args(["--stream", "--fullscreen-output"])
            .args([&mirror.target, &mirror.source])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("cannot run wl-mirror")?;
        let commands = child.stdin.take().context("wl-mirror has no input")?;
        // It stops immediately if it cannot read the screen.
        let start = tokio::time::timeout(Duration::from_millis(700), child.wait()).await;
        let mut stderr = child.stderr.take().context("wl-mirror has no output")?;
        if start.is_ok() {
            let mut error = String::new();
            let _ = stderr.read_to_string(&mut error).await;
            let error = error.lines().last().unwrap_or("it stopped").to_owned();
            bail!("wl-mirror: {error}");
        }
        // Read the output, so that the program never waits for it.
        tokio::spawn(async move {
            let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
        });
        let (stop, stopped) = oneshot::channel::<()>();
        let notify = self.stopped.clone();
        let task = tokio::spawn(async move {
            tokio::select! {
                _ = child.wait() => notify.notify_one(),
                _ = stopped => drop(child.kill().await),
            }
        });
        Ok(Running {
            mirror: Mirror {
                region: None,
                frozen: false,
                ..mirror.clone()
            },
            commands,
            stop,
            task,
        })
    }
}

impl Running {
    async fn change(&mut self, new: &Mirror) -> Result<()> {
        if self.mirror.region != new.region {
            let options = new.region.map_or("--no-region".into(), region_option);
            self.tell(&options).await?;
        }
        if self.mirror.frozen != new.frozen {
            let option = if new.frozen { "--freeze" } else { "--unfreeze" };
            self.tell(option).await?;
        }
        self.mirror = new.clone();
        Ok(())
    }

    async fn tell(&mut self, options: &str) -> Result<()> {
        let options = format!("{options}\n");
        self.commands.write_all(options.as_bytes()).await?;
        Ok(self.commands.flush().await?)
    }
}

fn region_option(region: Region) -> String {
    let Region {
        x,
        y,
        width,
        height,
    } = region;
    format!("--region '{x},{y} {width}x{height}'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_gets_the_region_of_slurp() {
        let region: Region = "-10,20 300x400".parse().unwrap();
        assert_eq!(region_option(region), "--region '-10,20 300x400'");
        assert!("10,20".parse::<Region>().is_err());
        assert!("1,2 0x5".parse::<Region>().is_err());
    }
}
