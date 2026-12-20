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

use anyhow::{bail, Result};
use log::{info, warn};
use std::process::Command;
use std::{fs::create_dir_all, process::ExitStatus};
use thiserror::Error;

use crate::cli::util::prevent_running_as_root_on_macos;
use crate::error_eprintln;

#[cfg(target_os = "macos")]
const SERVICE_PLIST_CONTENT: &str = include_str!("../../res/macos/com.federicoterzi.espanso.plist");
#[cfg(target_os = "macos")]
const SERVICE_PLIST_FILE_NAME: &str = "com.federicoterzi.espanso.plist";

pub fn register() -> Result<()> {
    prevent_running_as_root_on_macos();

    if crate::cli::util::is_subject_to_app_translocation_on_macos() {
        error_eprintln!("Unable to register Espanso as service, please move the Espanso.app bundle inside the /Applications directory to proceed.");
        error_eprintln!(
            "For more information, please see: https://github.com/espanso/espanso/issues/844"
        );
        bail!("macOS activated app-translocation on Espanso");
    }

    let home_dir = dirs::home_dir().expect("could not get user home directory");
    let library_dir = home_dir.join("Library");
    let agents_dir = library_dir.join("LaunchAgents");

    // Make sure agents directory exists
    if !agents_dir.exists() {
        create_dir_all(agents_dir.clone())?;
    }

    let plist_file = agents_dir.join(SERVICE_PLIST_FILE_NAME);
    if !plist_file.exists() {
        info!(
            "creating LaunchAgents entry: {}",
            plist_file.to_str().unwrap_or_default()
        );

        let espanso_path = std::env::current_exe()?;
        info!(
            "entry will point to: {}",
            espanso_path.to_str().unwrap_or_default()
        );

        let plist_content = String::from(SERVICE_PLIST_CONTENT).replace(
            "{{{espanso_path}}}",
            espanso_path.to_str().unwrap_or_default(),
        );

        // Copy the user PATH variable and inject it in the Plist file so that
        // it gets loaded by Launchd.
        // To see why this is necessary: https://github.com/espanso/espanso/issues/233
        let user_path = std::env::var("PATH").unwrap_or_else(|_| String::new());
        let plist_content = plist_content.replace("{{{PATH}}}", &user_path);

        std::fs::write(plist_file.clone(), plist_content).expect("Unable to write plist file");
    }

    info!("reloading espanso launchctl entry");

    let service_target = service_target();

    // NOTE: we intentionally avoid the legacy `launchctl unload -w` / `launchctl load -w`
    // flow here. The `-w` flag persists a "Disabled" override in launchd's database,
    // so if the unload succeeds but the subsequent load fails for any reason, the job
    // stays permanently disabled and espanso will never auto-start at login again.
    // Instead:
    //  1. unload any previous instance (best-effort, without touching overrides),
    //  2. explicitly clear any previously persisted "Disabled" override,
    //  3. (re)load the LaunchAgent from the plist.
    if let Err(err) = Command::new("launchctl").args(["bootout", &service_target]).output() {
        warn!("unable to bootout previous launchctl entry: {err}");
    }

    enable_service(&service_target);

    let mut loaded = false;
    let plist_str = plist_file.to_str().unwrap_or_default();
    let domain = format!("gui/{}", unsafe { libc::getuid() });

    // Give launchd a moment to finish tearing down the previous instance, if any.
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }

        if let Ok(output) = Command::new("launchctl")
            .args(["bootstrap", &domain, plist_str])
            .output()
        {
            if output.status.success() || is_service_loaded(&service_target) {
                loaded = true;
                break;
            } else {
                warn!(
                    "launchctl bootstrap attempt {} failed: {}",
                    attempt + 1,
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
        }
    }

    if !loaded {
        // Fallback to the legacy load command (without `-w`, so we never risk
        // leaving the job disabled again).
        let res = Command::new("launchctl").args(["load", plist_str]).status();
        loaded = matches!(res, Ok(status) if status.success());
    }

    if loaded {
        Ok(())
    } else {
        Err(RegisterError::LaunchCtlLoadFailed.into())
    }
}

fn service_target() -> String {
    format!("gui/{}/com.federicoterzi.espanso", unsafe { libc::getuid() })
}

fn enable_service(service_target: &str) {
    if let Err(err) = Command::new("launchctl")
        .args(["enable", service_target])
        .output()
    {
        warn!("unable to enable launchctl entry: {err}");
    }
}

fn is_service_loaded(service_target: &str) -> bool {
    Command::new("launchctl")
        .args(["print", service_target])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn is_service_disabled() -> bool {
    let uid = unsafe { libc::getuid() };
    let output = match Command::new("launchctl")
        .args(["print-disabled", &format!("gui/{uid}")])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return false,
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.lines().any(|line| {
        let line = line.trim();
        line.starts_with("\"com.federicoterzi.espanso\"") && line.ends_with("=> disabled")
    })
}

/// If the user opted into auto-start and the LaunchAgent is registered, make sure
/// launchd hasn't disabled it (e.g. toggled off in the "Login Items" settings or
/// left disabled by a previously failed registration). This is a no-op otherwise.
pub fn ensure_auto_start_enabled() {
    if !is_registered() {
        return;
    }

    if is_service_disabled() {
        info!("the espanso LaunchAgent is disabled in launchd, re-enabling it...");
        enable_service(&service_target());
    }
}

#[derive(Error, Debug)]
pub enum RegisterError {
    #[error("launchctl load failed")]
    LaunchCtlLoadFailed,
}

pub fn unregister() -> Result<()> {
    prevent_running_as_root_on_macos();

    let home_dir = dirs::home_dir().expect("could not get user home directory");
    let library_dir = home_dir.join("Library");
    let agents_dir = library_dir.join("LaunchAgents");

    let plist_file = agents_dir.join(SERVICE_PLIST_FILE_NAME);
    if plist_file.exists() {
        let _res = Command::new("launchctl")
            .args(["bootout", &service_target()])
            .output();

        std::fs::remove_file(&plist_file)?;

        Ok(())
    } else {
        Err(UnregisterError::PlistNotFound.into())
    }
}

#[derive(Error, Debug)]
pub enum UnregisterError {
    #[error("plist entry not found")]
    PlistNotFound,
}

pub fn is_registered() -> bool {
    let home_dir = dirs::home_dir().expect("could not get user home directory");
    let library_dir = home_dir.join("Library");
    let agents_dir = library_dir.join("LaunchAgents");
    let plist_file = agents_dir.join(SERVICE_PLIST_FILE_NAME);
    plist_file.is_file()
}

pub fn start_service() -> Result<()> {
    if !is_registered() {
        eprintln!("Unable to start espanso as a service as it's not been registered.");
        eprintln!("You can either register it first with `espanso service register` or");
        eprintln!("you can run it in unmanaged mode with `espanso service start --unmanaged`");
        eprintln!();
        eprintln!("NOTE: unmanaged mode means espanso does not rely on the system service manager");
        eprintln!("      to run, but as a result, you are in charge of starting/stopping espanso");
        eprintln!("      when needed.");
        return Err(StartError::NotRegistered.into());
    }

    let res = Command::new("launchctl")
        .args(["start", "com.federicoterzi.espanso"])
        .status();

    if let Ok(status) = res {
        if status.success() {
            Ok(())
        } else {
            Err(StartError::LaunchCtlNonZeroExit(status).into())
        }
    } else {
        Err(StartError::LaunchCtlFailure.into())
    }
}

#[derive(Error, Debug)]
pub enum StartError {
    #[error("not registered as a service")]
    NotRegistered,

    #[error("launchctl failed to run")]
    LaunchCtlFailure,

    #[error("launchctl exited with non-zero code `{0}`")]
    LaunchCtlNonZeroExit(ExitStatus),
}
