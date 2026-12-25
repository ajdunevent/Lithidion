//! Newer store releases of a watch's installed apps.

use crate::appstore::{self, Source, StoreApp};
use crate::store::App;
use pebble_protocol::hardware::AppPlatform;

/// How often a watch's apps are looked up.
pub const EVERY: i64 = 24 * 3600;

/// The store listing of each app that has a newer release there.
pub async fn find(apps: Vec<App>, platform: AppPlatform) -> Vec<StoreApp> {
    let lookups = apps.into_iter().filter_map(|a| {
        let (source, id) = a.store.clone()?;
        let source = Source::from_key(&source)?;
        Some(async move {
            match appstore::app(source, id, platform).await {
                Ok(found) if found.uuid == a.uuid && appstore::newer(&found.version, &a.version) => Some(found),
                Ok(_) => None,
                Err(e) => {
                    tracing::info!(app = %a.title, error = format!("{e:#}"), "update not looked up");
                    None
                }
            }
        })
    });
    futures::future::join_all(lookups).await.into_iter().flatten().collect()
}

/// The updates still newer than what is installed.
pub fn still_newer(updates: &[StoreApp], installed: &[App]) -> Vec<StoreApp> {
    updates.iter().filter(|u| installed.iter().any(|a| a.uuid == u.uuid && appstore::newer(&u.version, &a.version))).cloned().collect()
}
