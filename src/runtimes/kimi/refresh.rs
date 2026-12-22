//! Wait for Kimi's own login refresh before a query stops its process.
//!
//! From 2.10.0 every `kimi web` and `kimi acp` renews a login due for renewal
//! as soon as it starts. The login server retires the old refresh token when it
//! answers and Kimi saves the new one afterwards, so a process stopped in
//! between leaves a login that can never be renewed. `kimi acp` waits only
//! about two seconds for the refresh after stdin EOF (2.10.2).
//!
//! Kimi holds `<home>/oauth/<slot>.lock`, a directory whose modification time it
//! renews every 2.5 seconds, from before the request until after the save. It
//! takes no lock on Windows or with `KIMI_DISABLE_OAUTH_LOCK=1`.
use super::*;
use std::path::Path;
use tokio::time::Instant;

const LOCK_STALE: Duration = Duration::from_secs(5);
/// `authenticate` can answer just before a due refresh takes its lock.
const START: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(25);

async fn names(dir: &Path, extension: &str) -> Vec<std::path::PathBuf> {
    let mut found = vec![];
    if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == extension) {
                found.push(path)
            }
        }
    }
    found
}
async fn refreshing(home: &Path) -> bool {
    for lock in names(&home.join("oauth"), "lock").await {
        // The lock may be released between the two reads.
        let Ok(modified) = tokio::fs::metadata(lock).await.and_then(|m| m.modified()) else {
            continue;
        };
        if modified.elapsed().is_ok_and(|age| age < LOCK_STALE) {
            return true;
        }
    }
    false
}
/// Kimi renews a login with under five minutes, or half of its lifetime, left.
async fn renewal_due(home: &Path) -> bool {
    for file in names(&home.join("credentials"), "json").await {
        let Ok(bytes) = tokio::fs::read(file).await else {
            continue;
        };
        let token = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
        let lifetime = token["expires_in"].as_f64().unwrap_or(0.);
        if token["refresh_token"]
            .as_str()
            .is_some_and(|t| !t.is_empty())
            && token["expires_at"].as_f64().is_some_and(|at| {
                at - crate::kernel::now_ms() as f64 / 1000. < f64::max(300., lifetime / 2.)
            })
        {
            return true;
        }
    }
    false
}
/// Returns once no Kimi process is refreshing, or about to refresh, a login
/// under `home`; at the latest after the host's kill grace period.
pub(crate) async fn refresh_settled(home: &Path) {
    let asked = Instant::now();
    let mut started = false;
    while asked.elapsed() < process::host_kill_grace() {
        if refreshing(home).await {
            started = true
        } else if started || asked.elapsed() >= START || !renewal_due(home).await {
            return;
        }
        tokio::time::sleep(POLL).await
    }
}
