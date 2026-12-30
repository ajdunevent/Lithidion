//! What an app asks to do, from its bundle or its store listing, and what each grant covers.
//!
//! Apps from manifest version 2 on list their permissions (`usesPermissions`); older ones are
//! taken to ask for what they always had: any address and the location for a script, and health
//! when their capabilities say so.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Permission {
    Microphone,
    Health,
    Location,
    /// The internet, limited to `Requested::domains` unless it names none.
    Network,
    /// Addresses on the phone's own network.
    HomeNetwork,
    /// Any address, home network included, for an app from before permissions were declared.
    LegacyNetwork,
}

impl Permission {
    pub const ALL: [Permission; 6] = [
        Permission::Microphone,
        Permission::Health,
        Permission::Location,
        Permission::Network,
        Permission::HomeNetwork,
        Permission::LegacyNetwork,
    ];

    /// Its name in settings keys.
    pub fn key(self) -> &'static str {
        match self {
            Permission::Microphone => "microphone",
            Permission::Health => "health",
            Permission::Location => "location",
            Permission::Network | Permission::LegacyNetwork => "network",
            Permission::HomeNetwork => "home_network",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Permission::Microphone => "Microphone",
            Permission::Health => "Health data",
            Permission::Location => "Location",
            Permission::Network => "Network access",
            Permission::HomeNetwork => "Home network access",
            Permission::LegacyNetwork => "Legacy network access",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Permission::Microphone => "lithidion-microphone-symbolic",
            Permission::Health => "lithidion-health-symbolic",
            Permission::Location => "lithidion-location-symbolic",
            Permission::Network => "lithidion-network-symbolic",
            Permission::HomeNetwork => "lithidion-home-network-symbolic",
            Permission::LegacyNetwork => "lithidion-legacy-network-symbolic",
        }
    }

    /// Allowed until the user says otherwise. Apps installed before permissions had these
    /// without asking.
    pub fn default_allowed(self) -> bool {
        matches!(self, Permission::Health | Permission::Location)
    }

    /// Kept by the watch, which needs firmware that can enforce it.
    pub fn on_watch(self) -> bool {
        matches!(self, Permission::Microphone | Permission::Health)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Requested {
    /// In the order they are shown.
    pub permissions: Vec<Permission>,
    /// The domains `Network` covers, with their subdomains; none means any internet address.
    pub domains: Vec<String>,
    /// Why the app asks, in its developer's words.
    #[serde(default)]
    pub reasons: Vec<(Permission, String)>,
}

impl Requested {
    /// From an app's `usesPermissions`, manifest version, and capabilities.
    pub fn new(uses: &[Value], manifest_version: u32, capabilities: &[String], script: bool) -> Requested {
        let mut r = Requested::default();
        let mut any_internet = false;
        if manifest_version < 2 {
            if script {
                r.permissions.push(Permission::LegacyNetwork);
                if capabilities.iter().any(|c| c == "location") {
                    r.permissions.push(Permission::Location);
                }
            }
            if capabilities.iter().any(|c| c == "health") {
                r.permissions.push(Permission::Health);
            }
        } else {
            for u in uses {
                let name = u.as_str().or_else(|| u.get("name").and_then(Value::as_str)).unwrap_or_default();
                let p = match name {
                    "WatchMicrophone" => Permission::Microphone,
                    "Health" => Permission::Health,
                    "Location" => Permission::Location,
                    "LocalNetwork" => Permission::HomeNetwork,
                    "GlobalInternet" => {
                        any_internet = true;
                        Permission::Network
                    }
                    "Internet" => {
                        let domains = u.pointer("/parameters/domains").and_then(Value::as_array);
                        for d in domains.into_iter().flatten().filter_map(Value::as_str) {
                            let d = d.trim().trim_start_matches("*.").to_ascii_lowercase();
                            if !d.is_empty() && !r.domains.contains(&d) {
                                r.domains.push(d);
                            }
                        }
                        Permission::Network
                    }
                    _ => continue,
                };
                let reason = u.get("reason").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
                if let Some(reason) = reason.filter(|_| !r.reasons.iter().any(|(x, _)| *x == p)) {
                    r.reasons.push((p, reason.to_string()));
                }
                r.permissions.push(p);
            }
            if any_internet {
                r.domains.clear();
            } else if r.permissions.contains(&Permission::Network) && r.domains.is_empty() {
                // An Internet permission naming no domain covers none.
                r.permissions.retain(|p| *p != Permission::Network);
            }
        }
        r.permissions.sort();
        r.permissions.dedup();
        r
    }

    pub fn asks(&self, p: Permission) -> bool {
        self.permissions.contains(&p)
    }

    pub fn reason(&self, p: Permission) -> Option<&str> {
        self.reasons.iter().find(|(x, _)| *x == p).map(|(_, r)| r.as_str())
    }

    /// What the Network row says it covers.
    pub fn network_scope(&self) -> String {
        match self.domains.as_slice() {
            [] => "Any address on the internet".to_string(),
            [one] => one.clone(),
            [one, two] => format!("{one} and {two}"),
            [first, rest @ ..] => format!("{first} and {} more", rest.len()),
        }
    }

    /// Whether `host`, on the internet, is one the app named.
    pub fn covers_domain(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.domains.is_empty() || self.domains.iter().any(|d| host == *d || host.ends_with(&format!(".{d}")))
    }
}

/// Whether `host` is on the phone itself or its own network.
pub fn is_home(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.').to_ascii_lowercase();
    if host == "localhost"
        || host.ends_with(".localhost")
        || host.ends_with(".local")
        || host.ends_with(".lan")
        || host.ends_with(".home.arpa")
    {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(a)) => {
            a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_unspecified()
                || (a.octets()[0] == 100 && (a.octets()[1] & 0xc0) == 64)
        }
        Ok(std::net::IpAddr::V6(a)) => {
            let first = a.segments()[0];
            a.is_loopback() || a.is_unspecified() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
        Err(_) => !host.contains('.'),
    }
}

/// The watch's permission bits for an app record (PebbleOS `app_db.h`).
pub fn watch_bits(requested: &Requested, allowed: impl Fn(Permission) -> bool) -> u32 {
    let mut bits = 0;
    if requested.asks(Permission::Microphone) && allowed(Permission::Microphone) {
        bits |= 1;
    }
    // Without the enforced bit the watch allows health.
    if requested.asks(Permission::Health) {
        bits |= 2;
        if allowed(Permission::Health) {
            bits |= 4;
        }
    }
    bits
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn declared_permissions() {
        let uses = [
            json!("WatchMicrophone"),
            json!({ "name": "Internet", "parameters": { "domains": ["api.example.com", "*.Weather.example"] } }),
            json!({ "name": "Location", "reason": "For the weather", "required": true }),
            json!("Timeline"),
        ];
        let r = Requested::new(&uses, 2, &["health".into()], true);
        assert_eq!(r.permissions, [Permission::Microphone, Permission::Location, Permission::Network]);
        assert_eq!(r.reason(Permission::Location), Some("For the weather"));
        assert_eq!(r.reason(Permission::Microphone), None);
        assert_eq!(r.domains, ["api.example.com", "weather.example"]);
        assert!(r.covers_domain("api.example.com") && r.covers_domain("eu.weather.example"));
        assert!(!r.covers_domain("example.com") && !r.covers_domain("notweather.example"));
        assert_eq!(r.network_scope(), "api.example.com and weather.example");
    }

    #[test]
    fn global_internet_covers_any_domain() {
        let r = Requested::new(
            &[json!({ "name": "Internet", "parameters": { "domains": ["a.example"] } }), json!("GlobalInternet")],
            2,
            &[],
            true,
        );
        assert!(r.domains.is_empty() && r.covers_domain("anything.example"));
    }

    #[test]
    fn older_apps_ask_for_what_they_had() {
        let r = Requested::new(&[], 1, &["location".into(), "health".into()], true);
        assert_eq!(r.permissions, [Permission::Health, Permission::Location, Permission::LegacyNetwork]);
        assert!(Requested::new(&[], 1, &["location".into()], false).permissions.is_empty());
    }

    #[test]
    fn home_addresses() {
        for h in ["localhost", "192.168.1.20", "10.0.0.1", "[fd00::1]", "printer.local", "nas", "169.254.0.2", "100.64.1.1"] {
            assert!(is_home(h), "{h}");
        }
        for h in ["example.com", "8.8.8.8", "[2001:db8::1]", "100.128.0.1"] {
            assert!(!is_home(h), "{h}");
        }
    }

    #[test]
    fn watch_bits_follow_the_grants() {
        let r = Requested { permissions: vec![Permission::Microphone, Permission::Health], ..Default::default() };
        assert_eq!(watch_bits(&r, |_| true), 7);
        assert_eq!(watch_bits(&r, |_| false), 2);
        assert_eq!(watch_bits(&Requested::default(), |_| true), 0);
    }
}
