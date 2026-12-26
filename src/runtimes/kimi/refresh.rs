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
//!
//! Without the lock, two Kimi processes send the same refresh token. The login
//! server refuses the second, and unless the first has saved its new login
//! within 100 ms, Kimi marks the login as rejected, sometimes over the saved
//! one. So one query of this process renews a due login and the others wait for
//! its Kimi process to end. Meanwhile nothing here opens the login file: Kimi
//! renames the new file over it once, which Windows refuses while it is open.
use super::*;
use std::path::{Path, PathBuf};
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
pub(crate) fn code_home(env: &Environment) -> Result<PathBuf> {
    match installation::env_value(env, "KIMI_CODE_HOME").filter(|v| !v.is_empty()) {
        Some(home) => Ok(home.into()),
        None => Ok(installation::home(env)?.join(".kimi-code")),
    }
}
fn has_lock(env: &Environment) -> bool {
    cfg!(any(target_os = "macos", target_os = "linux"))
        && installation::env_value(env, "KIMI_DISABLE_OAUTH_LOCK").is_none_or(|v| v != "1")
}
static RENEWING: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// Held by a query from before it starts Kimi until that process has ended.
pub(crate) struct RefreshTurn(Option<PathBuf>);
impl RefreshTurn {
    pub(super) fn none() -> Self {
        Self(None)
    }
}
impl Drop for RefreshTurn {
    fn drop(&mut self) {
        if let Some(home) = &self.0 {
            RENEWING.lock().remove(home);
        }
    }
}
/// While a login is due and Kimi takes no lock, the first query goes ahead and
/// the others start together after it. They wait for one process only, and at
/// most the kill grace period: a build that does not refresh at startup, or a
/// login server that does not answer, must not queue every query.
pub(crate) async fn refresh_turn(home: &Path, env: &Environment) -> RefreshTurn {
    let running = || RENEWING.lock().contains(home);
    if has_lock(env) || (!running() && !renewal_due(home).await) {
        return RefreshTurn::none();
    }
    if RENEWING.lock().insert(home.to_owned()) {
        return RefreshTurn(Some(home.to_owned()));
    }
    let asked = Instant::now();
    while running() && asked.elapsed() < process::host_kill_grace() {
        tokio::time::sleep(POLL).await
    }
    RefreshTurn::none()
}
/// Returns once no Kimi process is refreshing, or about to refresh, a login
/// under `home`; at the latest after the host's kill grace period.
pub(crate) async fn refresh_settled(home: &Path, env: &Environment) {
    if !has_lock(env) {
        // Nothing shows the refresh, and looking at the login could break its save.
        if RENEWING.lock().contains(home) {
            tokio::time::sleep(START).await
        }
        return;
    }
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
