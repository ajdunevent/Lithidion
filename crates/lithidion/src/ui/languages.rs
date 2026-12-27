//! The watch's languages: the packs on it, which one it uses, and adding more from the official
//! list or a file.

use super::state::State;
use crate::backend::languages::{Busy, Installed, Offer, OfferKind, Source, View};
use crate::backend::{Command, Event, LinkState};
use adw::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The active watch's languages, when known.
fn view(state: &State) -> Option<View> {
    state.languages.borrow().as_deref().filter(|v| Some(v.watch) == state.active.get()).cloned()
}

fn ready(state: &State, v: &View) -> bool {
    matches!(*state.link.borrow(), LinkState::Connected) && v.busy.is_none()
}

/// The row in On the watch.
pub fn row(state: &Rc<State>, nav: impl Fn() -> Option<adw::NavigationView> + 'static) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title("Language").use_markup(false).activatable(true).visible(false).build();
    row.add_suffix(&gtk::Image::from_icon_name("lithidion-go-next-symbolic"));
    let refresh = {
        let (row, state) = (row.downgrade(), Rc::downgrade(state));
        move || {
            let (Some(row), Some(state)) = (row.upgrade(), state.upgrade()) else { return false };
            match view(&state) {
                Some(v) => {
                    let mut subtitle = v.active_name();
                    if v.packs.iter().any(|p| p.update.is_some()) {
                        subtitle.push_str(" · Update available");
                    }
                    row.set_subtitle(&subtitle);
                    row.set_visible(true);
                }
                None => row.set_visible(false),
            }
            true
        }
    };
    refresh();
    state.listen(move |e| !matches!(e, Event::Languages(_) | Event::Watches { .. }) || refresh());
    let state = state.clone();
    row.connect_activated(move |_| {
        if let Some(nav) = nav() {
            state.send(Command::Languages);
            nav.push(&page(&state, &nav));
        }
    });
    row
}

fn wrap(title: &str, groups: &[&adw::PreferencesGroup]) -> adw::NavigationPage {
    let p = adw::PreferencesPage::new();
    for g in groups {
        p.add(*g);
    }
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&p));
    adw::NavigationPage::builder().title(title).child(&toolbar).build()
}

fn percent(f: f64) -> String {
    format!("{}%", (f * 100.0).round() as i64)
}

/// What is happening, or the last result: kept in the group's description.
fn status(state: &State, v: &View) -> String {
    match &v.busy {
        Some(Busy::Downloading { name, fraction }) => format!("Downloading {name}… {}", percent(*fraction)),
        Some(Busy::Sending { name, fraction }) => format!("Sending {name} to the watch… {}", percent(*fraction)),
        Some(Busy::Removing(name)) => format!("Removing {name}…"),
        Some(Busy::Selecting) => "Switching languages…".into(),
        None if !matches!(*state.link.borrow(), LinkState::Connected) => "The watch is not connected.".into(),
        None => v.status.clone().unwrap_or_default(),
    }
}

fn pack_subtitle(p: &Installed) -> String {
    let what = if !p.readable {
        "Cannot be read; remove it to free the slot"
    } else if !p.translation {
        "Adds characters to English"
    } else {
        ""
    };
    match (what, &p.update) {
        ("", Some(_)) => "Update available".into(),
        (w, Some(_)) => format!("{w} · Update available"),
        (w, None) => w.into(),
    }
}

fn page(state: &Rc<State>, nav: &adw::NavigationView) -> adw::NavigationPage {
    let list = adw::PreferencesGroup::new();
    let more = adw::PreferencesGroup::new();
    let check = {
        let state = state.clone();
        super::check_row::CheckRow::new(move || state.send(Command::CheckLanguageUpdates))
    };
    more.add(&check.row);
    let add = adw::ActionRow::builder().activatable(true).build();
    add.add_suffix(&gtk::Image::from_icon_name("lithidion-go-next-symbolic"));
    more.add(&add);
    let page = wrap("Language", &[&list, &more]);
    let rows: Rc<RefCell<Vec<adw::ActionRow>>> = Rc::default();
    // Set while the checks are moved to match the watch, so they send nothing.
    let updating = Rc::new(Cell::new(false));
    let refresh = {
        let (state, list, add, rows, updating) = (Rc::downgrade(state), list.clone(), add.clone(), rows.clone(), updating.clone());
        let check = Rc::new(check);
        let page = page.downgrade();
        move || -> bool {
            let (Some(state), Some(_)) = (state.upgrade(), page.upgrade()) else { return false };
            let Some(v) = view(&state) else { return true };
            let ready = ready(&state, &v);
            list.set_description(Some(&status(&state, &v)).filter(|s| !s.is_empty()).map(|s| s.as_str()));
            for r in rows.borrow_mut().drain(..) {
                list.remove(&r);
            }
            updating.set(true);
            let mut group: Option<gtk::CheckButton> = None;
            let mut entries: Vec<(Option<Installed>, String)> = Vec::new();
            if v.multiple || v.packs.is_empty() {
                entries.push((None, "English".into()));
            }
            entries.extend(v.packs.iter().map(|p| (Some(p.clone()), p.name.clone())));
            for (pack, name) in entries {
                let row = adw::ActionRow::builder().title(&name).use_markup(false).build();
                if let Some(p) = &pack {
                    row.set_subtitle(&pack_subtitle(p));
                }
                let slot = pack.as_ref().map(|p| p.slot);
                let selectable = v.multiple && pack.as_ref().is_none_or(|p| p.readable && p.translation);
                if selectable {
                    let check = gtk::CheckButton::builder().valign(gtk::Align::Center).active(v.active == slot).sensitive(ready).build();
                    check.set_group(group.as_ref());
                    group.get_or_insert(check.clone());
                    row.add_prefix(&check);
                    row.set_activatable_widget(Some(&check));
                    let (state, updating) = (state.clone(), updating.clone());
                    check.connect_toggled(move |c| {
                        if c.is_active() && !updating.get() {
                            state.send(Command::SelectLanguage(slot));
                        }
                    });
                }
                if let Some(p) = pack {
                    if p.update.is_some() {
                        let b = icon_button("software-update-available-symbolic", &format!("Update {name}"), "suggested-action");
                        b.set_sensitive(ready);
                        let state = state.clone();
                        b.connect_clicked(move |_| state.send(Command::UpdateLanguage(p.slot)));
                        row.add_suffix(&b);
                    }
                    if v.multiple {
                        let b = icon_button("lithidion-trash-symbolic", &format!("Remove {name}"), "destructive-action");
                        b.set_sensitive(ready);
                        let (state, active, name) = (state.clone(), v.active == Some(p.slot), name.clone());
                        b.connect_clicked(move |b| confirm_remove(&state, b, &name, p.slot, active));
                        row.add_suffix(&b);
                    }
                }
                list.add(&row);
                rows.borrow_mut().push(row);
            }
            updating.set(false);
            let replacing = !v.multiple && !v.packs.is_empty();
            add.set_title(if replacing { "Replace language…" } else { "Add language…" });
            add.set_subtitle(&if v.full() {
                "Remove a language to add another".to_string()
            } else if replacing {
                format!("Replaces {}", v.packs[0].name)
            } else {
                String::new()
            });
            add.set_sensitive(ready && !v.full());
            check.row.set_visible(v.packs.iter().all(|p| p.update.is_none()));
            check.set(super::check_row::Checked {
                checking: v.checking,
                at: v.checked,
                failure: v.check_failed.then(|| "The list of languages could not be reached".to_string()),
                nothing: (!v.packs.iter().any(|p| p.translation)).then_some("No updateable languages are installed"),
                can_check: ready,
            });
            true
        }
    };
    refresh();
    let refresh = Rc::new(refresh);
    {
        let refresh = refresh.clone();
        state.listen(move |e| !matches!(e, Event::Languages(_) | Event::Link(_) | Event::Watches { .. }) || refresh());
    }
    {
        let (state, nav) = (state.clone(), nav.clone());
        add.connect_activated(move |_| {
            *state.language_offers.borrow_mut() = None;
            state.send(Command::LanguageOffers);
            nav.push(&offers_page(&state, &nav));
        });
    }
    page
}

fn icon_button(icon: &str, name: &str, class: &str) -> gtk::Button {
    let b = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(name)
        .valign(gtk::Align::Center)
        .css_classes(["circular", "app-action", class])
        .build();
    b.update_property(&[gtk::accessible::Property::Label(name)]);
    b
}

fn confirm_remove(state: &Rc<State>, parent: &gtk::Button, name: &str, slot: u8, active: bool) {
    let body = if active { "The watch switches to English." } else { "" };
    let alert = adw::AlertDialog::new(Some(&format!("Remove {name}?")), Some(body).filter(|b| !b.is_empty()));
    alert.add_responses(&[("cancel", "Cancel"), ("remove", "Remove")]);
    alert.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    alert.set_close_response("cancel");
    let state = state.clone();
    alert.connect_response(None, move |_, r| {
        if r == "remove" {
            state.send(Command::RemoveLanguage(slot));
        }
    });
    alert.present(Some(parent));
}

fn offer_subtitle(o: &Offer) -> String {
    match o.kind {
        OfferKind::Translation { percent } => format!("{} · {percent}% translated", o.name),
        OfferKind::Fonts | OfferKind::Archived => o.name.clone(),
    }
}

/// Adds the pack, asking first when it would replace the only one.
fn add(state: &Rc<State>, parent: &impl IsA<gtk::Widget>, nav: &adw::NavigationView, name: &str, source: Source) {
    let replaced = view(state).filter(|v| !v.multiple).and_then(|v| v.packs.first().map(|p| p.name.clone()));
    let go = {
        let (state, nav) = (state.clone(), nav.clone());
        move || {
            state.send(Command::AddLanguage(source.clone()));
            nav.pop();
        }
    };
    let Some(old) = replaced else { return go() };
    let alert =
        adw::AlertDialog::new(Some(&format!("Replace {old} with {name}?")), Some("The watch has room for one language besides English."));
    alert.add_responses(&[("cancel", "Cancel"), ("replace", "Replace")]);
    alert.set_response_appearance("replace", adw::ResponseAppearance::Suggested);
    alert.set_close_response("cancel");
    alert.connect_response(None, move |_, r| {
        if r == "replace" {
            go();
        }
    });
    alert.present(Some(parent));
}

fn offers_page(state: &Rc<State>, nav: &adw::NavigationView) -> adw::NavigationPage {
    let file_group = adw::PreferencesGroup::new();
    let file = adw::ActionRow::builder().title("From a file…").activatable(true).build();
    file.add_suffix(&gtk::Image::from_icon_name("lithidion-go-next-symbolic"));
    file_group.add(&file);
    let translations = adw::PreferencesGroup::builder().title("Translations").build();
    let fonts = adw::PreferencesGroup::builder().title("More characters for English").build();
    let archived = adw::PreferencesGroup::builder().title("From the Rebble archive").build();
    let page = wrap("Add language", &[&file_group, &translations, &fonts, &archived]);
    let rows: Rc<RefCell<Vec<(adw::PreferencesGroup, adw::ActionRow)>>> = Rc::default();
    let refresh = {
        let (state, nav, rows) = (Rc::downgrade(state), nav.downgrade(), rows.clone());
        let (translations, fonts, archived, page) = (translations.clone(), fonts.clone(), archived.clone(), page.downgrade());
        move || -> bool {
            let (Some(state), Some(nav), Some(page)) = (state.upgrade(), nav.upgrade(), page.upgrade()) else { return false };
            for (g, r) in rows.borrow_mut().drain(..) {
                g.remove(&r);
            }
            let installed: Vec<String> =
                view(&state).map(|v| v.packs.iter().map(|p| crate::backend::languages::canonical(&p.locale)).collect()).unwrap_or_default();
            let offers = state.language_offers.borrow().clone();
            let note = match &offers {
                None => Some("Looking for languages…".to_string()),
                Some(Err(e)) => Some(super::state::sentence(e)),
                Some(Ok(_)) => None,
            };
            translations.set_description(note.as_deref());
            let list = match offers {
                Some(Ok(list)) => list,
                _ => {
                    fonts.set_visible(false);
                    archived.set_visible(false);
                    return true;
                }
            };
            for g in [&translations, &fonts, &archived] {
                g.set_visible(false);
            }
            for o in list {
                let group = match o.kind {
                    OfferKind::Translation { .. } => &translations,
                    OfferKind::Fonts => &fonts,
                    OfferKind::Archived => &archived,
                };
                group.set_visible(true);
                let on_watch = installed.contains(&crate::backend::languages::canonical(&o.locale));
                let row = adw::ActionRow::builder()
                    .title(&o.native_name)
                    .subtitle(if on_watch { "On the watch".to_string() } else { offer_subtitle(&o) })
                    .use_markup(false)
                    .activatable(!on_watch)
                    .sensitive(!on_watch)
                    .build();
                let (state, nav, name, id) = (state.clone(), nav.clone(), o.native_name.clone(), o.id.clone());
                row.connect_activated(move |r| add(&state, r, &nav, &name, Source::Offer(id.clone())));
                group.add(&row);
                rows.borrow_mut().push((group.clone(), row));
            }
            let _ = page;
            true
        }
    };
    refresh();
    state.listen(move |e| !matches!(e, Event::LanguageOffers(_)) || refresh());
    let (state, nav) = (state.clone(), nav.clone());
    file.connect_activated(move |row| choose_file(&state, row, &nav));
    page
}

fn choose_file(state: &Rc<State>, parent: &adw::ActionRow, nav: &adw::NavigationView) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Language packs"));
    filter.add_pattern("*.pbl");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let chooser = gtk::FileDialog::builder().title("Add language").accept_label("Add").filters(&filters).modal(true).build();
    let window = parent.root().and_downcast::<gtk::Window>();
    let (state, parent, nav) = (state.clone(), parent.clone(), nav.clone());
    chooser.open(window.as_ref(), gio::Cancellable::NONE, move |result| {
        let Some(path) = result.ok().and_then(|f| f.path()) else { return };
        let name = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        add(&state, &parent, &nav, &name, Source::File(path));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(locale: &str, name: &str, native: &str, kind: OfferKind) -> Offer {
        serde_json::from_value(serde_json::json!({
            "id": locale, "locale": locale, "name": name, "native_name": native, "version": 22, "kind": kind,
            "size": 1, "url": "https://example.org", "sha256": "0"
        }))
        .unwrap()
    }

    fn installed(slot: u8, name: &str, locale: &str, translation: bool, readable: bool, update: Option<Offer>) -> Installed {
        Installed { slot, readable, translation, version: 21, locale: locale.into(), name: name.into(), update }
    }

    /// Renders the pages: `xvfb-run -s "-screen 0 1280x2400x24" cargo test -- --ignored languages_layout`.
    /// They are saved to `/tmp/languages-<n>.png`.
    #[test]
    #[ignore]
    fn languages_layout() {
        adw::init().unwrap();
        let (tx, _rx) = async_channel::unbounded();
        let state = State::new(tx);
        state.active.set(Some(1));
        *state.link.borrow_mut() = LinkState::Connected;
        let de = offer("de_DE", "German", "Deutsch", OfferKind::Translation { percent: 96 });
        *state.languages.borrow_mut() = Some(Box::new(View {
            watch: 1,
            multiple: true,
            active: Some(0),
            packs: vec![
                installed(0, "Deutsch", "de_DE", true, true, Some(de.clone())),
                installed(1, "English + עברית", "en_IL", true, true, None),
                installed(2, "es_ES", "", false, false, None),
            ],
            busy: Some(Busy::Downloading { name: "Deutsch".into(), fraction: 0.4 }),
            status: None,
            checking: false,
            checked: Some(chrono::Utc::now().timestamp() - 3 * 3600),
            check_failed: false,
        }));
        *state.language_offers.borrow_mut() = Some(Ok(vec![
            de,
            offer("fr_FR", "French", "Français", OfferKind::Translation { percent: 94 }),
            offer("en_SA", "English + Arabic", "English + العربية", OfferKind::Fonts),
            offer("ja_JP", "Japanese", "日本語", OfferKind::Archived),
        ]));
        let nav = adw::NavigationView::new();
        let mut pages = vec![page(&state, &nav), offers_page(&state, &nav)];
        if let Some(v) = state.languages.borrow_mut().as_mut() {
            v.busy = None;
            for p in &mut v.packs {
                p.update = None;
            }
        }
        pages.push(page(&state, &nav));
        for (n, p) in pages.iter().enumerate() {
            let nav = adw::NavigationView::new();
            nav.push(p);
            let window = adw::Window::builder().default_width(420).default_height(800).content(&nav).build();
            super::super::add_icons(&gtk::prelude::WidgetExt::display(&window));
            window.present();
            let ctx = glib::MainContext::default();
            let end = std::time::Instant::now() + std::time::Duration::from_millis(800);
            while std::time::Instant::now() < end {
                ctx.iteration(false);
            }
            let paintable = gtk::WidgetPaintable::new(Some(&window));
            let snapshot = gtk::Snapshot::new();
            paintable.snapshot(&snapshot, window.width() as f64, window.height() as f64);
            if let Some(node) = snapshot.to_node() {
                let texture = window.native().unwrap().renderer().unwrap().render_texture(&node, None);
                texture.save_to_png(format!("/tmp/languages-{n}.png")).unwrap();
            }
            window.close();
        }
    }
}
