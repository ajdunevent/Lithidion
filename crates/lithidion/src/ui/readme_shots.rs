//! The README's and metainfo's screenshots, from sample data: `build-aux/screenshots.sh`.

use crate::backend::health::{Day, DayDetail, HeartRate, Night, Sleep, SleepBlock, Totals, View};
use crate::backend::{Command, Event, LinkState, SessionInfo, Transport, Update};
use crate::store::{App, AppKind, NotifyApp, NotifyEntry, NotifyMode, OnWatch, Outcome, Watch, WatchApp};
use adw::prelude::*;
use chrono::Local;
use pebble_protocol::health::{Session, SessionKind};
use std::time::{Duration, Instant};

fn spin(seconds: u64) {
    let ctx = glib::MainContext::default();
    let end = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < end {
        ctx.iteration(false);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The window with rounded corners, a hairline border, and a shadow, as on the desktop.
fn shoot(window: &adw::ApplicationWindow, name: &str) {
    use gtk::{gdk, graphene, gsk};
    spin(2);
    let (w, h) = (window.width() as f32, window.height() as f32);
    let paintable = gtk::WidgetPaintable::new(Some(window));
    let inner = gtk::Snapshot::new();
    paintable.snapshot(&inner, w as f64, h as f64);
    let node = inner.to_node().expect("the window draws");
    const MARGIN: f32 = 32.0;
    let frame = gsk::RoundedRect::from_rect(graphene::Rect::new(0.0, 0.0, w, h), 12.0);
    let snapshot = gtk::Snapshot::new();
    snapshot.translate(&graphene::Point::new(MARGIN, MARGIN));
    snapshot.append_outset_shadow(&frame, &gdk::RGBA::new(0.0, 0.0, 0.0, 0.22), 0.0, 3.0, 0.0, 16.0);
    snapshot.push_rounded_clip(&frame);
    snapshot.append_node(&node);
    snapshot.pop();
    snapshot.append_border(&frame, &[1.0; 4], &[gdk::RGBA::new(0.0, 0.0, 0.0, 0.14); 4]);
    let area = graphene::Rect::new(0.0, 0.0, w + 2.0 * MARGIN, h + 2.0 * MARGIN);
    let texture = window.native().unwrap().renderer().unwrap().render_texture(snapshot.to_node().unwrap(), Some(&area));
    let dir = std::env::var("LITHIDION_SCREENSHOTS").expect("LITHIDION_SCREENSHOTS names the folder");
    texture.save_to_png(std::path::Path::new(&dir).join(name)).unwrap();
}

fn find<W: IsA<gtk::Widget>>(root: &gtk::Widget, test: &impl Fn(&W) -> bool) -> Option<W> {
    if let Some(w) = root.downcast_ref::<W>().filter(|w| test(w)) {
        return Some(w.clone());
    }
    let mut child = root.first_child();
    while let Some(c) = child {
        if let Some(found) = find(&c, test) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn row(window: &adw::ApplicationWindow, title: &str) -> adw::ActionRow {
    find::<adw::ActionRow>(window.upcast_ref(), &|r| r.title() == title && r.is_mapped()).unwrap_or_else(|| panic!("no {title} row"))
}

fn app(uuid: &str, kind: AppKind, title: &str, developer: &str, version: &str, image: &str, script: bool) -> App {
    App {
        uuid: uuid.parse().unwrap(),
        kind,
        title: title.into(),
        developer: developer.into(),
        version: version.into(),
        hidden: false,
        store: None,
        image: Some(format!("https://assets2.rebble.io/exact/{image}")),
        added: 0,
        script,
        configurable: script,
        requested: None,
    }
}

fn snapshot() -> Vec<Event> {
    let now = Local::now();
    let today = now.date_naive();
    let midnight = crate::backend::health::midnight(today);
    let watch = Watch {
        id: 1,
        address: "D4:3A:2C:51:7E:09".into(),
        model: Some(31),
        hardware: Some(18),
        serial: Some("Q402645T0019".into()),
        board: Some("obelix_pvt".into()),
        firmware: Some("v4.47.0".into()),
        recovery_firmware: Some("v4.47.0".into()),
        language: Some("en_US".into()),
        added: midnight - 40 * 86_400,
        last_connected: Some(now.timestamp()),
        profile: 1,
        nickname: None,
    };
    let apps: Vec<WatchApp> = [
        app(
            "4368ffa4-f0fb-4823-90be-f754b076bdaa",
            AppKind::Watchface,
            "TimeStyle",
            "Freakified",
            "8.1.0",
            "200x228/6ae9947c6b40480009b703d3",
            true,
        ),
        app(
            "76baedb2-a8a0-45f7-a5d1-2bb0bd981dd9",
            AppKind::Watchface,
            "Katzenmond",
            "Moonlit Paws",
            "5.1.0",
            "200x228/6b24329dbf7dce000abfd326",
            true,
        ),
        app(
            "5e1f5034-b8f6-4b96-b77b-75a5aca1841b",
            AppKind::Watchface,
            "Loupe",
            "astosia",
            "1.2.0",
            "200x228/6b09cb09d0da3200097e7cb3",
            false,
        ),
        app(
            "17bf83aa-88a9-459a-a6e5-60aa60e1dc07",
            AppKind::Watchapp,
            "Timer+",
            "Ycleptic Studios",
            "4.4",
            "144x144/69a75344a8c9110009b7434c",
            false,
        ),
        app(
            "6697ec29-6b8b-4cfa-8282-bee5d2df6831",
            AppKind::Watchapp,
            "Hey, Hydrate",
            "ShumM",
            "1.2.1",
            "144x144/6aff888d04a7820009cee322",
            true,
        ),
        app(
            "5d19cf9c-f432-4ed4-b666-6ee3777dcdf6",
            AppKind::Watchapp,
            "Breathe",
            "cheeseisdisgusting",
            "2.60",
            "144x144/w0L3HXOSvOd6dxyoR4pA",
            true,
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, app)| WatchApp { app, position: i as i64, state: OnWatch::Inserted })
    .collect();
    let notify = |id: &str, name: &str, mode| NotifyApp {
        id: id.into(),
        name: name.into(),
        mode,
        last_seen: now.timestamp(),
        icon: Some(id.into()),
    };
    let entry = |app: &str, title: &str, body: &str, ago: i64, outcome| NotifyEntry {
        app: app.into(),
        icon: Some(app.into()),
        title: title.into(),
        body: body.into(),
        time: now.timestamp() - ago,
        outcome,
    };
    vec![
        Event::Profiles {
            list: vec![crate::backend::ProfileInfo { id: 1, name: "Alex".into(), watches: vec!["Pebble Time 2".into()] }],
            active: Some(1),
        },
        Event::Watches { watches: vec![watch], active: Some(1) },
        Event::Link(LinkState::Connected),
        Event::Battery(Some(80)),
        Event::Session(Some(SessionInfo {
            transport: Transport::ReversedV2,
            ppog_version: 1,
            tx_window: 25,
            rx_window: 25,
            recovery_mode: false,
            unfaithful: Some(false),
            capabilities: Vec::new(),
            running_app: Some("4368ffa4-f0fb-4823-90be-f754b076bdaa".parse().unwrap()),
            firmware_slot: None,
        })),
        Event::Firmware(Update::UpToDate),
        Event::AppUpdates(
            apps.iter()
                .filter(|a| ["Timer+", "Breathe"].contains(&a.app.title.as_str()))
                .map(|a| crate::appstore::StoreApp {
                    source: crate::appstore::Source::Rebble,
                    id: String::new(),
                    uuid: a.app.uuid,
                    kind: crate::appstore::Kind::Watchapp,
                    title: a.app.title.clone(),
                    author: a.app.developer.clone(),
                    description: String::new(),
                    version: if a.app.title == "Timer+" { "4.5".into() } else { "2.61".into() },
                    pbw: None,
                    hearts: 0,
                    list_image: a.app.image.clone(),
                    screenshots: Vec::new(),
                    changelog: Vec::new(),
                    website: None,
                    source_code: None,
                    category: String::new(),
                    requested: None,
                })
                .collect(),
        ),
        Event::Apps(apps),
        Event::NotificationsEnabled(true),
        Event::PhoneQuiet(false),
        Event::NotifyApps(vec![
            notify("sm.puri.Chatty", "Chats", NotifyMode::Always),
            notify("org.gnome.Calls", "Calls", NotifyMode::Always),
            notify("org.gnome.Calendar", "Calendar", NotifyMode::On),
            notify("org.gnome.Geary", "Geary", NotifyMode::On),
            notify("dev.geopjr.Tuba", "Tuba", NotifyMode::Off),
        ]),
        Event::NotifyHistory(vec![
            entry("sm.puri.Chatty", "Sam", "Dinner at 7? I'll grab the bread", 4 * 60, Outcome::Sent),
            entry("org.gnome.Calendar", "Dentist", "Tomorrow at 9:30", 52 * 60, Outcome::Sent),
            entry("org.gnome.Geary", "Library", "Your hold is ready for pickup", 3 * 3600, Outcome::SentQuietly),
            entry("dev.geopjr.Tuba", "New follower", "@pebblefan followed you", 5 * 3600, Outcome::AppOff),
        ]),
        Event::Health(Some(Box::new(health()))),
        Event::WatchPrefs(Box::new(crate::backend::watch_prefs::View {
            watch: 1,
            values: Default::default(),
            clock: Default::default(),
            supported: true,
            platform: Some(pebble_protocol::hardware::AppPlatform::Emery),
        })),
        Event::Settings(Box::new(crate::settings::View {
            general: Default::default(),
            units: crate::units::Units::System,
            launch_with_chooser: false,
            pictures: true,
            catalog_sources: crate::appstore::Source::ALL.to_vec(),
            calendars: vec!["Personal".into(), "Work".into()],
            weather: crate::settings::WeatherSettings {
                provider: crate::backend::weather::Provider::from_key(""),
                here: true,
                places: vec![crate::backend::weather::Place { name: "Portland, Oregon".into(), latitude: 45.52, longitude: -122.68 }],
            },
            network: Vec::new(),
            permissions: Default::default(),
            screenshot_folder: None,
            auto_update_apps: false,
            notify_firmware: true,
            notify_app_updates: true,
            auto_update_languages: false,
            notify_language_updates: true,
        })),
    ]
}

fn health() -> View {
    let today = Local::now().date_naive();
    let midnight = crate::backend::health::midnight(today);
    let week = (0..7)
        .map(|i| Day {
            date: today - chrono::Duration::days(6 - i),
            steps: [6200, 8400, 3100, 11250, 7600, 9800, 6873][i as usize],
            sleep: [7 * 3600, 6 * 3600 + 1800, 8 * 3600, 5 * 3600 + 2400, 7 * 3600 + 900, 8 * 3600 + 1200, 7 * 3600 + 720][i as usize],
        })
        .collect();
    let walk = Session {
        kind: SessionKind::Walk,
        start: (midnight + 8 * 3600) as u32,
        seconds: 1920,
        utc_to_local: 0,
        steps: 3400,
        active_kcal: 120,
        resting_kcal: 40,
        distance_m: 2400,
    };
    View {
        profile: 1,
        today: day_totals(),
        heart_rate: HeartRate { latest: Some((midnight + 13 * 3600, 72)), low: Some(54), high: Some(121), resting: Some(56) },
        night: Some(night(midnight)),
        week,
        activities: vec![
            walk,
            Session { kind: SessionKind::Run, start: walk.start - 86_400, seconds: 1500, steps: 4100, distance_m: 4200, ..walk },
        ],
        span: Some((midnight - 40 * 86_400, midnight + 13 * 3600)),
        settings: crate::settings::HealthSettings { step_goal: Some(8000), sleep_goal: Some(7 * 3600 + 1800), ..Default::default() },
        has_heart_rate: true,
        five_minutes: true,
        settable: true,
    }
}

fn day_totals() -> Totals {
    Totals { steps: 6873, distance_m: 4900, active_minutes: 62, active_kcal: 280, resting_kcal: 1180, minutes: 780 }
}

fn night(midnight: i64) -> Night {
    let total = 7 * 3600 + 720;
    Night { sleeps: vec![Sleep { start: midnight - 3600, end: midnight + 6 * 3600 + 720, total, deep: 6000 }], total, deep: 6000 }
}

fn day() -> DayDetail {
    let today = Local::now().date_naive();
    let (a, b) = (crate::backend::health::midnight(today), crate::backend::health::midnight(today + chrono::Duration::days(1)));
    let hourly = [0, 0, 0, 0, 0, 0, 0, 380, 2940, 410, 260, 340, 610, 1510, 150, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    // Every ten minutes until 14:00: lower while asleep, up for the walks at 8:00 and 13:00.
    let heart_rate = (0..84)
        .map(|i: i64| {
            let m = i * 10;
            let wobble = [0, 3, 1, 4, 2, 5, 1, 3][(i % 8) as usize];
            let bpm = match m {
                0..=370 => 52 + wobble,
                480..=510 => 104 + wobble,
                780..=800 => 98 + wobble,
                _ => 66 + wobble * 2,
            };
            (a + m * 60, bpm as u8)
        })
        .collect();
    let spo2 = (0..7).map(|h| (a + h * 3600 + 900, [96, 97, 95, 97, 98, 96, 97][h as usize])).collect();
    let sleep = vec![
        SleepBlock { start: a - 3600, end: a + 6 * 3600 + 720, deep: false },
        SleepBlock { start: a + 1200, end: a + 3600, deep: true },
        SleepBlock { start: a + 2 * 3600 + 600, end: a + 3 * 3600 + 900, deep: true },
        SleepBlock { start: a + 4 * 3600 + 1800, end: a + 4 * 3600 + 3000, deep: true },
    ];
    DayDetail { profile: 1, date: today, bounds: (a, b), totals: day_totals(), hourly, heart_rate, spo2, night: Some(night(a)), sleep }
}

#[test]
#[ignore]
fn screenshots() {
    adw::init().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    crate::net::set_runtime(rt.handle().clone());
    let app = adw::Application::builder().application_id(crate::APP_ID).flags(gio::ApplicationFlags::NON_UNIQUE).build();
    app.register(gio::Cancellable::NONE).unwrap();
    let (cmd_tx, cmd_rx) = async_channel::unbounded();
    let (evt_tx, evt_rx) = async_channel::unbounded();
    glib::spawn_future_local(async move {
        while let Ok(c) = cmd_rx.recv().await {
            if let Command::HealthDay(_) = c {
                let _ = evt_tx.send(Event::HealthDay(Box::new(day()))).await;
            }
        }
    });
    let window = super::build_window(&app, cmd_tx, evt_rx, snapshot());
    window.set_default_size(390, 780);
    window.present();
    let stack = find::<adw::ViewStack>(window.upcast_ref(), &|_| true).unwrap();
    spin(3);
    shoot(&window, "watch.png");

    stack.set_visible_child_name("apps");
    spin(6);
    shoot(&window, "apps.png");
    row(&window, "Catalog").emit_by_name::<()>("activated", &[]);
    spin(15);
    shoot(&window, "catalog.png");

    stack.set_visible_child_name("notifications");
    shoot(&window, "notifications.png");

    stack.set_visible_child_name("health");
    spin(1);
    let trends = find::<adw::PreferencesGroup>(window.upcast_ref(), &|g| g.title() == "Trends").unwrap();
    let scroller = trends.ancestor(gtk::ScrolledWindow::static_type()).and_downcast::<gtk::ScrolledWindow>().unwrap();
    let top = trends.compute_point(&scroller.child().unwrap(), &gtk::graphene::Point::new(0.0, 0.0)).unwrap().y() as f64;
    scroller.vadjustment().set_value(top - 12.0);
    shoot(&window, "health.png");
    scroller.vadjustment().set_value(0.0);
    row(&window, "Details").emit_by_name::<()>("activated", &[]);
    spin(2);
    shoot(&window, "health-day.png");
}

#[test]
#[ignore]
fn permission_screens() {
    use crate::permissions::{Permission as P, Requested};
    use pebble_protocol::capabilities::Capability;
    adw::init().unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    crate::net::set_runtime(rt.handle().clone());
    let app = adw::Application::builder().application_id(crate::APP_ID).flags(gio::ApplicationFlags::NON_UNIQUE).build();
    app.register(gio::Cancellable::NONE).unwrap();
    let (cmd_tx, _cmd_rx) = async_channel::unbounded();
    let (evt_tx, evt_rx) = async_channel::unbounded();
    let declared = Requested {
        permissions: vec![P::Microphone, P::Health, P::Network, P::HomeNetwork],
        domains: vec!["api.hydrate.example".into()],
        reasons: vec![(P::Health, "To count the sips you take".into())],
    };
    let legacy = Requested { permissions: vec![P::Location, P::LegacyNetwork], ..Default::default() };
    let mut events = snapshot();
    let mut session = None;
    for e in events.iter_mut() {
        match e {
            Event::Apps(list) => {
                for w in list.iter_mut() {
                    w.app.requested = match w.app.title.as_str() {
                        "Hey, Hydrate" => Some(declared.clone()),
                        "Breathe" => Some(legacy.clone()),
                        _ => Some(Requested::default()),
                    };
                }
            }
            Event::Session(Some(s)) => session = Some(s.clone()),
            _ => {}
        }
    }
    let window = super::build_window(&app, cmd_tx, evt_rx, events);
    window.set_default_size(390, 780);
    window.present();
    let stack = find::<adw::ViewStack>(window.upcast_ref(), &|_| true).unwrap();
    let nav = || find::<adw::NavigationView>(window.upcast_ref(), &|n| n.is_mapped()).unwrap();
    let to_group = |title: &str| {
        let g = find::<adw::PreferencesGroup>(window.upcast_ref(), &|g| g.title() == title && g.is_mapped()).unwrap();
        let scroller = g.ancestor(gtk::ScrolledWindow::static_type()).and_downcast::<gtk::ScrolledWindow>().unwrap();
        let top = g.compute_point(&scroller.child().unwrap(), &gtk::graphene::Point::new(0.0, 0.0)).unwrap().y() as f64;
        scroller.vadjustment().set_value(top - 240.0);
    };
    for (watch, caps) in [("old", vec![]), ("new", vec![Capability::AppPermissions])] {
        let mut s = session.clone().unwrap();
        s.capabilities = caps;
        evt_tx.send_blocking(Event::Session(Some(s))).unwrap();
        for (mode, scheme) in [("light", adw::ColorScheme::ForceLight), ("dark", adw::ColorScheme::ForceDark)] {
            adw::StyleManager::default().set_color_scheme(scheme);
            stack.set_visible_child_name("apps");
            spin(2);
            let apps = find::<adw::PreferencesGroup>(window.upcast_ref(), &|g| g.title() == "Apps" && g.is_mapped()).unwrap();
            let scroller = apps.ancestor(gtk::ScrolledWindow::static_type()).and_downcast::<gtk::ScrolledWindow>().unwrap();
            scroller.vadjustment().set_value(scroller.vadjustment().upper());
            shoot(&window, &format!("{watch}-{mode}-apps.png"));
            for title in ["Hey, Hydrate", "Breathe"] {
                row(&window, title).emit_by_name::<()>("activated", &[]);
                spin(2);
                to_group("Permissions");
                shoot(&window, &format!("{watch}-{mode}-{}.png", title.to_lowercase().replace([',', ' '], "")));
                nav().pop();
                spin(1);
            }
            if watch == "new" {
                let (d, switches) = super::permissions::dialog("Hey, Hydrate", &declared, &declared.permissions);
                switches[0].1.set_active(false);
                d.present(Some(&window));
                shoot(&window, &format!("{watch}-{mode}-install.png"));
                d.force_close();
                spin(1);
            }
        }
    }
}
