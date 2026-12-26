//! Desktop notifications about updates: new firmware, and apps updated or with updates. Each kind
//! keeps one notification, replaced as more arrive until it is clicked, dismissed, or the window
//! opens.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tokio::sync::mpsc;
use zbus::zvariant::Value;

const DEST: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    Firmware,
    Apps,
    Languages,
}

impl Kind {
    /// The window's tab a click opens.
    pub fn tab(self) -> &'static str {
        match self {
            Kind::Firmware => "watch",
            Kind::Apps => "apps",
            Kind::Languages => "watch",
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
    /// `installed`: updated already, else available.
    Language {
        watch: String,
        name: String,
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
    /// Language packs instead of apps; their versions mean nothing to people.
    languages: bool,
    /// Title and version, each app once.
    list: Vec<(String, String)>,
}

impl Apps {
    fn add(&mut self, watch: &str, title: &str, version: &str, installed: bool) {
        if self.watch != watch || self.installed != installed {
            *self = Apps { watch: watch.to_string(), installed, languages: self.languages, list: Vec::new() };
        }
        self.list.retain(|(t, _)| t != title);
        self.list.push((title.to_string(), version.to_string()));
    }

    fn message(&self) -> String {
        let w = &self.watch;
        if self.languages {
            return match (self.list.as_slice(), self.installed) {
                ([(name, _)], true) => format!("{w}: {name} has been updated"),
                ([(name, _)], false) => format!("{w}: {name} has an update available"),
                (list, true) => format!("{w}: {} languages have been updated", list.len()),
                (list, false) => format!("{w}: {} languages have updates available", list.len()),
            };
        }
        match (self.list.as_slice(), self.installed) {
            ([(title, version)], true) => format!("{w}: {title} has been updated to version {version}"),
            ([(title, version)], false) => format!("{w}: {title} has an update to version {version} available"),
            (list, true) => format!("{w}: {} apps have been updated", list.len()),
            (list, false) => format!("{w}: {} apps have updates available", list.len()),
        }
    }
}

/// The notifications posted, kept across restarts so a later service still knows them.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ids {
    /// The one still showing for each kind, replaced by the next.
    shown: HashMap<Kind, u32>,
    /// Every one posted since the window last opened, for clicks that come after a close.
    posted: HashMap<u32, Kind>,
}

#[derive(Debug)]
pub enum Report {
    Clicked(Kind),
    Ids(Ids),
}

/// Runs the notifications, starting from `ids`.
pub fn spawn(ids: Ids, reports: mpsc::UnboundedSender<Report>) -> mpsc::UnboundedSender<Alert> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        if let Err(e) = run(rx, ids, reports).await {
            tracing::warn!(error = format!("{e:#}"), "no update notifications");
        }
    });
    tx
}

async fn run(mut alerts: mpsc::UnboundedReceiver<Alert>, mut ids: Ids, reports: mpsc::UnboundedSender<Report>) -> zbus::Result<()> {
    use futures::StreamExt;
    let conn = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(&conn, DEST, PATH, DEST).await?;
    let mut actions = proxy.receive_signal("ActionInvoked").await?;
    let mut closed = proxy.receive_signal("NotificationClosed").await?;
    let mut apps = Apps::default();
    let new_languages = || Apps { languages: true, ..Apps::default() };
    let mut languages = new_languages();
    loop {
        let before = ids.clone();
        tokio::select! {
            a = alerts.recv() => {
                let Some(a) = a else { return Ok(()) };
                let (kind, summary) = match a {
                    Alert::Firmware { watch, tag } => (Kind::Firmware, format!("{watch}: PebbleOS {} is available", tag.trim_start_matches('v'))),
                    Alert::App { watch, title, version, installed } => {
                        apps.add(&watch, &title, &version, installed);
                        (Kind::Apps, apps.message())
                    }
                    Alert::Language { watch, name, installed } => {
                        languages.add(&watch, &name, "", installed);
                        (Kind::Languages, languages.message())
                    }
                    Alert::Clear => {
                        for (_, id) in ids.shown.drain() {
                            let _: zbus::Result<()> = proxy.call("CloseNotification", &(id,)).await;
                        }
                        ids.posted.clear();
                        apps = Apps::default();
                        languages = new_languages();
                        let _ = reports.send(Report::Ids(ids.clone()));
                        continue;
                    }
                };
                let hints: HashMap<&str, Value> = HashMap::from([("desktop-entry", Value::from(crate::APP_ID))]);
                let replaces = ids.shown.get(&kind).copied().unwrap_or(0);
                let r: zbus::Result<u32> = proxy
                    .call("Notify", &("Lithidion", replaces, crate::APP_ID, summary.as_str(), "", vec!["default", "Open"], hints, -1i32))
                    .await;
                match r {
                    Ok(id) => {
                        ids.shown.insert(kind, id);
                        ids.posted.insert(id, kind);
                    }
                    Err(e) => tracing::warn!(error = %e, "update notification not shown"),
                }
            }
            Some(m) = actions.next() => {
                let Ok((id, action)) = m.body().deserialize::<(u32, String)>() else { continue };
                if let (Some(kind), "default") = (ids.posted.get(&id).copied(), action.as_str()) {
                    let _ = reports.send(Report::Clicked(kind));
                }
            }
            Some(m) = closed.next() => {
                let Ok((id, _reason)) = m.body().deserialize::<(u32, u32)>() else { continue };
                if let Some(kind) = ids.shown.iter().find(|(_, i)| **i == id).map(|(k, _)| *k) {
                    ids.shown.remove(&kind);
                    if kind == Kind::Apps {
                        apps = Apps::default();
                    }
                    if kind == Kind::Languages {
                        languages = new_languages();
                    }
                }
            }
        }
        if ids != before {
            let _ = reports.send(Report::Ids(ids.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a session bus of its own: `dbus-run-session -- cargo test -- --ignored clicks`.
    #[tokio::test]
    #[ignore]
    async fn clicks_count_after_a_close_and_a_restart() {
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::time::Duration;
        struct Server(AtomicU32);
        #[zbus::interface(name = "org.freedesktop.Notifications")]
        impl Server {
            #[allow(clippy::too_many_arguments)]
            fn notify(
                &self,
                _a: String,
                _r: u32,
                _i: String,
                _s: String,
                _b: String,
                _ac: Vec<String>,
                _h: HashMap<String, zbus::zvariant::OwnedValue>,
                _t: i32,
            ) -> u32 {
                self.0.fetch_add(1, Ordering::Relaxed) + 1
            }
            fn close_notification(&self, _id: u32) {}
            #[zbus(signal)]
            async fn action_invoked(e: &zbus::object_server::SignalEmitter<'_>, id: u32, key: &str) -> zbus::Result<()>;
            #[zbus(signal)]
            async fn notification_closed(e: &zbus::object_server::SignalEmitter<'_>, id: u32, reason: u32) -> zbus::Result<()>;
        }
        let server = zbus::connection::Builder::session()
            .unwrap()
            .name(DEST)
            .unwrap()
            .serve_at(PATH, Server(AtomicU32::new(0)))
            .unwrap()
            .build()
            .await
            .unwrap();
        let emitter = zbus::object_server::SignalEmitter::new(&server, PATH).unwrap();
        let tap = async |id: u32| {
            // As servers do: the click, then the close, at once.
            Server::action_invoked(&emitter, id, "default").await.unwrap();
            Server::notification_closed(&emitter, id, 2).await.unwrap();
        };
        let next = async |rx: &mut mpsc::UnboundedReceiver<Report>| {
            tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.expect("no report").unwrap()
        };

        let (tx, mut rx) = mpsc::unbounded_channel();
        let alerts = spawn(Ids::default(), tx);
        tokio::time::sleep(Duration::from_millis(300)).await;
        alerts.send(Alert::Firmware { watch: "Pebble".into(), tag: "v4.5".into() }).unwrap();
        let Report::Ids(ids) = next(&mut rx).await else { panic!("no ids") };
        for _ in 0..20 {
            tap(1).await;
            let mut clicked = false;
            while let Ok(Some(r)) = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await {
                clicked |= matches!(r, Report::Clicked(Kind::Firmware));
            }
            assert!(clicked, "a click was lost");
        }
        drop(alerts);

        // A later service, from the ids the first one saved.
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _alerts = spawn(ids, tx);
        tokio::time::sleep(Duration::from_millis(300)).await;
        tap(1).await;
        assert!(matches!(next(&mut rx).await, Report::Clicked(Kind::Firmware)));
    }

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
