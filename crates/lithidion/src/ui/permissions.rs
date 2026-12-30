//! What an app may do: its page's switches, the question after an install, and the icons in the
//! app list.

use super::state::State;
use crate::backend::Command;
use crate::permissions::{Permission, Requested};
use adw::prelude::*;
use std::rc::Rc;

/// What the connected watch can do about a permission it keeps itself; `None` when the watch
/// enforces it, or no watch is connected.
fn fixed(state: &State, p: Permission) -> Option<(bool, &'static str)> {
    if !p.on_watch() {
        return None;
    }
    let session = state.session.borrow();
    let caps = &session.as_ref()?.capabilities;
    if caps.contains(&pebble_protocol::capabilities::Capability::AppPermissions) {
        return None;
    }
    Some(match p {
        Permission::Health => (true, "Always allowed on this watch"),
        _ => (false, "Not available on this watch"),
    })
}

fn allowed(state: &State, uuid: uuid::Uuid, p: Permission) -> bool {
    if let Some((on, _)) = fixed(state, p) {
        return on;
    }
    state.pref(|v| v.allowed(uuid, p))
}

/// What the permission gives the app.
fn subtitle(requested: &Requested, p: Permission) -> Option<String> {
    Some(match p {
        Permission::Microphone => "Recording with the watch's microphone".to_string(),
        Permission::Health => "Steps, sleep, heart rate, and activity".to_string(),
        Permission::Location => "Your phone's location".to_string(),
        Permission::Network => requested.network_scope(),
        Permission::HomeNetwork => "Devices on your phone's network".to_string(),
        Permission::LegacyNetwork => "Any address, including your home network".to_string(),
    })
}

/// The subtitle as markup, with the developer's reason under it when they gave one.
fn subtitle_with_reason(requested: &Requested, p: Permission) -> String {
    let mut s = glib::markup_escape_text(&subtitle(requested, p).unwrap_or_default()).to_string();
    if let Some(reason) = requested.reason(p) {
        s.push_str(&format!("\n<i>Stated reason: “{}”</i>", glib::markup_escape_text(reason)));
    }
    s
}

fn icon(p: Permission) -> gtk::Image {
    gtk::Image::from_icon_name(p.icon())
}

/// The app page's Permissions group, for an installed app; `refresh` brings it up to date.
pub struct Group {
    pub widget: adw::PreferencesGroup,
    rows: std::cell::RefCell<Vec<(Permission, adw::PreferencesRow)>>,
    /// What the rows were built for; only their switches change while it stays the same.
    built: std::cell::RefCell<String>,
    quiet: Rc<std::cell::Cell<bool>>,
}

impl Group {
    pub fn new() -> Rc<Group> {
        let widget = adw::PreferencesGroup::builder().title("Permissions").visible(false).build();
        Rc::new(Group { widget, rows: Default::default(), built: Default::default(), quiet: Default::default() })
    }

    /// Switches for an installed app, or what a catalog app asks for.
    pub fn refresh(&self, state: &Rc<State>, uuid: uuid::Uuid, installed: Option<&Requested>, listed: Option<&Requested>) {
        let (requested, switches) = match (installed, listed) {
            (Some(r), _) => (r, true),
            (None, Some(r)) => (r, false),
            (None, None) => {
                self.widget.set_visible(false);
                return;
            }
        };
        let fixed_now: Vec<_> = requested.permissions.iter().map(|p| fixed(state, *p)).collect();
        let key = format!("{uuid}{requested:?}{switches}{fixed_now:?}");
        if *self.built.borrow() == key {
            self.quiet.set(true);
            for (p, row) in self.rows.borrow().iter() {
                if let Some(r) = row.downcast_ref::<adw::SwitchRow>() {
                    r.set_active(allowed(state, uuid, *p));
                }
            }
            self.quiet.set(false);
            return;
        }
        *self.built.borrow_mut() = key;
        for (_, row) in self.rows.borrow_mut().drain(..) {
            self.widget.remove(&row);
        }
        self.widget.set_title(if switches { "Permissions" } else { "Asks for" });
        for &p in &requested.permissions {
            let row: adw::PreferencesRow = if switches {
                let row = adw::SwitchRow::builder().title(p.title()).active(allowed(state, uuid, p)).build();
                row.set_subtitle(&subtitle_with_reason(requested, p));
                if let Some((_, why)) = fixed(state, p) {
                    row.set_subtitle(why);
                    row.set_sensitive(false);
                }
                row.add_prefix(&icon(p));
                let (state, quiet) = (state.clone(), self.quiet.clone());
                row.connect_active_notify(move |r| {
                    if !quiet.get() {
                        state.send(Command::SetPermission(uuid, p, r.is_active()));
                    }
                });
                row.upcast()
            } else {
                let row = adw::ActionRow::builder().title(p.title()).build();
                row.set_subtitle(&subtitle_with_reason(requested, p));
                row.add_prefix(&icon(p));
                row.upcast()
            };
            if p == Permission::LegacyNetwork {
                row.add_css_class("legacy-network");
            }
            self.widget.add(&row);
            self.rows.borrow_mut().push((p, row));
        }
        self.widget.set_visible(!requested.permissions.is_empty());
    }
}

/// Adds the icons of the permissions an app asks for under a row's subtitle, dimmed where not
/// allowed.
pub fn add_badges(row: &adw::ActionRow, state: &State, uuid: uuid::Uuid, requested: &Requested) {
    fn title_box(w: &gtk::Widget) -> Option<gtk::Box> {
        if w.has_css_class("title") {
            return w.clone().downcast::<gtk::Box>().ok();
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            if let Some(b) = title_box(&c) {
                return Some(b);
            }
            child = c.next_sibling();
        }
        None
    }
    if let (Some(icons), Some(title)) = (badges(state, uuid, requested), title_box(row.upcast_ref())) {
        title.append(&icons);
    }
}

fn badges(state: &State, uuid: uuid::Uuid, requested: &Requested) -> Option<gtk::Box> {
    if requested.permissions.is_empty() {
        return None;
    }
    let row = gtk::Box::builder().spacing(8).margin_top(4).build();
    for &p in &requested.permissions {
        let on = allowed(state, uuid, p);
        let state_text = if on { "allowed" } else { "not allowed" };
        let image = gtk::Image::builder().icon_name(p.icon()).pixel_size(14).tooltip_text(p.title()).build();
        image.update_property(&[gtk::accessible::Property::Label(&format!("{}, {state_text}", p.title()))]);
        if !on {
            image.add_css_class("permission-off");
        }
        row.append(&image);
    }
    Some(row)
}

/// An install whose app's permissions are to be asked about once it is listed.
pub enum Asking {
    App(uuid::Uuid),
    /// From a file: the first app not among these.
    File(std::collections::HashSet<uuid::Uuid>, std::time::Instant),
}

impl Asking {
    pub fn from_file(state: &State) -> Asking {
        Asking::File(state.apps.borrow().iter().map(|a| a.app.uuid).collect(), std::time::Instant::now())
    }
}

/// Asks about the permissions of apps just installed, once they are listed with them.
pub fn after_event(state: &Rc<State>, parent: &impl IsA<gtk::Widget>, e: &crate::backend::Event) {
    use crate::backend::{AppProgress, Event};
    if let Event::App(uuid, AppProgress::Failed(_)) = e {
        state.asking.borrow_mut().retain(|a| !matches!(a, Asking::App(u) if u == uuid));
    }
    let listed: Vec<(uuid::Uuid, bool)> = state.apps.borrow().iter().map(|a| (a.app.uuid, a.app.requested.is_some())).collect();
    let mut ready = Vec::new();
    state.asking.borrow_mut().retain(|a| match a {
        Asking::App(u) => match listed.iter().find(|(l, _)| l == u) {
            Some((_, true)) => {
                ready.push(*u);
                false
            }
            _ => true,
        },
        Asking::File(before, since) => {
            if since.elapsed() > std::time::Duration::from_secs(120) {
                return false;
            }
            match listed.iter().find(|(l, _)| !before.contains(l)) {
                Some((u, true)) => {
                    ready.push(*u);
                    false
                }
                _ => true,
            }
        }
    });
    for uuid in ready {
        ask(state, parent, uuid);
    }
}

/// Asks, after an install, what the app may do; everything starts allowed, and closing the
/// dialog keeps what is shown.
pub fn ask(state: &Rc<State>, parent: &impl IsA<gtk::Widget>, uuid: uuid::Uuid) {
    let Some(app) = state.installed(uuid).map(|i| i.app) else { return };
    let Some(requested) = app.requested.clone() else { return };
    let asked: Vec<Permission> = requested.permissions.iter().copied().filter(|p| fixed(state, *p).is_none()).collect();
    if asked.is_empty() {
        return;
    }
    let (dialog, switches) = dialog(&app.title, &requested, &asked);
    let state = state.clone();
    dialog.connect_response(None, move |_, _| {
        for (p, s) in &switches {
            state.send(Command::SetPermission(uuid, *p, s.is_active()));
        }
    });
    dialog.present(Some(parent));
}

pub fn dialog(title: &str, requested: &Requested, asked: &[Permission]) -> (adw::AlertDialog, Vec<(Permission, adw::SwitchRow)>) {
    let dialog = adw::AlertDialog::new(Some(&format!("Allow {title} to use:")), None);
    let list = gtk::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk::SelectionMode::None).build();
    let mut switches = Vec::new();
    for &p in asked {
        let row = adw::SwitchRow::builder().title(p.title()).active(true).build();
        if let Some(s) = subtitle(requested, p) {
            row.set_subtitle(&glib::markup_escape_text(&s));
        }
        if p == Permission::LegacyNetwork {
            row.add_css_class("legacy-network");
        }
        row.add_prefix(&icon(p));
        list.append(&row);
        switches.push((p, row));
    }
    let later = gtk::Label::builder()
        .label("You can change this later on the app's page.")
        .wrap(true)
        .justify(gtk::Justification::Center)
        .margin_top(12)
        .build();
    let content = gtk::Box::builder().orientation(gtk::Orientation::Vertical).build();
    content.append(&list);
    content.append(&later);
    dialog.set_extra_child(Some(&content));
    dialog.add_response("done", "Done");
    dialog.set_response_appearance("done", adw::ResponseAppearance::Suggested);
    dialog.set_close_response("done");
    (dialog, switches)
}
