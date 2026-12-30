//! Drives, phones and network shares, from GIO's volume monitor (udisks2 and GVfs behind it),
//! the way Nautilus lists them. GIO's monitor only updates on the thread whose main loop owns
//! it, so it lives on a thread of its own: the windows get plain snapshots and send commands
//! (mount, unmount, eject, connect to a server) back.
//!
//! A mount that asks for a password or a decision (an encrypted drive, a server login, an
//! unknown host key) hands the question to the window, which answers it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use crate::network::Found;
use gio::prelude::*;
use gpui_kit::{App, AppContext as _, Context, Entity, EventEmitter, Global};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceKind {
    Disk,
    Removable,
    Optical,
    Phone,
    Camera,
    Network,
}

impl DeviceKind {
    pub fn lucide(self) -> &'static str {
        match self {
            DeviceKind::Disk => "hard-drive",
            DeviceKind::Removable => "usb",
            DeviceKind::Optical => "disc",
            DeviceKind::Phone => "smartphone",
            DeviceKind::Camera => "camera",
            DeviceKind::Network => "server",
        }
    }
}

/// A drive, volume or mount, as the sidebar shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    /// Where it is mounted, when it is (GVfs mounts show up under `/run/user/$uid/gvfs`).
    pub mount: Option<PathBuf>,
    pub can_mount: bool,
    pub can_unmount: bool,
    pub can_eject: bool,
}

/// A question a mount asks.
#[derive(Clone, Debug)]
pub enum Ask {
    Password {
        message: String,
        username: Option<String>,
        domain: Option<String>,
        need_username: bool,
        need_domain: bool,
        anonymous_ok: bool,
        can_save: bool,
        reply: smol::channel::Sender<Option<Credentials>>,
    },
    Question {
        message: String,
        choices: Vec<String>,
        reply: smol::channel::Sender<Option<usize>>,
    },
}

#[derive(Clone, Debug, Default)]
pub struct Credentials {
    pub username: String,
    pub password: String,
    pub domain: String,
    pub anonymous: bool,
    pub remember: bool,
}

enum Command {
    Mount { id: String, done: smol::channel::Sender<Result<PathBuf, String>> },
    Unmount { id: String, eject: bool, done: smol::channel::Sender<Result<(), String>> },
    MountUri { uri: String, done: smol::channel::Sender<Result<PathBuf, String>> },
    Browse { uri: String, done: smol::channel::Sender<Result<Vec<Found>, String>> },
}

pub struct Devices {
    pub list: Vec<Device>,
    commands: smol::channel::Sender<Command>,
}

pub enum DevicesEvent {
    Ask(Ask),
}

impl EventEmitter<DevicesEvent> for Devices {}

pub struct DevicesHandle(pub Entity<Devices>);

impl Global for DevicesHandle {}

pub fn entity(cx: &App) -> Entity<Devices> {
    cx.global::<DevicesHandle>().0.clone()
}

/// Start the GIO thread and keep the device list current.
pub fn init(cx: &mut App) {
    let (snap_tx, snap_rx) = smol::channel::unbounded::<Vec<Device>>();
    let (ask_tx, ask_rx) = smol::channel::unbounded::<Ask>();
    let (cmd_tx, cmd_rx) = smol::channel::unbounded::<Command>();
    std::thread::Builder::new()
        .name("kista-gio".into())
        .spawn(move || run(snap_tx, ask_tx, cmd_rx))
        .expect("start the GIO thread");
    let devices = cx.new(|_| Devices { list: Vec::new(), commands: cmd_tx });
    cx.set_global(DevicesHandle(devices.clone()));
    let weak = devices.downgrade();
    cx.spawn(async move |cx| {
        while let Ok(list) = snap_rx.recv().await {
            let alive = weak.update(cx, |d, cx| {
                d.list = list;
                cx.notify();
            });
            if alive.is_err() {
                break;
            }
        }
    })
    .detach();
    let weak = devices.downgrade();
    cx.spawn(async move |cx| {
        while let Ok(ask) = ask_rx.recv().await {
            let _ = weak.update(cx, |_, cx| cx.emit(DevicesEvent::Ask(ask)));
        }
    })
    .detach();
}

impl Devices {
    pub fn mount(&self, id: &str) -> smol::channel::Receiver<Result<PathBuf, String>> {
        let (done, rx) = smol::channel::bounded(1);
        let _ = self.commands.try_send(Command::Mount { id: id.into(), done });
        rx
    }

    pub fn unmount(&self, id: &str, eject: bool) -> smol::channel::Receiver<Result<(), String>> {
        let (done, rx) = smol::channel::bounded(1);
        let _ = self.commands.try_send(Command::Unmount { id: id.into(), eject, done });
        rx
    }

    pub fn mount_uri(&self, uri: &str) -> smol::channel::Receiver<Result<PathBuf, String>> {
        let (done, rx) = smol::channel::bounded(1);
        let _ = self.commands.try_send(Command::MountUri { uri: uri.into(), done });
        rx
    }

    /// What is on the network (`network:///`), or a server's shares (`smb://nas/`), which are
    /// connected to first when they need it.
    pub fn browse(&self, uri: &str) -> smol::channel::Receiver<Result<Vec<Found>, String>> {
        let (done, rx) = smol::channel::bounded(1);
        let _ = self.commands.try_send(Command::Browse { uri: uri.into(), done });
        rx
    }
}

/// What the GIO thread knows by id.
#[derive(Default)]
struct Known {
    volumes: HashMap<String, gio::Volume>,
    mounts: HashMap<String, gio::Mount>,
}

fn run(
    snap_tx: smol::channel::Sender<Vec<Device>>,
    ask_tx: smol::channel::Sender<Ask>,
    cmd_rx: smol::channel::Receiver<Command>,
) {
    let ctx = glib::MainContext::new();
    let _ = ctx.with_thread_default(|| {
        let monitor = gio::VolumeMonitor::get();
        let known = Rc::new(RefCell::new(Known::default()));
        let send = {
            let monitor = monitor.clone();
            let known = known.clone();
            Rc::new(move || {
                let (list, new_known) = snapshot(&monitor);
                *known.borrow_mut() = new_known;
                let _ = snap_tx.try_send(list);
            })
        };
        macro_rules! on {
            ($connect:ident) => {{
                let send = send.clone();
                monitor.$connect(move |_, _| send());
            }};
        }
        on!(connect_mount_added);
        on!(connect_mount_removed);
        on!(connect_mount_changed);
        on!(connect_volume_added);
        on!(connect_volume_removed);
        on!(connect_volume_changed);
        on!(connect_drive_connected);
        on!(connect_drive_disconnected);
        on!(connect_drive_changed);
        send();

        let ctx2 = ctx.clone();
        ctx.spawn_local(async move {
            while let Ok(cmd) = cmd_rx.recv().await {
                handle(cmd, &known, &ask_tx, &ctx2);
            }
        });
        glib::MainLoop::new(Some(&ctx), false).run();
    });
}

fn icon_names(icon: &gio::Icon) -> Vec<String> {
    icon.downcast_ref::<gio::ThemedIcon>()
        .map(|t| t.names().iter().map(|n| n.to_string()).collect())
        .unwrap_or_default()
}

fn kind_of(icon: &gio::Icon, removable: bool, remote: bool) -> DeviceKind {
    let names = icon_names(icon).join(" ");
    if remote || names.contains("network") || names.contains("folder-remote") {
        DeviceKind::Network
    } else if names.contains("phone") || names.contains("multimedia-player") {
        DeviceKind::Phone
    } else if names.contains("camera") {
        DeviceKind::Camera
    } else if names.contains("optical") || names.contains("cdrom") || names.contains("disc") {
        DeviceKind::Optical
    } else if removable || names.contains("usb") || names.contains("removable") || names.contains("media-flash") {
        DeviceKind::Removable
    } else {
        DeviceKind::Disk
    }
}

fn snapshot(monitor: &gio::VolumeMonitor) -> (Vec<Device>, Known) {
    let mut known = Known::default();
    let mut list = Vec::new();
    for volume in monitor.volumes() {
        let id = volume
            .uuid()
            .or_else(|| volume.identifier("unix-device"))
            .or_else(|| volume.identifier("class"))
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("volume:{}", volume.name()));
        let mount = volume.get_mount();
        let removable = volume.drive().is_some_and(|d| d.is_removable() || d.is_media_removable());
        let path = mount.as_ref().and_then(|m| m.root().path());
        let can_unmount = mount.as_ref().is_some_and(|m| m.can_unmount());
        let can_eject = volume.can_eject() || mount.as_ref().is_some_and(|m| m.can_eject());
        list.push(Device {
            id: id.clone(),
            name: volume.name().to_string(),
            kind: kind_of(&volume.icon(), removable, false),
            mount: path,
            can_mount: volume.can_mount() && mount.is_none(),
            can_unmount,
            can_eject,
        });
        if let Some(m) = mount {
            known.mounts.insert(id.clone(), m);
        }
        known.volumes.insert(id, volume);
    }
    // Mounts without a volume: network shares, phones over GVfs, and the like.
    for mount in monitor.mounts() {
        if mount.volume().is_some() || mount.is_shadowed() {
            continue;
        }
        let root = mount.root();
        let id = format!("mount:{}", root.uri());
        let remote = !root.has_uri_scheme("file");
        list.push(Device {
            id: id.clone(),
            name: mount.name().to_string(),
            kind: kind_of(
                &mount.icon(),
                false,
                remote && !root.has_uri_scheme("mtp") && !root.has_uri_scheme("gphoto2") && !root.has_uri_scheme("afc"),
            ),
            mount: root.path(),
            can_mount: false,
            can_unmount: mount.can_unmount(),
            can_eject: mount.can_eject(),
        });
        known.mounts.insert(id, mount);
    }
    (list, known)
}

/// A mount operation whose questions go to the window.
fn operation(ask_tx: &smol::channel::Sender<Ask>, ctx: &glib::MainContext) -> gio::MountOperation {
    let op = gio::MountOperation::new();
    {
        let ask_tx = ask_tx.clone();
        let ctx = ctx.clone();
        op.connect_ask_password(move |op, message, user, domain, flags| {
            let (reply, rx) = smol::channel::bounded(1);
            let ask = Ask::Password {
                message: message.to_string(),
                username: (!user.is_empty()).then(|| user.to_string()),
                domain: (!domain.is_empty()).then(|| domain.to_string()),
                need_username: flags.contains(gio::AskPasswordFlags::NEED_USERNAME),
                need_domain: flags.contains(gio::AskPasswordFlags::NEED_DOMAIN),
                anonymous_ok: flags.contains(gio::AskPasswordFlags::ANONYMOUS_SUPPORTED),
                can_save: flags.contains(gio::AskPasswordFlags::SAVING_SUPPORTED),
                reply,
            };
            if ask_tx.try_send(ask).is_err() {
                op.reply(gio::MountOperationResult::Aborted);
                return;
            }
            let op = op.clone();
            ctx.spawn_local(async move {
                match rx.recv().await.ok().flatten() {
                    Some(c) => {
                        if c.anonymous {
                            op.set_anonymous(true);
                        } else {
                            op.set_username(Some(&c.username));
                            op.set_password(Some(&c.password));
                            if !c.domain.is_empty() {
                                op.set_domain(Some(&c.domain));
                            }
                        }
                        op.set_password_save(if c.remember {
                            gio::PasswordSave::Permanently
                        } else {
                            gio::PasswordSave::Never
                        });
                        op.reply(gio::MountOperationResult::Handled);
                    }
                    None => op.reply(gio::MountOperationResult::Aborted),
                }
            });
        });
    }
    {
        let ask_tx = ask_tx.clone();
        let ctx = ctx.clone();
        op.connect_local("ask-question", false, move |values| {
            let op = values.first()?.get::<gio::MountOperation>().ok()?;
            let message = values.get(1).and_then(|v| v.get::<String>().ok()).unwrap_or_default();
            let choices: Vec<String> = values
                .get(2)
                .and_then(|v| v.get::<glib::StrV>().ok())
                .map(|v| v.iter().map(|s| s.to_string()).collect())
                .unwrap_or_default();
            let (reply, rx) = smol::channel::bounded(1);
            if ask_tx.try_send(Ask::Question { message, choices, reply }).is_err() {
                op.reply(gio::MountOperationResult::Aborted);
                return None;
            }
            ctx.spawn_local(async move {
                match rx.recv().await.ok().flatten() {
                    Some(choice) => {
                        op.set_choice(choice as i32);
                        op.reply(gio::MountOperationResult::Handled);
                    }
                    None => op.reply(gio::MountOperationResult::Aborted),
                }
            });
            None
        });
    }
    op
}

fn handle(cmd: Command, known: &Rc<RefCell<Known>>, ask_tx: &smol::channel::Sender<Ask>, ctx: &glib::MainContext) {
    match cmd {
        Command::Mount { id, done } => {
            let volume = known.borrow().volumes.get(&id).cloned();
            let Some(volume) = volume else {
                let _ = done.try_send(Err("That drive isn't there any more.".into()));
                return;
            };
            let op = operation(ask_tx, ctx);
            let v = volume.clone();
            volume.mount(gio::MountMountFlags::NONE, Some(&op), gio::Cancellable::NONE, move |result| {
                let answer = match result {
                    Ok(()) => v
                        .get_mount()
                        .and_then(|m| m.root().path())
                        .ok_or_else(|| "Mounted, but it has no folder.".to_string()),
                    Err(e) => Err(error_text(&e)),
                };
                let _ = done.try_send(answer);
            });
        }
        Command::Unmount { id, eject, done } => {
            let (mount, volume) = {
                let k = known.borrow();
                (k.mounts.get(&id).cloned(), k.volumes.get(&id).cloned())
            };
            let op = operation(ask_tx, ctx);
            let reply = move |result: Result<(), glib::Error>| {
                let _ = done.try_send(result.map_err(|e| error_text(&e)));
            };
            match (eject, mount, volume) {
                (true, Some(m), _) if m.can_eject() => {
                    m.eject_with_operation(gio::MountUnmountFlags::NONE, Some(&op), gio::Cancellable::NONE, reply)
                }
                (true, _, Some(v)) if v.can_eject() => {
                    v.eject_with_operation(gio::MountUnmountFlags::NONE, Some(&op), gio::Cancellable::NONE, reply)
                }
                (_, Some(m), _) => {
                    m.unmount_with_operation(gio::MountUnmountFlags::NONE, Some(&op), gio::Cancellable::NONE, reply)
                }
                _ => reply(Err(glib::Error::new(gio::IOErrorEnum::NotMounted, "It isn't mounted."))),
            }
        }
        Command::MountUri { uri, done } => {
            let file = gio::File::for_uri(&uri);
            let op = operation(ask_tx, ctx);
            let f = file.clone();
            file.mount_enclosing_volume(gio::MountMountFlags::NONE, Some(&op), gio::Cancellable::NONE, move |result| {
                let ok = match result {
                    Ok(()) => true,
                    Err(e) if e.matches(gio::IOErrorEnum::AlreadyMounted) => true,
                    Err(e) => {
                        let _ = done.try_send(Err(error_text(&e)));
                        return;
                    }
                };
                if ok {
                    let _ = done.try_send(f.path().ok_or_else(|| {
                        "Connected, but GVfs has no local folder for it (is gvfs-fuse running?).".to_string()
                    }));
                }
            });
        }
        Command::Browse { uri, done } => {
            let op = operation(ask_tx, ctx);
            ctx.spawn_local(async move {
                let _ = done.try_send(browse(&uri, &op).await.map_err(|e| error_text(&e)));
            });
        }
    }
}

async fn browse(uri: &str, op: &gio::MountOperation) -> Result<Vec<Found>, glib::Error> {
    match children(uri).await {
        Err(e) if e.matches(gio::IOErrorEnum::NotMounted) => {
            let dir = gio::File::for_uri(uri);
            match dir.mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(op)).await {
                Err(e) if !e.matches(gio::IOErrorEnum::AlreadyMounted) => Err(e),
                _ => children(uri).await,
            }
        }
        other => other,
    }
}

/// What an address holds. This uses GIO's blocking calls on a worker thread: with its async ones,
/// GVfs never answers a second listing from the same service.
async fn children(uri: &str) -> Result<Vec<Found>, glib::Error> {
    let uri = uri.to_string();
    let list = move || {
        let dir = gio::File::for_uri(&uri);
        let children = dir.enumerate_children(
            "standard::name,standard::display-name,standard::target-uri",
            gio::FileQueryInfoFlags::NONE,
            gio::Cancellable::NONE,
        )?;
        let mut found = Vec::new();
        for info in children {
            let info = info?;
            let target = info
                .attribute_string("standard::target-uri")
                .map(|t| crate::network::with_port(&uri, &t))
                .unwrap_or_else(|| dir.child(info.name()).uri().to_string());
            found.push(Found { name: info.display_name().to_string(), uri: target });
        }
        Ok(crate::network::tidy(found))
    };
    gio::spawn_blocking(list)
        .await
        .unwrap_or_else(|_| Err(glib::Error::new(gio::IOErrorEnum::Failed, "The listing stopped.")))
}

fn error_text(e: &glib::Error) -> String {
    if e.matches(gio::IOErrorEnum::FailedHandled) || e.matches(gio::IOErrorEnum::Cancelled) {
        "Cancelled".into()
    } else {
        e.message().to_string()
    }
}

/// Free and total bytes on the file system holding `path`.
pub fn space(path: &std::path::Path) -> Option<(u64, u64)> {
    let info = gio::File::for_path(path)
        .query_filesystem_info("filesystem::free,filesystem::size", gio::Cancellable::NONE)
        .ok()?;
    Some((info.attribute_uint64("filesystem::free"), info.attribute_uint64("filesystem::size")))
}

/// What a folder's file system is called and whether it is remote, for the properties.
pub fn filesystem(path: &std::path::Path) -> Option<(String, bool)> {
    let info = gio::File::for_path(path)
        .query_filesystem_info("filesystem::type,filesystem::remote", gio::Cancellable::NONE)
        .ok()?;
    Some((
        info.attribute_string("filesystem::type").map(|s| s.to_string()).unwrap_or_default(),
        info.boolean("filesystem::remote"),
    ))
}

/// Whether `path` is on a remote file system (a network share, a phone over GVfs).
pub fn is_remote(path: &std::path::Path) -> bool {
    path.starts_with(format!("/run/user/{}/gvfs", uid())) || filesystem(path).is_some_and(|(_, remote)| remote)
}

fn uid() -> u32 {
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

#[allow(dead_code)]
fn _assert_context_type(_: &mut Context<Devices>) {}
