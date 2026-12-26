//! A resumed session can need a compaction before its first prompt runs.
#![cfg(unix)]
mod common;
use common::*;
use oar::*;
use std::time::Duration;
use tokio::time::{sleep, timeout};

async fn open(dir: &tempfile::TempDir, compaction_ms: u64) -> Session {
    let options = SessionOptions::new(dir.path())
        .env("OAR_PI_AGENT_DIR", dir.path().display().to_string())
        .env("FAKE_PI_COMPACTION_MS", compaction_ms.to_string());
    pi_cli_runtime()
        .session(
            &local_fixture(dir.path(), "pi-prerun.mjs", "1.9.0"),
            options,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn abort_reaches_pi_while_it_compacts_before_the_run() {
    // Before and after compaction_start; the compaction alone takes a minute.
    for wait in [0, 600] {
        let dir = tempfile::tempdir().unwrap();
        let session = open(&dir, 60_000).await;
        let (run, abort) = timeout(Duration::from_secs(5), async {
            tokio::join!(session.prompt_and_wait("go"), async {
                sleep(Duration::from_millis(wait)).await;
                session.abort().await
            })
        })
        .await
        .expect("the abort waited for the compaction");
        abort.unwrap().ensure_accepted().unwrap();
        assert!(matches!(run.unwrap().outcome(), Some(TurnOutcome::Aborted)));
        session.dispose().await.unwrap();
    }
}
