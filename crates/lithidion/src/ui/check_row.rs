//! The row that says no updates were found, with Check now.

use adw::prelude::*;

pub struct CheckRow {
    pub row: adw::ActionRow,
    button: gtk::Button,
}

/// What the last look for updates came to.
pub struct Checked {
    pub checking: bool,
    pub at: Option<i64>,
    /// Why the result may be incomplete.
    pub failure: Option<String>,
    /// Why there is nothing to check.
    pub nothing: Option<&'static str>,
    pub can_check: bool,
}

impl CheckRow {
    pub fn new(on_check: impl Fn() + 'static) -> CheckRow {
        let row = adw::ActionRow::builder().title("No updates").build();
        let button = gtk::Button::builder().label("Check now").valign(gtk::Align::Center).build();
        button.connect_clicked(move |_| on_check());
        row.add_suffix(&button);
        CheckRow { row, button }
    }

    pub fn set(&self, c: Checked) {
        let when = match c.at {
            Some(at) => format!("Checked {}", super::state::ago(at)),
            None => "Not checked yet".to_string(),
        };
        let (title, subtitle) = match (c.nothing, c.checking, &c.failure) {
            (Some(why), _, _) => ("No updates", why.to_string()),
            (None, true, _) => ("Checking for updates…", when),
            (None, false, Some(f)) => ("No updates found", f.clone()),
            (None, false, None) => ("No updates", when),
        };
        self.row.set_title(title);
        self.row.set_subtitle(&subtitle);
        self.button.set_sensitive(c.nothing.is_none() && !c.checking && c.can_check);
    }
}
