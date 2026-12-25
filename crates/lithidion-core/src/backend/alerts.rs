//! Desktop notifications about updates: new firmware, and apps updated or with updates. Each kind
//! keeps one notification, replaced as more arrive until it is clicked, dismissed, or the window
//! opens.

use std::collections::HashMap;
use tokio::sync::mpsc;
use zbus::zvariant::Value;

const DEST: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Firmware,
    Apps,
}

impl Kind {
    /// The window's tab a click opens.
    pub fn tab(self) -> &'static str {
        match self {
            Kind::Firmware => "watch",
            Kind::Apps => "apps",
        }
    }
}

#[derive(Debug)]
pub enum Alert {
    Firmware {
        watch: String,
        tag: String,
    },
    /// `installed`: updated already, else available.
    App {
        watch: String,
        title: String,
        version: String,
        installed: bool,
    },
    /// The window opened: every notification is taken down.
    Clear,
}

/// The apps in one notification, for one watch.
#[derive(Debug, Default, PartialEq)]
struct Apps {
    watch: String,
    installed: bool,
    /// Title and version, each app once.
    list: Vec<(String, String)>,
}

impl Apps {
    fn add(&mut self, watch: &str, title: &str, version: &str, installed: bool) {
        if self.watch != watch || self.installed != installed {
            *self = Apps { watch: watch.to_string(), installed, list: Vec::new() };
        }
        self.list.retain(|(t, _)| t != title);
        self.list.push((title.to_string(), version.to_string()));
    }

    fn message(&self) -> String {
        let w = &self.watch;
        match (self.list.as_slice(), self.installed) {
            ([(title, version)], true) => format!("{w}: {title} has been updated to version {version}"),
            ([(title, version)], false) => format!("{w}: {title} has an update to version {version} available"),
            (list, true) => format!("{w}: {} apps have been updated", list.len()),
            (list, false) => format!("{w}: {} apps have updates available", list.len()),
        }
    }
}

/// Runs the notifications; a click sends its kind on `clicked`.
pub fn spawn(clicked: mpsc::UnboundedSender<Kind>) -> mpsc::UnboundedSender<Alert> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        if let Err(e) = run(rx, clicked).await {
            tracing::warn!(error = format!("{e:#}"), "no update notifications");
        }
    });
    tx
}

async fn run(mut alerts: mpsc::UnboundedReceiver<Alert>, clicked: mpsc::UnboundedSender<Kind>) -> zbus::Result<()> {
    use futures::StreamExt;
    let conn = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(&conn, DEST, PATH, DEST).await?;
    let mut actions = proxy.receive_signal("ActionInvoked").await?;
    let mut closed = proxy.receive_signal("NotificationClosed").await?;
    let mut shown: HashMap<Kind, u32> = HashMap::new();
    let mut apps = Apps::default();
    loop {
        tokio::select! {
            a = alerts.recv() => {
                let Some(a) = a else { return Ok(()) };
                let (kind, summary) = match a {
                    Alert::Firmware { watch, tag } => (Kind::Firmware, format!("{watch}: PebbleOS {} is available", tag.trim_start_matches('v'))),
                    Alert::App { watch, title, version, installed } => {
                        apps.add(&watch, &title, &version, installed);
                        (Kind::Apps, apps.message())
                    }
                    Alert::Clear => {
                        for (_, id) in shown.drain() {
                            let _: zbus::Result<()> = proxy.call("CloseNotification", &(id,)).await;
                        }
                        apps = Apps::default();
                        continue;
                    }
                };
                let hints: HashMap<&str, Value> = HashMap::from([("desktop-entry", Value::from(crate::APP_ID))]);
                let replaces = shown.get(&kind).copied().unwrap_or(0);
                let r: zbus::Result<u32> = proxy
                    .call("Notify", &("Lithidion", replaces, crate::APP_ID, summary.as_str(), "", vec!["default", "Open"], hints, -1i32))
                    .await;
                match r {
                    Ok(id) => {
                        shown.insert(kind, id);
                    }
                    Err(e) => tracing::warn!(error = %e, "update notification not shown"),
                }
            }
            Some(m) = actions.next() => {
                let Ok((id, action)) = m.body().deserialize::<(u32, String)>() else { continue };
                if let Some(kind) = shown.iter().find(|(_, i)| **i == id).map(|(k, _)| *k) {
                    if action == "default" {
                        let _ = clicked.send(kind);
                    }
                }
            }
            Some(m) = closed.next() => {
                let Ok((id, _reason)) = m.body().deserialize::<(u32, u32)>() else { continue };
                if let Some(kind) = shown.iter().find(|(_, i)| **i == id).map(|(k, _)| *k) {
                    shown.remove(&kind);
                    if kind == Kind::Apps {
                        apps = Apps::default();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_gather_until_acknowledged() {
        let mut a = Apps::default();
        a.add("Pebble Time 2", "TimeStyle", "8.2", true);
        assert_eq!(a.message(), "Pebble Time 2: TimeStyle has been updated to version 8.2");
        a.add("Pebble Time 2", "Timer+", "4.5", true);
        a.add("Pebble Time 2", "TimeStyle", "8.3", true);
        assert_eq!(a.message(), "Pebble Time 2: 2 apps have been updated");
        a.add("Pebble Time 2", "Breathe", "2.7", false);
        assert_eq!(a.message(), "Pebble Time 2: Breathe has an update to version 2.7 available");
        a.add("Pebble Time 2", "Timer+", "4.5", false);
        assert_eq!(a.message(), "Pebble Time 2: 2 apps have updates available");
    }
}
