/*
 * This file is part of espanso.
 *
 * Copyright (C) 2019-2021 Federico Terzi
 *
 * espanso is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * espanso is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with espanso.  If not, see <https://www.gnu.org/licenses/>.
 */

use anyhow::Result;
use fs2::FileExt;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

const DAEMON_LOCK_NAME: &str = "espanso-daemon";
const WORKER_LOCK_NAME: &str = "espanso-worker";

fn lock_file_path(runtime_dir: &Path, name: &str) -> PathBuf {
    runtime_dir.join(format!("{name}.lock"))
}

pub struct Lock {
    lock_file: File,
}

impl Lock {
    #[allow(dead_code)]
    pub fn release(self) -> Result<()> {
        fs2::FileExt::unlock(&self.lock_file)?;
        Ok(())
    }

    fn acquire(runtime_dir: &Path, name: &str) -> Option<Lock> {
        let lock_file_path = lock_file_path(runtime_dir, name);
        // NOTE: we must not truncate the file while opening it, as another process
        // might currently hold the lock and we would erase the PID it stored inside.
        let mut lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(&lock_file_path)
            .unwrap_or_else(|_| {
                panic!(
                    "unable to create reference to lock file: {}",
                    lock_file_path.display()
                )
            });
        if lock_file.try_lock_exclusive().is_ok() {
            // Store the PID of the lock holder so that a stale lock can be
            // attributed (and its orphaned holder terminated) if needed.
            let _ = lock_file.set_len(0);
            let _ = lock_file.write_all(std::process::id().to_string().as_bytes());
            let _ = lock_file.flush();
            Some(Lock { lock_file })
        } else {
            None
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        fs2::FileExt::unlock(&self.lock_file)
            .unwrap_or_else(|_| panic!("unable to unlock lock_file: {:?}", self.lock_file));
    }
}

pub fn acquire_daemon_lock(runtime_dir: &Path) -> Option<Lock> {
    Lock::acquire(runtime_dir, DAEMON_LOCK_NAME)
}

pub fn acquire_worker_lock(runtime_dir: &Path) -> Option<Lock> {
    Lock::acquire(runtime_dir, WORKER_LOCK_NAME)
}

#[cfg(target_os = "macos")]
pub fn clear_daemon_lock(runtime_dir: &Path) -> Result<()> {
    let lock_file_path = lock_file_path(runtime_dir, DAEMON_LOCK_NAME);
    if lock_file_path.exists() {
        std::fs::remove_file(&lock_file_path)?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn read_daemon_lock_pid(runtime_dir: &Path) -> Option<i32> {
    let content = std::fs::read_to_string(lock_file_path(runtime_dir, DAEMON_LOCK_NAME)).ok()?;
    content.trim().parse::<i32>().ok()
}

/// Try to take over the daemon lock from an existing (possibly stale) daemon.
///
/// On macOS, a daemon from a previous login session can survive a logout/login
/// (see GitHub issue #1492), keeping the daemon lock held while no longer serving
/// the current session. A new espanso instance would then be stuck showing the
/// "already running" warning forever (and its main thread would block, making the
/// app appear as "Not Responding").
///
/// This first asks the existing daemon to exit over IPC and waits a few seconds
/// for it to release the lock cleanly; if it doesn't (e.g. it's wedged, or it's an
/// orphan from a previous session), the stale lock file is removed so that a fresh
/// daemon can acquire a new one.
#[cfg(target_os = "macos")]
pub fn take_over_daemon_lock(runtime_dir: &Path) -> Option<Lock> {
    use crate::ipc::{create_ipc_client_to_daemon, IPCEvent};
    use espanso_ipc::IPCClient;
    use log::{error, warn};
    use std::time::{Duration, Instant};

    warn!("daemon lock is held, attempting to take over from a possibly stale daemon...");

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        // Ask the existing daemon to exit. We retry on every iteration because its
        // IPC server might not be ready yet (e.g. two espanso instances started at
        // the same time, such as a Login Item and the LaunchAgent at login).
        match create_ipc_client_to_daemon(runtime_dir) {
            Ok(mut daemon_ipc) => {
                if let Err(err) = daemon_ipc.send_async(IPCEvent::Exit) {
                    error!("unable to send termination signal to daemon process: {err}");
                }
            }
            Err(_) => {}
        }

        if let Some(lock) = acquire_daemon_lock(runtime_dir) {
            return Some(lock);
        }

        if Instant::now() >= deadline {
            break;
        }

        std::thread::sleep(Duration::from_millis(200));
    }

    // The holder did not release the lock (e.g. an unresponsive orphan). Terminate
    // it if we know its PID and clear the stale lock file so that a fresh daemon
    // can acquire a new one; the orphan keeps its now-unlinked lock file and no
    // longer blocks us.
    warn!("stale daemon did not release the lock, clearing the stale lock file");
    if let Some(pid) = read_daemon_lock_pid(runtime_dir) {
        terminate_stale_daemon(pid);
    }
    if let Err(err) = clear_daemon_lock(runtime_dir) {
        error!("unable to clear stale daemon lock file: {err}");
        return None;
    }

    acquire_daemon_lock(runtime_dir)
}

#[cfg(target_os = "macos")]
fn is_espanso_process(pid: i32) -> bool {
    let mut buffer: [u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize] = [0; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let result = unsafe {
        libc::proc_pidpath(
            pid,
            buffer.as_mut_ptr() as *mut libc::c_void,
            buffer.len() as u32,
        )
    };
    if result <= 0 {
        return false;
    }
    let path = String::from_utf8_lossy(&buffer[..result as usize]).to_string();
    path.ends_with("/espanso")
}

#[cfg(target_os = "macos")]
fn terminate_stale_daemon(pid: i32) {
    use log::{info, warn};
    use std::time::{Duration, Instant};

    let current_pid = std::process::id() as i32;
    if pid <= 1 || pid == current_pid {
        return;
    }

    // Guard against reusing the PID for an unrelated process (e.g. after a reboot).
    if !is_espanso_process(pid) {
        warn!("lock file references PID {pid}, which is not an espanso process, skipping termination");
        return;
    }

    info!("terminating stale espanso daemon with PID: {pid}");
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }

    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        if unsafe { libc::kill(pid, 0) } != 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    warn!("stale espanso daemon did not terminate, forcefully killing it...");
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use tempdir::TempDir;

    #[test]
    fn clear_daemon_lock_allows_takeover_while_stale_lock_is_held() {
        let dir = TempDir::new("espansolock").unwrap();
        let runtime = dir.path();

        // An orphaned daemon acquires the lock and keeps holding it.
        let orphan = acquire_daemon_lock(runtime);
        assert!(orphan.is_some());

        // A new daemon can't acquire the lock while the orphan holds it.
        assert!(acquire_daemon_lock(runtime).is_none());

        // Clearing the stale lock file lets the new daemon take over, even
        // though the orphan is still holding its (now unlinked) lock file.
        clear_daemon_lock(runtime).unwrap();
        let takeover = acquire_daemon_lock(runtime);
        assert!(takeover.is_some());

        // Keep the orphan alive until the end so the assertion above proves
        // the inode swap works, not that the orphan simply released.
        drop(orphan);
    }
}
