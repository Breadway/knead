//! Apps in a sandbox, such as those from Flatpak, connect through a socket of
//! their own. They are not offered what could watch or control the desktop.

use std::sync::Arc;

use smithay::{
    reexports::wayland_server::Client as WlClient,
    wayland::security_context::{
        SecurityContext, SecurityContextHandler, SecurityContextListenerSource,
    },
};
use tracing::warn;

use crate::state::{Client, Knead};

/// Whether an app may see the whole desktop.
pub fn trusted(client: &WlClient) -> bool {
    client.get_data::<Client>().is_none_or(|c| !c.sandboxed)
}

impl SecurityContextHandler for Knead {
    fn context_created(&mut self, source: SecurityContextListenerSource, _: SecurityContext) {
        let listening = self.handle.insert_source(source, |stream, (), state| {
            state.watch.woke(crate::slow::Why::Sandbox);
            let client = Client {
                sandboxed: true,
                ..Client::default()
            };
            if let Err(error) = state.display.insert_client(stream, Arc::new(client)) {
                warn!("an app in a sandbox could not connect: {error}");
            }
        });
        if let Err(error) = listening {
            warn!("a sandbox could not be set up: {error}");
        }
    }
}
