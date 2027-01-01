//! One Kista process per session, and the desktop's file manager on the session bus.
//!
//! The first launch owns `dev.turbinebmw.Kista` and serves `org.freedesktop.FileManager1` (the
//! interface browsers call for "Show in folder") at `/org/freedesktop/FileManager1`. A later
//! launch finds the name taken, hands its folders and files to the running Kista through that
//! same interface, and exits. Kista also asks for the `org.freedesktop.FileManager1` name itself
//! (taking it over, or queuing behind a file manager that won't let go), and install.sh points
//! D-Bus activation of that name at `kista --service`, so a call starts Kista when it isn't
//! running.

use std::path::PathBuf;

use zbus::fdo::{RequestNameFlags, RequestNameReply};

use crate::places::Location;

pub const APP_NAME: &str = "dev.turbinebmw.Kista";
const FILE_MANAGER_NAME: &str = "org.freedesktop.FileManager1";
const PATH: &str = "/org/freedesktop/FileManager1";

/// Folders to open in a new window, each with an item to select.
pub type Targets = Vec<(Location, Option<PathBuf>)>;

/// What the running Kista is asked to do.
#[derive(Debug, PartialEq)]
pub enum Request {
    /// Open a window with a tab for each target (none: Home).
    Open(Targets),
    /// Open a window on the items' folders and show the items' properties.
    Properties(Targets),
}

/// How this launch starts.
pub enum Start {
    /// This is the one Kista: serve requests from `requests`, and keep `bus` open while running.
    Primary { bus: zbus::Connection, requests: smol::channel::Receiver<Request> },
    /// Another Kista took the request; exit.
    Handed,
    /// No session bus (or it misbehaved): run on our own.
    Alone,
}

struct FileManager1 {
    requests: smol::channel::Sender<Request>,
}

/// <https://www.freedesktop.org/wiki/Specifications/file-manager-interface/>
#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl FileManager1 {
    async fn show_folders(&self, uris: Vec<String>, _startup_id: String) {
        let _ = self.requests.send(Request::Open(crate::resolve(&uris, false))).await;
    }

    async fn show_items(&self, uris: Vec<String>, _startup_id: String) {
        let _ = self.requests.send(Request::Open(items(&uris))).await;
    }

    async fn show_item_properties(&self, uris: Vec<String>, _startup_id: String) {
        let _ = self.requests.send(Request::Properties(items(&uris))).await;
    }
}

/// Items to select, one tab per folder: a tab selects one item, so the first in each folder wins.
fn items(uris: &[String]) -> Targets {
    let mut targets = crate::resolve(uris, true);
    let mut seen = Vec::new();
    targets.retain(|(location, _)| {
        let new = !seen.contains(location);
        if new {
            seen.push(location.clone());
        }
        new
    });
    targets
}

/// Kista's own launches: the whole command line in one call, so a second `kista a b` opens one
/// window with two tabs, as the first launch would.
struct Launches {
    requests: smol::channel::Sender<Request>,
}

#[zbus::interface(name = "dev.turbinebmw.Kista")]
impl Launches {
    /// Each target is a location URI and the `file://` URI to select there, or "".
    async fn open(&self, targets: Vec<(String, String)>, _startup_id: String) {
        let _ = self.requests.send(Request::Open(decode(&targets))).await;
    }
}

/// The URI `location_from_uri` reads back as `location`.
fn location_uri(location: &Location) -> String {
    match location {
        Location::Dir(path) => crate::util::file_uri(path),
        Location::Recent => "recent:///".into(),
        Location::Starred => "starred:///".into(),
        Location::Tag(tag) => tag.uri(),
        Location::Trash => "trash:///".into(),
        Location::Other => "other-locations:///".into(),
        Location::Server(uri) => uri.clone(),
    }
}

fn location_from_uri(uri: &str) -> Option<Location> {
    Some(match uri {
        "recent:///" => Location::Recent,
        "starred:///" => Location::Starred,
        "trash:///" => Location::Trash,
        "other-locations:///" => Location::Other,
        _ if uri.starts_with("tag:") => Location::Tag(crate::tags::Tag::from_uri(uri)?),
        _ if crate::network::is_server(uri) => Location::Server(uri.into()),
        _ => Location::Dir(crate::util::path_from_uri(uri)?),
    })
}

fn encode(targets: &Targets) -> Vec<(String, String)> {
    let item_uri = |item: &Option<PathBuf>| item.as_deref().map(crate::util::file_uri).unwrap_or_default();
    targets.iter().map(|(location, item)| (location_uri(location), item_uri(item))).collect()
}

fn decode(targets: &[(String, String)]) -> Targets {
    let item = |uri: &str| if uri.is_empty() { None } else { crate::util::path_from_uri(uri) };
    targets.iter().filter_map(|(location, select)| Some((location_from_uri(location)?, item(select)))).collect()
}

/// Become the one Kista, or hand `targets` to the one already running. A `service` start (D-Bus
/// activation) has nothing to hand over: when Kista is already running it just exits.
pub fn start(targets: &Targets, service: bool) -> Start {
    match smol::block_on(try_start(targets, service)) {
        Ok(start) => start,
        Err(err) => {
            eprintln!("kista: session bus: {err}; running without single instance");
            Start::Alone
        }
    }
}

async fn try_start(targets: &Targets, service: bool) -> zbus::Result<Start> {
    let (tx, requests) = smol::channel::unbounded();
    // Serve before asking for names, so no call lands on a missing object.
    let bus = zbus::connection::Builder::session()?
        .serve_at(PATH, FileManager1 { requests: tx.clone() })?
        .serve_at(PATH, Launches { requests: tx })?
        .build()
        .await?;
    // zbus reports a name someone else holds as an error, not as a reply.
    let primary = match bus.request_name_with_flags(APP_NAME, RequestNameFlags::DoNotQueue.into()).await {
        Ok(reply) => reply == RequestNameReply::PrimaryOwner,
        Err(zbus::Error::NameTaken) => false,
        Err(err) => return Err(err),
    };
    if !primary {
        if !service {
            hand_off(&bus, targets).await?;
        }
        return Ok(Start::Handed);
    }
    // Queued behind a file manager that won't hand it over, the name comes to Kista when that
    // one exits. Without it, only "Show in folder" stays with the other file manager.
    if let Err(err) = bus.request_name_with_flags(FILE_MANAGER_NAME, RequestNameFlags::ReplaceExisting.into()).await {
        eprintln!("kista: couldn't ask for {FILE_MANAGER_NAME}: {err}");
    }
    Ok(Start::Primary { bus, requests })
}

async fn hand_off(bus: &zbus::Connection, targets: &Targets) -> zbus::Result<()> {
    let proxy = zbus::Proxy::new(bus, APP_NAME, PATH, APP_NAME).await?;
    // A focus token from the launcher, for the running Kista's new window.
    let startup_id = std::env::var("XDG_ACTIVATION_TOKEN").or_else(|_| std::env::var("DESKTOP_STARTUP_ID"));
    proxy.call_method("Open", &(encode(targets), startup_id.unwrap_or_default())).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handed_targets_arrive_unchanged() {
        let targets = vec![
            (Location::Dir("/etc".into()), None),
            (Location::Dir("/etc".into()), Some("/etc/hostname".into())),
            (Location::Dir("/tmp/a b#c".into()), None),
            (Location::Trash, None),
            (Location::Recent, None),
            (Location::Starred, None),
            (Location::Tag(crate::tags::Tag::Cyan), None),
            (Location::Other, None),
            (Location::Server("smb://nas.local:1445/".into()), None),
        ];
        assert_eq!(decode(&encode(&targets)), targets);
    }

    #[test]
    fn show_items_opens_one_tab_per_folder() {
        let uris = vec!["file:///etc/hostname".to_string(), "file:///etc/passwd".to_string()];
        assert_eq!(items(&uris), vec![(Location::Dir("/etc".into()), Some("/etc/hostname".into()))]);
    }
}
