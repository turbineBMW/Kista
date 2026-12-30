//! Attaching a dialog to the window of the app that asked for it, which is another process: the
//! app exports its window through xdg-foreign, and the portal passes the name along. The
//! compositor then floats the dialog over that window.

use std::ffi::c_void;

use gpui_kit::Window;
use raw_window_handle::{HasDisplayHandle as _, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy as _, QueueHandle,
    backend::{Backend, ObjectId},
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_surface::WlSurface},
};
use wayland_protocols::xdg::foreign::zv2::client::{
    zxdg_imported_v2::{Event as ImportedEvent, ZxdgImportedV2},
    zxdg_importer_v2::ZxdgImporterV2,
};

/// The tie between a dialog and its parent, which lasts as long as this does.
pub struct Parent {
    imported: ZxdgImportedV2,
    connection: Connection,
    _queue: EventQueue<State>,
}

impl Drop for Parent {
    fn drop(&mut self) {
        self.imported.destroy();
        let _ = self.connection.flush();
    }
}

/// Make the exported window `handle` the parent of `window`. `None` when there's no such window
/// or the compositor can't; the dialog is then a window of its own. Call it before the window's
/// first frame, while the compositor hasn't placed it yet.
pub fn set_parent(window: &Window, handle: &str) -> Option<Parent> {
    let RawDisplayHandle::Wayland(display) = window.display_handle().ok()?.as_raw() else { return None };
    let RawWindowHandle::Wayland(surface) = HasWindowHandle::window_handle(window).ok()?.as_raw() else { return None };
    // Safety: both pointers are gpui's, from this live window. gpui's connection outlives every
    // window, `Parent` is dropped with its window's view, and a foreign backend never closes the
    // display. Requests and events here go through a queue of their own.
    let (backend, surface) = unsafe {
        let backend = Backend::from_foreign_display(display.display.as_ptr().cast());
        let surface = ObjectId::from_ptr(WlSurface::interface(), surface.surface.cast::<c_void>().as_ptr().cast());
        (backend, surface.ok()?)
    };
    let connection = Connection::from_backend(backend);
    let surface = WlSurface::from_id(&connection, surface).ok()?;
    let (globals, mut queue) = registry_queue_init::<State>(&connection).ok()?;
    let importer: ZxdgImporterV2 = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
    let imported = importer.import_toplevel(handle.to_string(), &queue.handle(), ());
    imported.set_parent_of(&surface);
    importer.destroy();
    let mut state = State { gone: false };
    let done = queue.roundtrip(&mut state).is_ok();
    let parent = Parent { imported, connection, _queue: queue };
    (done && !state.gone).then_some(parent)
}

struct State {
    /// The compositor knows no window by that name.
    gone: bool,
}

impl Dispatch<ZxdgImportedV2, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZxdgImportedV2,
        event: ImportedEvent,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ImportedEvent::Destroyed = event {
            state.gone = true;
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(State: ignore ZxdgImporterV2);
