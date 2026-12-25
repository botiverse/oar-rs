//! Let Claude save its own login refresh before a query stops its process.
//!
//! Claude renews a stored login that is due as soon as it starts. The login
//! server retires the old refresh token when it answers and Claude saves the
//! new pair afterwards. After stdin EOF it waits only a few seconds for that
//! (about two in 2.1.328, four in 2.1.354). A process stopped in between leaves
//! a retired token; the next refresh is refused and every Claude on the machine
//! is signed out.
//!
//! Claude holds `<config>/.oauth_refresh.lock`, a directory whose modification
//! time it keeps renewing, until the new pair is saved. The macOS Keychain is
//! not read, so there only a refresh that already holds the lock is awaited.
use super::*;
use crate::{
    installation::{env_value, home},
    process::host_kill_grace,
};
use std::path::{Path, PathBuf};
use tokio::time::Instant;

const LOCK_STALE: Duration = Duration::from_secs(5);
/// A query can have its answer just before a due refresh takes the lock.
const START: Duration = Duration::from_secs(1);
const POLL: Duration = Duration::from_millis(25);
/// Claude renews a login with less than this left (2.1.354).
const DUE_MS: f64 = 5. * 60_000.;

async fn refreshing(config: &Path) -> bool {
    tokio::fs::metadata(config.join(".oauth_refresh.lock"))
        .await
        .and_then(|m| m.modified())
        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age < LOCK_STALE))
}
async fn renewal_due(config: &Path) -> bool {
    let Ok(bytes) = tokio::fs::read(config.join(".credentials.json")).await else {
        return false;
    };
    let login = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
    let login = &login["claudeAiOauth"];
    let now = crate::kernel::now_ms() as f64;
    login["refreshToken"]
        .as_str()
        .is_some_and(|t| !t.is_empty())
        && login["refreshTokenExpiresAt"]
            .as_f64()
            .is_none_or(|at| at > now)
        && login["expiresAt"]
            .as_f64()
            .is_some_and(|at| at - now <= DUE_MS)
}
/// Returns once no Claude process is refreshing, or about to refresh, the login
/// under `config`; at the latest after the host's kill grace period.
async fn settled(config: &Path, stored_login: bool) {
    let asked = Instant::now();
    let mut started = refreshing(config).await;
    if !(started || stored_login && renewal_due(config).await) {
        return;
    }
    while asked.elapsed() < host_kill_grace() {
        if refreshing(config).await {
            started = true
        } else if started || asked.elapsed() >= START {
            return;
        }
        tokio::time::sleep(POLL).await
    }
}

/// A short Claude process that is closed only after its login refresh, also
/// when the caller's deadline drops the query first.
pub(crate) struct ClaudeQuery {
    wire: Option<Arc<Wire>>,
    config: Option<PathBuf>,
    /// `CLAUDE_CODE_OAUTH_TOKEN` replaces the stored login (2.1.357).
    stored_login: bool,
}
impl ClaudeQuery {
    pub fn open(launch: Launch) -> Result<Self> {
        let env = &launch.env;
        let config = env_value(env, "CLAUDE_CONFIG_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home(env).ok().map(|h| h.join(".claude")))
            .map(|dir| match &launch.cwd {
                Some(cwd) => cwd.join(dir),
                None => dir,
            });
        let stored_login = env_value(env, "CLAUDE_CODE_OAUTH_TOKEN")
            .is_none_or(|v| v.to_string_lossy().trim().is_empty());
        Ok(Self {
            wire: Some(Wire::open(launch, WireOptions::new(Codec::Stream))?),
            config,
            stored_login,
        })
    }
    fn shutdown(&mut self) -> Option<impl Future<Output = Result<()>> + Send + 'static> {
        let wire = self.wire.take()?;
        let (config, stored_login) = (self.config.take(), self.stored_login);
        Some(async move {
            if let Some(config) = config {
                tokio::select! {
                    () = settled(&config, stored_login) => {}
                    () = wire.exited() => {}
                }
            }
            wire.close().await.map(drop)
        })
    }
    pub async fn close(mut self) -> Result<()> {
        match self.shutdown() {
            // In a task of its own: the wait outlives a caller's deadline.
            Some(work) => tokio::spawn(work)
                .await
                .map_err(|_| Error::protocol("Claude shutdown was interrupted"))?,
            None => Ok(()),
        }
    }
}
impl std::ops::Deref for ClaudeQuery {
    type Target = Wire;
    fn deref(&self) -> &Wire {
        self.wire.as_ref().expect("the query is open")
    }
}
impl Drop for ClaudeQuery {
    fn drop(&mut self) {
        if let Ok(runtime) = tokio::runtime::Handle::try_current()
            && let Some(work) = self.shutdown()
        {
            runtime.spawn(work);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_due_stored_login_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let login = |token: &str, left: f64| {
            let expires = crate::kernel::now_ms() as f64 + left;
            json!({"claudeAiOauth":{"refreshToken":token,"expiresAt":expires}}).to_string()
        };
        assert!(!renewal_due(dir.path()).await);
        for (text, due) in [
            (login("r", 60_000.), true),
            (login("r", 600_000.), false),
            (login("", 60_000.), false),
            ("not JSON".into(), false),
        ] {
            std::fs::write(dir.path().join(".credentials.json"), &text).unwrap();
            assert_eq!(renewal_due(dir.path()).await, due, "{text}");
        }
        for (token, stored) in [("", true), ("synthetic", false)] {
            let mut launch = Launch::new("/bin/cat").cwd(dir.path());
            for (key, value) in [
                ("CLAUDE_CONFIG_DIR", "config"),
                ("CLAUDE_CODE_OAUTH_TOKEN", token),
            ] {
                launch.env.insert(key.into(), Some(value.into()));
            }
            let query = ClaudeQuery::open(launch).unwrap();
            assert_eq!(query.stored_login, stored);
            assert_eq!(query.config, Some(dir.path().join("config")));
            query.close().await.unwrap();
        }
    }
}
