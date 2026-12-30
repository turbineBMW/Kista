//! Handing files to other programs from the file menu, as Nautilus's extensions did: LocalSend,
//! Omarchy's transcoder, and phones paired with KDE Connect.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;

use gio::prelude::*;

use crate::util::{file_uri, have, spawn_detached};

const TERMINAL: &str = "omarchy-launch-floating-terminal-with-presentation";
const TRANSCODER: &str = "omarchy-transcode";

pub fn can_localsend() -> bool {
    have("localsend")
}

/// Offer files or folders to the devices LocalSend finds.
pub fn localsend(paths: &[PathBuf]) -> Result<(), String> {
    let args = ["--headless".into(), "send".into()].into_iter().chain(paths.iter().map(|p| p.clone().into_os_string()));
    spawn_detached("localsend", args.collect::<Vec<OsString>>(), None)
        .map_err(|e| format!("Couldn't start LocalSend: {e}"))
}

pub fn can_transcode(mime: &str) -> bool {
    (mime.starts_with("image/") || mime.starts_with("video/")) && have(TERMINAL) && have(TRANSCODER)
}

/// Convert pictures and videos in a terminal, which asks for the format and size of each.
pub fn transcode(paths: &[PathBuf]) -> Result<(), String> {
    spawn_detached(TERMINAL, [transcode_command(paths)], None).map_err(|e| format!("Couldn't open a terminal: {e}"))
}

/// The shell command for the terminal, which runs it with `bash -c`.
fn transcode_command(paths: &[PathBuf]) -> OsString {
    let mut command = OsString::new();
    for path in paths {
        if !command.is_empty() {
            command.push("; ");
        }
        command.push(TRANSCODER);
        command.push(" ");
        command.push(glib::shell_quote(path));
    }
    command
}

/// A phone or computer paired with KDE Connect.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

const KDE_CONNECT: &str = "org.kde.kdeconnect";
const KDE_CONNECT_PATH: &str = "/modules/kdeconnect";

/// The paired devices that can be reached now; none when KDE Connect isn't running. Its daemon
/// answers from memory, and one that's stuck is given up on before the menu feels late.
pub fn devices() -> Vec<Device> {
    let answer = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).and_then(|bus| {
        bus.call_sync(
            Some(KDE_CONNECT),
            KDE_CONNECT_PATH,
            "org.kde.kdeconnect.daemon",
            "deviceNames",
            Some(&(true, true).to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            200,
            gio::Cancellable::NONE,
        )
    });
    let names = answer.ok().and_then(|v| v.get::<(HashMap<String, String>,)>()).map(|v| v.0).unwrap_or_default();
    let mut devices: Vec<Device> = names.into_iter().map(|(id, name)| Device { id, name }).collect();
    devices.sort_by_key(|d| (d.name.to_lowercase(), d.id.clone()));
    devices
}

/// Send files to a device. Waits for KDE Connect to take them: run it off the UI thread.
pub fn send_to_device(device: &Device, paths: &[PathBuf]) -> Result<(), String> {
    let failed = |e: glib::Error| format!("Couldn't send to {}: {}", device.name, e.message());
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).map_err(failed)?;
    for path in paths {
        bus.call_sync(
            Some(KDE_CONNECT),
            &format!("{KDE_CONNECT_PATH}/devices/{}/share", device.id),
            "org.kde.kdeconnect.device.share",
            "shareUrl",
            Some(&(file_uri(path),).to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            10_000,
            gio::Cancellable::NONE,
        )
        .map_err(failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcode_names_reach_the_shell_whole() {
        let paths = [PathBuf::from("/tmp/it's $(here).png"), PathBuf::from("/tmp/b; c.mp4")];
        let command = transcode_command(&paths).into_string().unwrap().replace(TRANSCODER, "printf '%s\\n'");
        let out = std::process::Command::new("bash").arg("-c").arg(command).output().unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), "/tmp/it's $(here).png\n/tmp/b; c.mp4\n");
    }

    #[test]
    fn only_pictures_and_videos_transcode() {
        assert!(!can_transcode("text/plain"));
        assert!(!can_transcode("inode/directory"));
    }
}
