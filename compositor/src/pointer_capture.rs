//! Pointer confinement (`zwp_pointer_constraints_v1.confine_pointer`) through
//! Android pointer capture.
//!
//! A client that confines the pointer to its surface gets the Android mouse
//! captured by that surface's Activity (`View.requestPointerCapture`):
//! Android hides its own cursor and stops reacting to the screen edges (on
//! DeX, the taskbar and window caption that pop up there), and Kotlin turns
//! the relative motion into positions clamped to the window. Those arrive as
//! ordinary absolute pointer events, so the confined client sees normal
//! `wl_pointer.motion`. Nested compositors (Omarchy's Hyprland) use this to
//! keep the mouse inside their window.
//!
//! Only confinement is supported. A pointer *lock* wants relative events
//! (`zwp_relative_pointer_v1`), which TAWC does not offer, so locks are never
//! activated. The user can always take the mouse back: Kotlin releases
//! capture on Ctrl+Alt and when the window loses focus, and reports it here,
//! which tells the client `unconfined`.

use smithay::input::pointer::PointerHandle;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point};
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
};
use log::info;

use crate::compositor::TawcState;
use crate::host::ActivityId;

/// The one confined surface, if any, and the Activity capturing for it.
#[derive(Default)]
pub(crate) struct CaptureState {
    active: Option<(WlSurface, ActivityId)>,
}

impl PointerConstraintsHandler for TawcState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        let confine = with_pointer_constraint(surface, pointer, |constraint| {
            matches!(constraint.as_deref(), Some(PointerConstraint::Confined(_)))
        });
        if !confine {
            return;
        }
        let Some(activity_id) = crate::event_loop::host_for_surface(self, surface) else {
            return;
        };
        if let Some((old, old_activity)) = self.pointer_capture.active.take() {
            deactivate(self, &old);
            crate::set_pointer_capture_from_native(&old_activity, false);
        }
        with_pointer_constraint(surface, pointer, |constraint| {
            if let Some(constraint) = constraint {
                constraint.activate();
            }
        });
        info!("pointer capture on for {}", activity_id);
        crate::set_pointer_capture_from_native(&activity_id, true);
        self.pointer_capture.active = Some((surface.clone(), activity_id));
    }

    fn remove_constraint(&mut self, surface: &WlSurface, _pointer: &PointerHandle<Self>) {
        let ours = matches!(&self.pointer_capture.active, Some((s, _)) if s == surface);
        if !ours {
            return;
        }
        if let Some((_, activity_id)) = self.pointer_capture.active.take() {
            info!("pointer capture off for {}", activity_id);
            crate::set_pointer_capture_from_native(&activity_id, false);
        }
    }

    fn cursor_position_hint(
        &mut self,
        _surface: &WlSurface,
        _pointer: &PointerHandle<Self>,
        _location: Point<f64, Logical>,
    ) {
    }
}

/// Android gave up the capture for `activity_id` (Ctrl+Alt, focus lost):
/// end the confinement so the client knows the pointer is free again.
pub(crate) fn released(data: &mut TawcState, activity_id: &ActivityId) {
    let ours = matches!(&data.pointer_capture.active, Some((_, a)) if a == activity_id);
    if !ours {
        return;
    }
    if let Some((surface, _)) = data.pointer_capture.active.take() {
        info!("pointer capture released for {}", activity_id);
        deactivate(data, &surface);
    }
}

fn deactivate(data: &mut TawcState, surface: &WlSurface) {
    let Some(pointer) = data.seat.get_pointer() else {
        return;
    };
    with_pointer_constraint(surface, &pointer, |constraint| {
        if let Some(constraint) = constraint {
            constraint.deactivate();
        }
    });
}
