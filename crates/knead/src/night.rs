//! Night light. A program such as hyprsunset says how each screen should be
//! tinted, over the protocol Hyprland made for it, and the graphics chip does
//! the rest.

use std::collections::HashMap;

use smithay::{
    output::Output,
    reexports::wayland_server::{
        Client, DataInit, DisplayHandle, New, Resource, backend::ClientId,
    },
    wayland::{Dispatch2, GlobalDispatch2},
};

use crate::{sandbox::trusted, state::Knead};

/// Made from the protocol file, which belongs to Hyprland.
#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unused_imports,
    unused_unsafe,
    unused_variables,
    missing_docs,
    clippy::all,
    clippy::pedantic
)]
mod protocol {
    use wayland_server;
    use wayland_server::protocol::*;

    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/hyprland-ctm-control-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_server_code!("protocols/hyprland-ctm-control-v1.xml");
}

use protocol::hyprland_ctm_control_manager_v1::{
    Error, HyprlandCtmControlManagerV1 as Manager, Request,
};

/// How much of each colour goes into each, row by row.
pub type Matrix = [f64; 9];

#[derive(Default)]
pub struct Night {
    /// Only one program at a time.
    manager: Option<Manager>,
    asked: HashMap<String, Matrix>,
}

pub struct Global;
pub struct Control;

impl Night {
    pub fn new(display: &DisplayHandle) -> Self {
        display.create_global::<Knead, Manager, _>(2, Global);
        Self::default()
    }
}

impl GlobalDispatch2<Manager, Knead> for Global {
    fn bind(
        &self,
        state: &mut Knead,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Manager>,
        init: &mut DataInit<'_, Knead>,
    ) {
        let manager = init.init(resource, Control);
        if state.night.manager.as_ref().is_some_and(Resource::is_alive) {
            if manager.version() >= 2 {
                manager.blocked();
            }
            return;
        }
        state.night.manager = Some(manager);
    }

    fn can_view(&self, client: &Client) -> bool {
        trusted(client)
    }
}

impl Dispatch2<Manager, Knead> for Control {
    fn request(
        &self,
        state: &mut Knead,
        _: &Client,
        manager: &Manager,
        request: Request,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Knead>,
    ) {
        if state.night.manager.as_ref() != Some(manager) {
            return;
        }
        match request {
            Request::SetCtmForOutput {
                output,
                mat0,
                mat1,
                mat2,
                mat3,
                mat4,
                mat5,
                mat6,
                mat7,
                mat8,
            } => {
                let matrix = [mat0, mat1, mat2, mat3, mat4, mat5, mat6, mat7, mat8];
                if matrix.iter().any(|n| !n.is_finite() || *n < 0.0) {
                    manager.post_error(Error::InvalidMatrix, "every number must be 0 or more");
                    return;
                }
                if let Some(output) = Output::from_resource(&output) {
                    state.night.asked.insert(output.name(), matrix);
                }
            }
            Request::Commit => {
                let asked = std::mem::take(&mut state.night.asked);
                state.tint_screens(asked);
            }
            Request::Destroy => {}
        }
    }

    fn destroyed(&self, state: &mut Knead, _: ClientId, manager: &Manager) {
        if state.night.manager.as_ref() == Some(manager) {
            state.night = Night::default();
            state.tint_screens(HashMap::new());
        }
    }
}

impl Knead {
    /// Screens that are not named go back to their own colours.
    fn tint_screens(&mut self, tints: HashMap<String, Matrix>) {
        if let Some(screen) = self.gfx.screen() {
            screen.set_tints(tints);
            self.on_each(Self::queue_redraw);
        }
    }
}
