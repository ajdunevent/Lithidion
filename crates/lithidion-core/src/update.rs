//! Moving to a newer installed version: telling builds apart, and starting the latest one.

use anyhow::{Context, Result};
use std::cmp::Ordering;
use std::collections::HashMap;

/// Made by Flatpak in the running version's `/app` once a newer version is installed.
pub const UPDATED: &str = "/app/.updated";

/// A build ID is `{version}-{build time in hex}`.
fn parse(build: &str) -> Option<(Vec<u64>, u128)> {
    let (version, time) = build.rsplit_once('-')?;
    let version = version.split('.').map(|p| p.parse().ok()).collect::<Option<Vec<u64>>>()?;
    Some((version, u128::from_str_radix(time, 16).ok()?))
}

/// How `other` compares with `ours`. One that cannot be read is older.
pub fn compare(other: &str, ours: &str) -> Ordering {
    let (Some((v, t)), Some((our_v, our_t))) = (parse(other), parse(ours)) else {
        return if other == ours { Ordering::Equal } else { Ordering::Less };
    };
    let len = v.len().max(our_v.len());
    let part = |v: &[u64], i: usize| v.get(i).copied().unwrap_or(0);
    (0..len).map(|i| part(&v, i).cmp(&part(&our_v, i))).find(|o| o.is_ne()).unwrap_or_else(|| t.cmp(&our_t))
}

/// Starts the latest installed version of this app's `args[0]`, through the Flatpak portal.
pub async fn spawn_latest(args: &[&str]) -> Result<()> {
    const LATEST_VERSION: u32 = 2;
    let conn = zbus::Connection::session().await.context("no session bus")?;
    let bytes = |s: &str| {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        v
    };
    let argv: Vec<Vec<u8>> = args.iter().map(|a| bytes(a)).collect();
    let fds: HashMap<u32, zbus::zvariant::Fd> = HashMap::new();
    let env: HashMap<&str, &str> = HashMap::new();
    let options: HashMap<&str, zbus::zvariant::Value> = HashMap::new();
    let reply = conn
        .call_method(
            Some("org.freedesktop.portal.Flatpak"),
            "/org/freedesktop/portal/Flatpak",
            Some("org.freedesktop.portal.Flatpak"),
            "Spawn",
            &(bytes("/"), argv, fds, env, LATEST_VERSION, options),
        )
        .await
        .context("the Flatpak portal did not start it")?;
    let pid: u32 = reply.body().deserialize()?;
    tracing::info!(pid, program = args[0], "started the latest version");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_compare_in_order() {
        assert_eq!(compare("0.1.10-1", "0.1.9-ff"), Ordering::Greater);
        assert_eq!(compare("0.1.9-ff", "0.1.10-1"), Ordering::Less);
        assert_eq!(compare("0.2-5", "0.2.0-5"), Ordering::Equal);
        assert_eq!(compare("0.2.0-1a", "0.2.0-f"), Ordering::Greater);
        assert_eq!(compare("0.2.0-f", "0.2.0-1a"), Ordering::Less);
        assert_eq!(compare("", "0.2.0-1"), Ordering::Less);
        assert_eq!(compare("garbage", "0.2.0-1"), Ordering::Less);
        assert_eq!(compare("1.0.0-x", "0.2.0-1"), Ordering::Less);
    }
}
