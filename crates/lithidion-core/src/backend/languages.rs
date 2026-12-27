//! Language packs (PROTOCOL.md section 25): the official list, the packs on the watch, and
//! adding, removing, selecting, and updating them.

use super::session::Protocol;
use super::{apps, firmware, Event, Internal, Working};
use crate::settings;
use crate::store::WatchId;
use anyhow::{anyhow, bail, Context, Result};
use futures::StreamExt;
use pebble_protocol::language::{self, Pack, Record, Response};
use pebble_protocol::putbytes::{self, ObjectType};
use pebble_protocol::{crc::stm32_crc, endpoint};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const MANIFEST_URL: &str = "https://github.com/coredevices/pebbleos-translations/releases/latest/download/manifest.json";
const MANIFEST_MAX: usize = 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    schema_version: u32,
    release: String,
    languages: Vec<Published>,
    #[serde(default)]
    legacy_languages: Vec<Legacy>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Published {
    locale: String,
    name: String,
    native_name: String,
    version: u32,
    url: String,
    sha256: String,
    size: u64,
    translated_strings: u32,
    total_strings: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Legacy {
    locale: String,
    name: String,
    native_name: String,
    version: u32,
    hardware: Option<String>,
    url: String,
    sha256: String,
    size: u64,
}

impl Manifest {
    pub fn parse(text: &[u8]) -> Result<Manifest> {
        let m: Manifest = serde_json::from_slice(text).context("the language list could not be read")?;
        if m.schema_version != 1 {
            bail!("the language list is in a format Lithidion does not know");
        }
        let release_ok = m
            .release
            .strip_prefix("packs-")
            .is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)));
        if !release_ok {
            bail!("the language list names an unexpected release");
        }
        for p in &m.languages {
            check_pack(&p.locale, &p.native_name, p.version, p.size, &p.sha256)?;
            let url = format!("https://github.com/coredevices/pebbleos-translations/releases/download/{}/{}.pbl", m.release, p.locale);
            if p.url != url || p.translated_strings > p.total_strings {
                bail!("the language list has an unexpected entry for {}", p.locale);
            }
        }
        for p in &m.legacy_languages {
            check_pack(&p.locale, &p.native_name, p.version, p.size, &p.sha256)?;
            if !p.url.starts_with("https://") {
                bail!("the language list has an unexpected entry for {}", p.locale);
            }
        }
        Ok(m)
    }
}

fn check_pack(locale: &str, name: &str, version: u32, size: u64, sha256: &str) -> Result<()> {
    let locale_ok = locale.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && locale.chars().all(|c| c.is_ascii_alphanumeric() || "_@.-".contains(c));
    let hash_ok = sha256.len() == 64 && sha256.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase());
    if !locale_ok
        || name.trim().is_empty()
        || !(1..=65535).contains(&version)
        || !(1..=language::SIZE_MAX as u64).contains(&size)
        || !hash_ok
    {
        bail!("the language list has an unexpected entry for {locale}");
    }
    Ok(())
}

/// The same locale under the names the list and the packs use.
pub fn canonical(locale: &str) -> String {
    match locale.replace('-', "_").to_lowercase().as_str() {
        "ca" => "ca_es".into(),
        "bg" => "bg_bg".into(),
        "zh_tw" => "zh_hant".into(),
        "ar_sa" => "ar_aa".into(),
        other => other.into(),
    }
}

/// English locales other than `en_US` add fonts to English.
fn is_font_pack(locale: &str) -> bool {
    let c = canonical(locale);
    c.starts_with("en_") && c != "en_us"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OfferKind {
    Translation {
        percent: u8,
    },
    Fonts,
    /// From the Rebble archive.
    Archived,
}

/// A pack from the official list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    pub id: String,
    pub locale: String,
    pub name: String,
    pub native_name: String,
    pub version: u16,
    pub kind: OfferKind,
    pub size: u64,
    url: String,
    sha256: String,
}

impl Offer {
    fn published(&self) -> bool {
        self.kind != OfferKind::Archived
    }
}

/// Core Devices' own watches take current packs first, the others archived ones.
fn is_core_device(revision: &str) -> bool {
    ["asterix", "obelix", "getafix", "qemu"].iter().any(|p| revision.starts_with(p))
}

/// The packs for a watch, one a locale, as Core Devices' app picks them.
pub fn offers(m: &Manifest, revision: &str) -> Vec<Offer> {
    let core = is_core_device(revision);
    let fallback = if core { "silk" } else { revision };
    let exact: Vec<String> =
        m.legacy_languages.iter().filter(|p| p.hardware.as_deref() == Some(revision)).map(|p| canonical(&p.locale)).collect();
    let legacy: Vec<Offer> = m
        .legacy_languages
        .iter()
        .filter(|p| match p.hardware.as_deref() {
            Some(h) if h == revision => true,
            None => !exact.contains(&canonical(&p.locale)),
            Some(h) => h == fallback && !exact.contains(&canonical(&p.locale)),
        })
        .map(|p| Offer {
            id: format!("legacy:{}:{}:{}", p.locale, p.hardware.as_deref().unwrap_or(""), p.sha256),
            locale: p.locale.clone(),
            name: p.name.clone(),
            native_name: p.native_name.clone(),
            version: p.version as u16,
            kind: if is_font_pack(&p.locale) { OfferKind::Fonts } else { OfferKind::Archived },
            size: p.size,
            url: p.url.clone(),
            sha256: p.sha256.clone(),
        })
        .collect();
    let current: Vec<Offer> = m
        .languages
        .iter()
        .map(|p| Offer {
            id: format!("pebbleos:{}:{}", p.locale, p.sha256),
            locale: p.locale.clone(),
            name: p.name.clone(),
            native_name: p.native_name.clone(),
            version: p.version as u16,
            kind: if is_font_pack(&p.locale) {
                OfferKind::Fonts
            } else {
                OfferKind::Translation { percent: (p.translated_strings as u64 * 100 / p.total_strings.max(1) as u64) as u8 }
            },
            size: p.size,
            url: p.url.clone(),
            sha256: p.sha256.clone(),
        })
        .collect();
    let (first, second) = if core { (current, legacy) } else { (legacy, current) };
    let taken: Vec<String> = first.iter().map(|o| canonical(&o.locale)).collect();
    let mut all: Vec<Offer> = first.into_iter().chain(second.into_iter().filter(|o| !taken.contains(&canonical(&o.locale)))).collect();
    let mut seen = Vec::new();
    all.retain(|o| {
        let c = canonical(&o.locale);
        let new = !seen.contains(&c);
        seen.push(c);
        new
    });
    // The built-in English makes an English pack redundant.
    all.retain(|o| canonical(&o.locale) != "en_us");
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// A newer official pack for an installed one: by locale, since archived packs number their
/// versions differently. Only ever to a current pack.
pub fn update_for<'a>(offers: &'a [Offer], locale: &str, version: u16) -> Option<&'a Offer> {
    let c = canonical(locale);
    offers.iter().find(|o| canonical(&o.locale) == c).filter(|o| o.published() && o.version != version)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub slot: u8,
    pub readable: bool,
    pub translation: bool,
    pub version: u16,
    pub locale: String,
    pub name: String,
    pub update: Option<Offer>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Busy {
    Downloading { name: String, fraction: f64 },
    Sending { name: String, fraction: f64 },
    Removing(String),
    Selecting,
}

/// The active watch's languages.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct View {
    pub watch: WatchId,
    /// The watch has four slots and can list, remove, and select packs.
    pub multiple: bool,
    /// The selected pack's slot; `None` for English.
    pub active: Option<u8>,
    pub packs: Vec<Installed>,
    pub busy: Option<Busy>,
    /// The last action's result, until the next one.
    pub status: Option<String>,
    pub checking: bool,
    /// When the packs were last compared with the official list.
    pub checked: Option<i64>,
    /// The check that was asked for failed, or the automatic one has on three days.
    pub check_failed: bool,
}

impl View {
    pub fn full(&self) -> bool {
        self.multiple && self.packs.len() >= language::SLOTS
    }

    pub fn active_name(&self) -> String {
        self.active.and_then(|s| self.packs.iter().find(|p| p.slot == s)).map(|p| p.name.clone()).unwrap_or_else(|| "English".into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    Offer(String),
    File(std::path::PathBuf),
}

#[derive(Debug)]
pub(super) enum Op {
    Refresh,
    Offers,
    Add(Source),
    Remove(u8),
    Select(Option<u8>),
    Update(u8),
    /// Looks for updates now.
    Check,
}

/// The official list, shared by every watch.
pub type Cache = Arc<Mutex<Option<(Instant, Arc<Manifest>)>>>;

async fn fetch_manifest(cache: &Cache, max_age: Duration) -> Result<Arc<Manifest>> {
    if let Some((at, m)) = cache.lock().expect("not poisoned").clone() {
        if at.elapsed() < max_age {
            return Ok(m);
        }
    }
    let client = firmware::client()?;
    let bytes = download(&client, MANIFEST_URL, MANIFEST_MAX as u64, |_| {}).await.context("cannot get the list of languages")?;
    let m = Arc::new(Manifest::parse(&bytes)?);
    *cache.lock().expect("not poisoned") = Some((Instant::now(), m.clone()));
    Ok(m)
}

async fn download(client: &reqwest::Client, url: &str, max: u64, mut progress: impl FnMut(f64)) -> Result<Vec<u8>> {
    let response = client.get(url).timeout(Duration::from_secs(120)).send().await?.error_for_status()?;
    let mut out = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        out.extend_from_slice(&chunk?);
        if out.len() as u64 > max {
            bail!("the download is larger than expected");
        }
        progress(out.len() as f64 / max.max(1) as f64);
    }
    Ok(out)
}

async fn download_offer(offer: &Offer, progress: impl FnMut(f64)) -> Result<Vec<u8>> {
    let client = firmware::client()?;
    let bytes = download(&client, &offer.url, offer.size, progress)
        .await
        .with_context(|| format!("{} could not be downloaded", offer.native_name))?;
    let digest: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
    if bytes.len() as u64 != offer.size || digest != offer.sha256 {
        bail!("the download of {} was not the expected file", offer.native_name);
    }
    Ok(bytes)
}

/// What the actor needs of the connection.
pub(super) struct Link {
    pub(super) protocol: Protocol,
    pub(super) db: apps::Db,
    pub(super) cache: Cache,
    /// Held for each PutBytes transfer, which cannot share the watch.
    pub(super) transfer: Arc<tokio::sync::Mutex<()>>,
    pub(super) work: Arc<AtomicUsize>,
    pub(super) events: async_channel::Sender<Event>,
    pub(super) internal: mpsc::UnboundedSender<Internal>,
    pub(super) watch: WatchId,
    pub(super) revision: String,
    pub(super) multiple: bool,
    /// From the version reply, for watches with one slot.
    pub(super) installed: Option<(String, u16)>,
}

struct Actor {
    link: Link,
    view: View,
    token: u8,
    offers: Option<Vec<Offer>>,
    /// The last check was asked for and failed.
    manual_failure: bool,
}

/// Runs until the connection drops `ops`.
pub(super) async fn run(link: Link, mut ops: mpsc::UnboundedReceiver<Op>) {
    // Each takes the store's lock, so not within one expression.
    let checked = settings::languages_checked(&apps::lock(&link.db), link.watch);
    let check_failed = check_failing(&link.db);
    let view = View {
        watch: link.watch,
        multiple: link.multiple,
        active: None,
        packs: Vec::new(),
        busy: None,
        status: None,
        checking: false,
        checked,
        check_failed,
    };
    let mut a = Actor { link, view, token: 0, offers: None, manual_failure: false };
    a.offers = a.link.cache.lock().expect("not poisoned").clone().map(|(_, m)| offers(&m, &a.link.revision));
    if let Err(e) = a.refresh().await {
        tracing::info!(error = format!("{e:#}"), "language packs not listed");
    }
    a.emit();
    // The firmware and app checks go first.
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + Duration::from_secs(90), Duration::from_secs(3600));
    loop {
        tokio::select! {
            op = ops.recv() => {
                match op {
                    None => return,
                    Some(Op::Check) if a.view.busy.is_none() => a.check(true).await,
                    Some(op) => a.handle(op).await,
                }
            }
            _ = tick.tick() => {
                let checked = settings::languages_checked(&apps::lock(&a.link.db), a.link.watch);
                if checked.is_none_or(|at| super::now() - at >= super::updates::EVERY) {
                    a.check(false).await;
                }
            }
        }
    }
}

fn check_failing(db: &apps::Db) -> bool {
    settings::language_check_failing_since(&apps::lock(db)).is_some_and(|since| super::now() - since >= super::QUIET_FAILURES)
}

impl Actor {
    fn emit(&self) {
        let _ = self.link.events.try_send(Event::Languages(Box::new(self.view.clone())));
    }

    fn busy(&mut self, b: Busy) {
        self.view.busy = Some(b);
        self.emit();
    }

    fn next_token(&mut self) -> u8 {
        self.token = self.token.wrapping_add(1);
        self.token
    }

    async fn handle(&mut self, op: Op) {
        if self.view.busy.is_some() && !matches!(op, Op::Refresh | Op::Offers) {
            return;
        }
        let _working = Working::new(&self.link.work);
        match op {
            Op::Refresh => {
                if let Err(e) = self.refresh().await {
                    tracing::info!(error = format!("{e:#}"), "language packs not listed");
                }
                self.emit();
            }
            Op::Offers => {
                let result = fetch_manifest(&self.link.cache, Duration::from_secs(3600)).await.map(|m| offers(&m, &self.link.revision));
                if let Ok(o) = &result {
                    self.offers = Some(o.clone());
                    self.mark_updates();
                    self.emit();
                }
                let _ = self.link.events.try_send(Event::LanguageOffers(result.map_err(|e| format!("{e:#}"))));
            }
            Op::Add(source) => {
                self.view.status = None;
                let result = self.add(source).await;
                self.finish(result).await;
            }
            Op::Remove(slot) => {
                self.view.status = None;
                let result = self.remove(slot).await.map(|name| format!("{name} was removed"));
                self.finish(result).await;
            }
            Op::Select(slot) => {
                self.view.status = None;
                self.busy(Busy::Selecting);
                let result = self.select(slot).await.map(|_| String::new());
                self.finish(result).await;
            }
            Op::Check => {}
            Op::Update(slot) => {
                self.view.status = None;
                let result = self.update(slot).await;
                if let Ok((name, version)) = &result {
                    self.notified_installed(vec![(name.clone(), *version)]);
                }
                self.finish(result.map(|(n, _)| format!("{n} was updated"))).await;
            }
        }
    }

    async fn finish(&mut self, result: Result<String>) {
        self.view.busy = None;
        if let Err(e) = self.refresh().await {
            tracing::info!(error = format!("{e:#}"), "language packs not listed");
        }
        self.view.status = match result {
            Ok(s) if s.is_empty() => None,
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!(error = format!("{e:#}"), "language pack change failed");
                Some(sentence(&format!("{e:#}")))
            }
        };
        self.emit();
    }

    async fn request(&mut self, payload: Vec<u8>, token: u8) -> Result<Response> {
        let reply = self
            .link
            .protocol
            .request(
                endpoint::SYSTEM_MESSAGE,
                &payload,
                endpoint::SYSTEM_MESSAGE,
                |p| match language::parse(p) {
                    Some(Ok(
                        Response::List { token: t, .. } | Response::Removed { token: t, .. } | Response::Selected { token: t, .. },
                    )) => t == token,
                    _ => false,
                },
                Duration::from_secs(5),
            )
            .await?;
        Ok(language::parse(&reply).expect("matched")?)
    }

    async fn list(&mut self) -> Result<(Option<u8>, Vec<Record>)> {
        let token = self.next_token();
        match self.request(language::list(token), token).await? {
            Response::List { active, packs, .. } => Ok((active, packs)),
            _ => Err(anyhow!("the watch answered with something else")),
        }
    }

    async fn refresh(&mut self) -> Result<()> {
        if self.link.multiple {
            let (active, packs) = self.list().await?;
            self.view.active = active;
            self.view.packs = packs
                .into_iter()
                .map(|r| Installed {
                    slot: r.slot,
                    readable: r.readable,
                    translation: r.translation,
                    version: r.version,
                    name: if r.name.is_empty() { r.locale.clone() } else { r.name },
                    locale: r.locale,
                    update: None,
                })
                .collect();
        } else {
            self.view.packs = self
                .link
                .installed
                .iter()
                .map(|(locale, version)| Installed {
                    slot: 0,
                    readable: true,
                    translation: true,
                    version: *version,
                    locale: locale.clone(),
                    name: self.native_name(locale).unwrap_or_else(|| locale.clone()),
                    update: None,
                })
                .collect();
            self.view.active = self.link.installed.as_ref().map(|_| 0);
        }
        self.mark_updates();
        Ok(())
    }

    fn native_name(&self, locale: &str) -> Option<String> {
        let c = canonical(locale);
        self.offers.as_ref()?.iter().find(|o| canonical(&o.locale) == c).map(|o| o.native_name.clone())
    }

    fn mark_updates(&mut self) {
        let Some(offers) = &self.offers else { return };
        for p in &mut self.view.packs {
            p.update = if p.translation { update_for(offers, &p.locale, p.version).cloned() } else { None };
        }
    }

    /// `manual`: asked for, so the list is fetched again and a failure shows at once.
    async fn check(&mut self, manual: bool) {
        let _working = Working::new(&self.link.work);
        self.view.checking = true;
        self.emit();
        let max_age = if manual { Duration::ZERO } else { Duration::from_secs(super::updates::EVERY as u64 / 2) };
        let result = fetch_manifest(&self.link.cache, max_age).await;
        {
            let db = apps::lock(&self.link.db);
            let _ = settings::set_languages_checked(&db, self.link.watch, super::now());
            let _ = settings::set_language_check_failing_since(&db, if result.is_ok() { None } else { Some(super::now()) });
        }
        self.manual_failure = manual && result.is_err();
        self.view.checking = false;
        self.view.checked = Some(super::now());
        self.view.check_failed = self.manual_failure || check_failing(&self.link.db);
        let m = match result {
            Ok(m) => m,
            Err(e) => {
                tracing::info!(error = format!("{e:#}"), "language update check failed");
                self.emit();
                return;
            }
        };
        self.offers = Some(offers(&m, &self.link.revision));
        self.mark_updates();
        self.emit();
        let found: Vec<(u8, String, u16)> =
            self.view.packs.iter().filter_map(|p| p.update.as_ref().map(|u| (p.slot, p.name.clone(), u.version))).collect();
        if found.is_empty() {
            return;
        }
        if !settings::auto_update_languages(&apps::lock(&self.link.db)) {
            let _ = self.link.internal.send(Internal::LanguageUpdates {
                watch: self.link.watch,
                found: found.into_iter().map(|(_, n, v)| (n, v)).collect(),
                installed: false,
            });
            return;
        }
        for (slot, _, _) in found {
            self.handle(Op::Update(slot)).await;
        }
    }

    fn notified_installed(&self, list: Vec<(String, u16)>) {
        let _ = self.link.internal.send(Internal::LanguageUpdates { watch: self.link.watch, found: list, installed: true });
    }

    async fn add(&mut self, source: Source) -> Result<String> {
        let (bytes, label) = match source {
            Source::Offer(id) => {
                let offer = self
                    .offers
                    .as_ref()
                    .and_then(|o| o.iter().find(|o| o.id == id))
                    .cloned()
                    .ok_or_else(|| anyhow!("that language is no longer in the list"))?;
                let bytes = self.download(&offer).await?;
                (bytes, offer.native_name)
            }
            Source::File(path) => {
                let bytes = tokio::fs::read(&path).await.with_context(|| format!("cannot read {}", path.display()))?;
                let label = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                (bytes, label)
            }
        };
        let pack = language::read(&bytes).map_err(|e| anyhow!(e))?;
        let name = match &pack {
            Pack::Translation { name, .. } => name.clone(),
            Pack::Fonts => label,
        };
        let before: Vec<u8> = self.view.packs.iter().map(|p| p.slot).collect();
        if self.link.multiple && before.len() >= language::SLOTS {
            bail!("remove a language to add another");
        }
        self.send(&bytes, &name).await?;
        if let Pack::Translation { locale, version, .. } = &pack {
            if self.link.multiple {
                self.refresh().await?;
                let added = self.view.packs.iter().find(|p| !before.contains(&p.slot) && p.translation).map(|p| p.slot);
                if let Some(slot) = added {
                    self.select(Some(slot)).await?;
                }
            } else {
                self.link.installed = Some((locale.clone(), *version));
            }
        }
        Ok(format!("{name} was added"))
    }

    async fn download(&mut self, offer: &Offer) -> Result<Vec<u8>> {
        let name = offer.native_name.clone();
        self.busy(Busy::Downloading { name: name.clone(), fraction: 0.0 });
        let events = self.link.events.clone();
        let mut view = self.view.clone();
        let mut shown = -1i64;
        download_offer(offer, |f| {
            let percent = (f * 100.0) as i64;
            if percent != shown {
                shown = percent;
                view.busy = Some(Busy::Downloading { name: name.clone(), fraction: f });
                let _ = events.try_send(Event::Languages(Box::new(view.clone())));
            }
        })
        .await
    }

    /// Sends a pack to the first empty slot, or to the only one on older firmware.
    async fn send(&mut self, bytes: &[u8], name: &str) -> Result<()> {
        self.busy(Busy::Sending { name: name.to_string(), fraction: 0.0 });
        let _transfer = self.link.transfer.clone().lock_owned().await;
        let file = if self.link.multiple { language::ADD_FILE } else { language::LEGACY_FILE };
        let protocol = self.link.protocol.clone();
        let init = putbytes::init(bytes.len() as u32, ObjectType::File, 0, file, None);
        let cookie = match firmware::putbytes_request(&protocol, &init, None, Duration::from_secs(35)).await {
            Ok(c) => c,
            Err(_) if self.link.multiple => bail!("the watch has no room for {name}"),
            Err(e) => return Err(e).with_context(|| format!("the watch did not take {name}")),
        };
        let mut sent = 0usize;
        let mut shown = -1i64;
        for chunk in bytes.chunks(putbytes::CHUNK) {
            firmware::putbytes_request(&protocol, &putbytes::put(cookie, chunk), Some(cookie), Duration::from_secs(20)).await?;
            sent += chunk.len();
            let percent = (sent * 100 / bytes.len().max(1)) as i64;
            if percent != shown {
                shown = percent;
                self.busy(Busy::Sending { name: name.to_string(), fraction: sent as f64 / bytes.len().max(1) as f64 });
            }
        }
        firmware::putbytes_request(&protocol, &putbytes::commit(cookie, stm32_crc(bytes)), Some(cookie), Duration::from_secs(20))
            .await
            .with_context(|| format!("{name} did not arrive intact"))?;
        firmware::putbytes_install(&protocol, cookie).await.with_context(|| format!("the watch did not install {name}"))?;
        Ok(())
    }

    async fn remove(&mut self, slot: u8) -> Result<String> {
        let pack =
            self.view.packs.iter().find(|p| p.slot == slot).cloned().ok_or_else(|| anyhow!("that language is no longer on the watch"))?;
        self.busy(Busy::Removing(pack.name.clone()));
        let (version, locale) = if pack.translation { (pack.version, pack.locale.as_str()) } else { (0, "") };
        let token = self.next_token();
        match self.request(language::remove(token, slot, version, locale), token).await? {
            Response::Removed { success: true, .. } => Ok(pack.name),
            _ => bail!("the watch did not remove {}", pack.name),
        }
    }

    async fn select(&mut self, slot: Option<u8>) -> Result<()> {
        let (s, version, locale) = match slot.and_then(|s| self.view.packs.iter().find(|p| p.slot == s)) {
            Some(p) => (p.slot, p.version, p.locale.clone()),
            None if slot.is_some() => bail!("that language is no longer on the watch"),
            None => (language::ENGLISH, 0, String::new()),
        };
        let token = self.next_token();
        match self.request(language::select(token, s, version, &locale), token).await? {
            Response::Selected { success: true, .. } => {
                self.view.active = slot;
                Ok(())
            }
            _ => bail!("the watch did not switch languages"),
        }
    }

    /// Downloads before removing, since a same-locale pack takes a slot of its own.
    async fn update(&mut self, slot: u8) -> Result<(String, u16)> {
        let pack =
            self.view.packs.iter().find(|p| p.slot == slot).cloned().ok_or_else(|| anyhow!("that language is no longer on the watch"))?;
        let offer = pack.update.clone().ok_or_else(|| anyhow!("{} has no update", pack.name))?;
        let bytes = self.download(&offer).await?;
        let new = language::read(&bytes).map_err(|e| anyhow!(e))?;
        let Pack::Translation { name, locale, version } = new else { bail!("the update of {} is not a translation", pack.name) };
        if !self.link.multiple {
            self.send(&bytes, &name).await?;
            self.link.installed = Some((locale, version));
            return Ok((name, version));
        }
        let was_active = self.view.active == Some(slot);
        self.remove(slot).await?;
        self.refresh().await?;
        let before: Vec<u8> = self.view.packs.iter().map(|p| p.slot).collect();
        self.send(&bytes, &name).await.with_context(|| format!("{} was removed but its update was not added", pack.name))?;
        if was_active {
            self.refresh().await?;
            if let Some(added) = self.view.packs.iter().find(|p| !before.contains(&p.slot) && p.translation).map(|p| p.slot) {
                self.select(Some(added)).await?;
            }
        }
        Ok((name, version))
    }
}

fn sentence(s: &str) -> String {
    let mut c = s.chars();
    let mut out: String = c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default();
    if !out.ends_with('.') {
        out.push('.');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        let sha = "a".repeat(64);
        let text = serde_json::json!({
            "schemaVersion": 1,
            "release": "packs-1-1",
            "languages": [
                {"locale": "de_DE", "name": "German", "nativeName": "Deutsch", "version": 22, "updatedAt": "2026-12-24T00:00:00Z",
                 "url": "https://github.com/coredevices/pebbleos-translations/releases/download/packs-1-1/de_DE.pbl",
                 "sha256": sha, "size": 10, "translatedStrings": 50, "totalStrings": 100, "translationUrl": "https://translate.repebble.com/x"},
                {"locale": "zh_Hant", "name": "Chinese (Traditional)", "nativeName": "繁體中文", "version": 16, "updatedAt": "2026-12-24T00:00:00Z",
                 "url": "https://github.com/coredevices/pebbleos-translations/releases/download/packs-1-1/zh_Hant.pbl",
                 "sha256": sha, "size": 10, "translatedStrings": 1, "totalStrings": 1, "translationUrl": "https://translate.repebble.com/x"},
                {"locale": "en_IL", "name": "English + Hebrew", "nativeName": "English + עברית", "version": 4, "updatedAt": "2026-12-24T00:00:00Z",
                 "url": "https://github.com/coredevices/pebbleos-translations/releases/download/packs-1-1/en_IL.pbl",
                 "sha256": sha, "size": 10, "translatedStrings": 1, "totalStrings": 1, "translationUrl": "https://translate.repebble.com/x"}
            ],
            "legacyLanguages": [
                {"locale": "de_DE", "name": "German", "nativeName": "Deutsch", "version": 34, "hardware": "snowy_dvt",
                 "url": "https://binaries.rebble.io/lp/de.pbl", "sha256": sha, "size": 10},
                {"locale": "en_US", "name": "English", "nativeName": "English", "version": 1, "hardware": null,
                 "url": "https://binaries.rebble.io/lp/en.pbl", "sha256": sha, "size": 10},
                {"locale": "ca", "name": "Catalan", "nativeName": "Català", "version": 1, "hardware": null,
                 "url": "https://example.org/ca.pbl", "sha256": sha, "size": 10}
            ]
        });
        Manifest::parse(text.to_string().as_bytes()).unwrap()
    }

    #[test]
    fn picks_packs_per_watch() {
        let m = manifest();
        let core = offers(&m, "obelix_pvt");
        let de = core.iter().find(|o| o.locale == "de_DE").unwrap();
        assert_eq!((de.version, de.kind), (22, OfferKind::Translation { percent: 50 }));
        assert!(core.iter().any(|o| o.locale == "ca" && o.kind == OfferKind::Archived));
        assert!(core.iter().all(|o| o.locale != "en_US"));
        assert_eq!(core.iter().find(|o| o.locale == "en_IL").unwrap().kind, OfferKind::Fonts);
        let time = offers(&m, "snowy_dvt");
        assert_eq!(time.iter().find(|o| o.locale == "de_DE").unwrap().version, 34);
    }

    #[test]
    fn updates_only_to_current_packs() {
        let m = manifest();
        let core = offers(&m, "obelix_pvt");
        assert_eq!(update_for(&core, "de_DE", 21).map(|o| o.version), Some(22));
        assert!(update_for(&core, "de_DE", 22).is_none());
        assert_eq!(update_for(&core, "zh_TW", 15).map(|o| o.locale.as_str()), Some("zh_Hant"));
        assert!(update_for(&core, "ca_ES", 0).is_none());
        let time = offers(&m, "snowy_dvt");
        assert!(update_for(&time, "de_DE", 22).is_none());
    }

    #[test]
    fn refuses_odd_lists() {
        let mut text = serde_json::to_value(serde_json::json!({"schemaVersion": 2, "release": "packs-1", "languages": []})).unwrap();
        assert!(Manifest::parse(text.to_string().as_bytes()).is_err());
        text["schemaVersion"] = 1.into();
        assert!(Manifest::parse(text.to_string().as_bytes()).is_ok());
        text["release"] = "packs-1/../x".into();
        assert!(Manifest::parse(text.to_string().as_bytes()).is_err());
    }

    /// Reads the real list: `LITHIDION_LANGUAGES=/path/manifest.json cargo test --workspace -- --ignored real_list --nocapture`.
    #[test]
    #[ignore]
    fn real_list() {
        let bytes = std::fs::read(std::env::var("LITHIDION_LANGUAGES").expect("LITHIDION_LANGUAGES names a manifest")).unwrap();
        let m = Manifest::parse(&bytes).unwrap();
        for revision in ["obelix_pvt", "snowy_dvt", "silk", "v2_0"] {
            let o = offers(&m, revision);
            let names: Vec<String> = o.iter().map(|o| format!("{} {} {:?}", o.locale, o.version, o.kind)).collect();
            println!("{revision}: {}", names.join(", "));
        }
    }

    fn link(protocol: Protocol, events: async_channel::Sender<Event>, multiple: bool) -> Link {
        let (internal, _) = mpsc::unbounded_channel();
        Link {
            protocol,
            db: Arc::new(Mutex::new(crate::store::Store::open(std::path::Path::new(":memory:")).unwrap())),
            cache: Cache::default(),
            transfer: Default::default(),
            work: Default::default(),
            events,
            internal,
            watch: 1,
            revision: "obelix_pvt".into(),
            multiple,
            installed: None,
        }
    }

    fn slot_record(slot: u8, flags: u8, version: u16, locale: &str, name: &str) -> Vec<u8> {
        let mut out = vec![slot, flags];
        out.extend_from_slice(&version.to_le_bytes());
        let mut l = [0u8; 6];
        l[..locale.len()].copy_from_slice(locale.as_bytes());
        let mut n = [0u8; 30];
        n[..name.len()].copy_from_slice(name.as_bytes());
        out.extend_from_slice(&l);
        out.extend_from_slice(&n);
        out
    }

    /// A pack holding only a catalog with this header.
    fn pack(header: &str) -> Vec<u8> {
        let mut mo = Vec::new();
        for w in [0x9504_12de_u32, 0, 1, 28, 36, 0, 0, 0, 44, header.len() as u32, 45] {
            mo.extend_from_slice(&w.to_le_bytes());
        }
        mo.push(0);
        mo.extend_from_slice(header.as_bytes());
        let mut out = Vec::new();
        for w in [1u32, 0, 0, 1, 0, mo.len() as u32, stm32_crc(&mo)] {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out.resize(12 + 256 * 16, 0);
        out.extend(mo);
        out
    }

    #[tokio::test]
    async fn adds_a_file_and_selects_it() {
        let dir = std::env::temp_dir().join(format!("lithidion-lang-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fr.pbl");
        std::fs::write(&path, pack("Project-Id-Version: 3\nLanguage: fr_FR\nName: Français\n")).unwrap();
        let (protocol, mut sent, frames) = Protocol::loopback();
        let (events, rx) = async_channel::unbounded();
        let (ops, ops_rx) = mpsc::unbounded_channel();
        let actor = tokio::spawn(run(link(protocol, events, true), ops_rx));
        let watch = tokio::spawn(async move {
            let (mut file, mut added, mut selected) = (String::new(), false, false);
            while let Some(frame) = sent.recv().await {
                let endpoint = u16::from_be_bytes([frame[2], frame[3]]);
                let payload = frame[4..].to_vec();
                let reply = if endpoint == endpoint::PUT_BYTES {
                    match payload[0] {
                        0x01 => file = String::from_utf8_lossy(&payload[7..payload.len() - 1]).into_owned(),
                        0x05 => added = true,
                        _ => {}
                    }
                    (endpoint::PUT_BYTES, vec![1, 0, 0, 0, 9])
                } else {
                    let empty = [0u8; 40];
                    match payload[1] {
                        0x0d if added => {
                            let active = if selected { 1 } else { 0xff };
                            let fr = slot_record(1, 7, 3, "fr_FR", "Français");
                            (endpoint::SYSTEM_MESSAGE, [&[0, 0x0e, payload[2], active][..], &empty, &fr, &empty, &empty].concat())
                        }
                        0x0d => (endpoint::SYSTEM_MESSAGE, [&[0, 0x0e, payload[2], 0xff][..], &empty, &empty, &empty, &empty].concat()),
                        0x11 => {
                            assert_eq!(payload[3], 1);
                            selected = true;
                            (endpoint::SYSTEM_MESSAGE, vec![0, 0x13, payload[2], 1, 1])
                        }
                        _ => continue,
                    }
                };
                let _ = frames.send(pebble_protocol::frame::Frame { endpoint: reply.0, payload: reply.1 });
                if selected && file != "lang-add" {
                    panic!("sent to {file}");
                }
            }
        });
        let next = || async {
            loop {
                if let Ok(Event::Languages(v)) = rx.recv().await {
                    return v;
                }
            }
        };
        assert!(next().await.packs.is_empty());
        ops.send(Op::Add(Source::File(path))).unwrap();
        let done = loop {
            let v = next().await;
            if v.busy.is_none() {
                break v;
            }
        };
        assert_eq!(done.status.as_deref(), Some("Français was added"));
        assert_eq!((done.active, done.packs.len()), (Some(1), 1));
        drop(ops);
        actor.await.unwrap();
        watch.abort();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn lists_and_selects() {
        let (protocol, mut sent, frames) = Protocol::loopback();
        let (events, rx) = async_channel::unbounded();
        let (internal, _internal_rx) = mpsc::unbounded_channel();
        let link = Link {
            protocol,
            db: Arc::new(Mutex::new(crate::store::Store::open(std::path::Path::new(":memory:")).unwrap())),
            cache: Cache::default(),
            transfer: Default::default(),
            work: Default::default(),
            events,
            internal,
            watch: 1,
            revision: "obelix_pvt".into(),
            multiple: true,
            installed: None,
        };
        let (ops, ops_rx) = mpsc::unbounded_channel();
        let actor = tokio::spawn(run(link, ops_rx));
        let mut record = vec![0u8, 7, 22, 0];
        record.extend_from_slice(b"de_DE\0");
        let mut name = [0u8; 30];
        name[..7].copy_from_slice(b"Deutsch");
        record.extend_from_slice(&name);
        let empty = [0u8; 40];
        let watch = tokio::spawn(async move {
            while let Some(frame) = sent.recv().await {
                let payload = &frame[4..];
                let reply = match payload[1] {
                    0x0d => [&[0, 0x0e, payload[2], 0xff][..], &record, &empty, &empty, &empty].concat(),
                    0x11 => {
                        assert_eq!(&payload[3..12], &[0, 22, 0, b'd', b'e', b'_', b'D', b'E', 0]);
                        vec![0, 0x13, payload[2], 0, 1]
                    }
                    _ => continue,
                };
                let _ = frames.send(pebble_protocol::frame::Frame { endpoint: endpoint::SYSTEM_MESSAGE, payload: reply });
            }
        });
        let next = || async {
            loop {
                if let Ok(Event::Languages(v)) = rx.recv().await {
                    return v;
                }
            }
        };
        let v = next().await;
        assert_eq!((v.active, v.packs.len(), v.packs[0].name.as_str()), (None, 1, "Deutsch"));
        ops.send(Op::Select(Some(0))).unwrap();
        let v = next().await;
        assert_eq!(v.busy, Some(Busy::Selecting));
        let v = next().await;
        assert_eq!((v.busy.clone(), v.status.clone()), (None, None));
        drop(ops);
        actor.await.unwrap();
        watch.abort();
    }
}
