//! Receives notifications from apps.

use std::collections::HashMap;

use zbus::{blocking::Connection, interface, zvariant::Value};

use crate::{Message, Sender, knead};

const PATH: &str = "/org/freedesktop/Notifications";
const NAME: &str = "org.freedesktop.Notifications";

#[derive(Debug, Clone, Default)]
pub struct Notice {
    pub id: u32,
    pub app: String,
    pub title: String,
    pub body: String,
    pub at: String,
    pub urgent: bool,
    /// Not kept once it has been shown.
    pub passing: bool,
    /// Key and label.
    pub actions: Vec<(String, String)>,
    /// Milliseconds, 0 to stay, or below 0 for the default.
    pub timeout: i32,
    /// What it sounds like, if not like any other. Empty for silence.
    pub sound: Option<&'static str>,
}

struct Server {
    to: Sender,
    next: u32,
}

/// Bodies may carry simple markup, which is not shown.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let tag = &rest[start..];
        let looks_like_tag = tag[1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '/');
        match tag.find('>').filter(|_| looks_like_tag) {
            Some(end) => rest = &tag[end + 1..],
            None => {
                out.push('<');
                rest = &tag[1..];
            }
        }
    }
    out.push_str(rest);
    for (from, to) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&apos;", "'"),
        ("&amp;", "&"),
    ] {
        out = out.replace(from, to);
    }
    out.trim().chars().take(600).collect()
}

#[interface(name = "org.freedesktop.Notifications")]
impl Server {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &mut self,
        app_name: String,
        replaces_id: u32,
        _app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, Value<'_>>,
        expire_timeout: i32,
    ) -> u32 {
        let id = if replaces_id > 0 {
            replaces_id
        } else {
            self.next = self.next.checked_add(1).unwrap_or(1);
            self.next
        };
        let urgent = matches!(hints.get("urgency"), Some(Value::U8(2)));
        let silent = matches!(hints.get("suppress-sound"), Some(Value::Bool(true)));
        let passing = matches!(hints.get("transient"), Some(Value::Bool(true)));
        let notice = Notice {
            id,
            app: if app_name.is_empty() {
                "Notification".into()
            } else {
                app_name
            },
            title: plain(&summary),
            body: plain(&body),
            at: chrono::Local::now().format("%H:%M").to_string(),
            urgent,
            passing,
            actions: actions
                .as_chunks::<2>()
                .0
                .iter()
                .map(|a| (a[0].clone(), a[1].clone()))
                .collect(),
            timeout: expire_timeout,
            sound: silent.then_some(""),
        };
        let _ = self.to.send(Message::Notice(notice));
        id
    }

    fn close_notification(&self, id: u32) {
        let _ = self.to.send(Message::CloseNotice(id));
    }

    fn get_capabilities(&self) -> Vec<&'static str> {
        vec!["actions", "body", "persistence"]
    }

    fn get_server_information(&self) -> (&'static str, &'static str, &'static str, &'static str) {
        ("bread-shell", "Bread OS", env!("CARGO_PKG_VERSION"), "1.2")
    }
}

/// Fails if another program already shows notifications, which is what
/// happens in a nested session. That one is left alone.
pub fn serve(to: Sender) -> zbus::Result<Connection> {
    zbus::blocking::connection::Builder::session()?
        .serve_at(PATH, Server { to, next: 0 })?
        .replace_existing_names(false)
        .name(NAME)?
        .build()
}

fn signal<B: serde::Serialize + zbus::zvariant::DynamicType>(
    bus: &Connection,
    name: &str,
    body: &B,
) {
    if let Err(error) = bus.emit_signal(None::<&str>, PATH, NAME, name, body) {
        tracing::warn!("{name}: {error}");
    }
}

pub fn acted(bus: &Connection, id: u32, key: &str) {
    // With this the app may come to the front.
    match knead::ask(&serde_json::json!({ "request": "token" })) {
        Ok(Some(serde_json::Value::String(token))) => signal(bus, "ActivationToken", &(id, token)),
        Ok(_) => {}
        Err(error) => tracing::debug!("no token: {error}"),
    }
    signal(bus, "ActionInvoked", &(id, key));
}

/// 1 is expired, 2 dismissed by the user, 3 closed by the app.
pub fn closed(bus: &Connection, id: u32, why: u32) {
    signal(bus, "NotificationClosed", &(id, why));
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn markup_is_removed_but_text_is_kept() {
        assert_eq!(plain("<b>Hi</b> a &amp;lt; b"), "Hi a &lt; b");
        assert_eq!(plain("2 < 3 and <a href='x'>link</a>"), "2 < 3 and link");
        assert_eq!(plain("open <b"), "open <b");
    }
}
