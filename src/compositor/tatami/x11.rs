//! The X11 apps. `xwayland-satellite` runs the X11 server, and shows its windows as Wayland windows.
//!
//! It starts when the first X11 app connects. The steps are the same as in niri 26.04
//! (`utils/xwayland/`). Copyright: Ivan Molodetskikh and the niri contributors, GPL-3.0-or-later.

use std::fs::{DirBuilder, OpenOptions, symlink_metadata};
use std::io::{ErrorKind, Write};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{SocketAddr, UnixListener};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, ensure};
use smithay::reexports::calloop::channel::{self, Sender};
use smithay::reexports::calloop::generic::Generic;
use smithay::reexports::calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use smithay::reexports::rustix::io::{FdFlags, fcntl_setfd};
use smithay::reexports::rustix::process::getuid;

use super::State;

const PROGRAM: &str = "xwayland-satellite";
const SOCKETS: &str = "/tmp/.X11-unix";
/// The number of displays to try.
const DISPLAYS: u32 = 50;

/// Removes the file at the end.
struct OwnFile(PathBuf);

impl Drop for OwnFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub struct X11 {
    /// The value for `DISPLAY`.
    pub display: String,
    /// The socket without a file, and the one with a file. An app can use each of them.
    sockets: [UnixListener; 2],
    /// They wait for the first app.
    watches: [Option<RegistrationToken>; 2],
    /// The X11 server stopped.
    stopped: Sender<()>,
    _files: [OwnFile; 2],
}

/// The directory must belong to the system or to the user, and other users must not be able to
/// remove our socket.
fn check_directory() -> Result<()> {
    match DirBuilder::new().mode(0o1777).create(SOCKETS) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
            return Err(error).context(format!("cannot create {SOCKETS}"));
        }
        Ok(()) => return Ok(()),
        Err(_) => {}
    }
    let (directory, parent) = (symlink_metadata(SOCKETS)?, symlink_metadata("/tmp")?);
    let is_safe = directory.is_dir()
        && [parent.uid(), getuid().as_raw()].contains(&directory.uid())
        && directory.mode() & 0o1022 == 0o1022;
    ensure!(is_safe, "{SOCKETS} has the wrong owner or permissions");
    Ok(())
}

/// The lock file tells the other X11 servers that this display is in use.
fn lock_display(number: u32) -> Result<OwnFile> {
    let path = PathBuf::from(format!("/tmp/.X{number}-lock"));
    // The lock file stays if its server did not stop correctly.
    let owner = std::fs::read_to_string(&path).ok();
    let owner = owner.and_then(|owner| owner.trim().parse::<u32>().ok());
    if owner.is_some_and(|owner| !Path::new(&format!("/proc/{owner}")).exists()) {
        let _ = std::fs::remove_file(&path);
    }
    let mut options = OpenOptions::new();
    let file = options.write(true).create_new(true).mode(0o444).open(&path);
    let mut file = file?;
    let lock = OwnFile(path);
    writeln!(file, "{:>10}", std::process::id())?;
    Ok(lock)
}

fn open_sockets(number: u32) -> Result<([UnixListener; 2], OwnFile)> {
    let path = format!("{SOCKETS}/X{number}");
    let without_file = UnixListener::bind_addr(&SocketAddr::from_abstract_name(&path)?)?;
    // The lock file belongs to us, so an old socket has no server.
    let _ = std::fs::remove_file(&path);
    let with_file = UnixListener::bind(&path)?;
    Ok(([without_file, with_file], OwnFile(path.into())))
}

/// Old versions of the program cannot start on demand.
fn check_program() -> Result<()> {
    let mut command = Command::new(PROGRAM);
    let status = command
        .args([":0", "--test-listenfd-support"])
        .env_remove("DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let status = status.with_context(|| format!("cannot start {PROGRAM}"))?;
    ensure!(status.success(), "{PROGRAM} is too old");
    Ok(())
}

pub fn open(events: &LoopHandle<'static, State>) -> Result<X11> {
    check_program()?;
    check_directory()?;
    let (stopped, messages) = channel::channel();
    let mut displays = 0..DISPLAYS;
    let (number, lock, (sockets, socket)) = displays
        .find_map(|number| {
            let lock = lock_display(number).ok()?;
            Some((number, lock, open_sockets(number).ok()?))
        })
        .context("there is no free X11 display")?;
    let source = events.insert_source(messages, |event, (), state| {
        if let channel::Event::Msg(()) = event {
            state.wait_for_x11();
        }
    });
    source.map_err(|error| anyhow!("{error}"))?;
    Ok(X11 {
        display: format!(":{number}"),
        sockets,
        watches: [None, None],
        stopped,
        _files: [lock, socket],
    })
}

/// Closes the connections that wait. If the X11 server cannot start, they would start it again and
/// again.
fn refuse_waiting(socket: &UnixListener) -> std::io::Result<()> {
    socket.set_nonblocking(true)?;
    while socket.accept().is_ok() {}
    socket.set_nonblocking(false)
}

impl State {
    /// Starts the X11 server when the next app connects.
    pub fn wait_for_x11(&mut self) {
        let Some(x11) = &mut self.x11 else {
            return;
        };
        for (index, socket) in x11.sockets.iter().enumerate() {
            let watch = refuse_waiting(socket).and_then(|()| {
                let source = Generic::new(socket.try_clone()?, Interest::READ, Mode::Level);
                let source = self.events.insert_source(source, move |_, _, state| {
                    state.start_x11(index);
                    Ok(PostAction::Remove)
                });
                source.map_err(std::io::Error::other)
            });
            match watch {
                Ok(watch) => x11.watches[index] = Some(watch),
                Err(error) => tracing::warn!("cannot wait for X11 apps: {error}"),
            }
        }
    }

    /// `index` is the socket with the new app. Its watch ends itself.
    fn start_x11(&mut self, index: usize) {
        let mut command = self.process(PROGRAM);
        let Some(x11) = &mut self.x11 else {
            return;
        };
        x11.watches[index] = None;
        for watch in x11.watches.iter_mut().filter_map(Option::take) {
            self.events.remove(watch);
        }
        tracing::debug!("an X11 app connects to {}", x11.display);
        let sockets: std::io::Result<Vec<_>> =
            x11.sockets.iter().map(UnixListener::try_clone).collect();
        let sockets = match sockets {
            Ok(sockets) => sockets,
            Err(error) => {
                tracing::warn!("cannot start {PROGRAM}: {error}");
                return;
            }
        };
        command
            .arg(&x11.display)
            .env_remove("DISPLAY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let numbers = [sockets[0].as_raw_fd(), sockets[1].as_raw_fd()];
        for number in numbers {
            command.arg("-listenfd").arg(number.to_string());
        }
        // SAFETY: `fcntl` is safe between `fork` and `exec`, and the sockets are open until the
        // process started.
        unsafe {
            command.pre_exec(move || {
                for number in numbers {
                    // The new program must get the sockets.
                    fcntl_setfd(BorrowedFd::borrow_raw(number), FdFlags::empty())?;
                }
                Ok(())
            });
        }
        let stopped = x11.stopped.clone();
        std::thread::spawn(move || {
            let child = command.spawn();
            drop(sockets);
            match child.and_then(|mut child| child.wait()) {
                Ok(status) => tracing::info!("{PROGRAM} stopped: {status}"),
                Err(error) => tracing::warn!("cannot start {PROGRAM}: {error}"),
            }
            let _ = stopped.send(());
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_server_can_lock_a_display() {
        // No real X11 server uses this number.
        let number = 40_000 + std::process::id() % 10_000;
        let lock = lock_display(number).unwrap();
        let path = lock.0.clone();
        assert!(lock_display(number).is_err());
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.len(), 11);
        assert_eq!(text.trim(), std::process::id().to_string());
        drop(lock);
        assert!(!path.exists());
        // No process has this number.
        std::fs::write(&path, "4294967295\n").unwrap();
        assert!(lock_display(number).is_ok());
    }
}
