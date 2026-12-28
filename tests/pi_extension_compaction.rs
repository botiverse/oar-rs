//! Pi extensions can compact a session the SDK considers idle.
#![cfg(unix)]
mod common;
use common::*;
use oar::*;
use std::time::Duration;
use tokio::time::{sleep, timeout};

const LATER: &str = "00000000-0000-4000-8000-000000000001";

async fn compacting(dir: &tempfile::TempDir, reason: &str) -> Session {
    let options =
        SessionOptions::new(dir.path()).env("OAR_PI_AGENT_DIR", dir.path().display().to_string());
    let session = pi_cli_runtime()
        .session(
            &local_fixture(dir.path(), "pi-extension-compaction.mjs", "1.12.0"),
            options,
        )
        .await
        .unwrap();
    prompt(&session, format!("/{reason}")).await;
    until(&session, |e| {
        matches!(e, EventBody::CompactionStarted { .. })
    })
    .await;
    session
}
async fn until(session: &Session, wanted: impl Fn(&EventBody) -> bool) {
    timeout(Duration::from_secs(5), async {
        while !session
            .records()
            .iter()
            .any(|r| r.events().iter().any(&wanted))
        {
            sleep(Duration::from_millis(10)).await
        }
    })
    .await
    .expect("missing event")
}

#[tokio::test]
async fn input_waits_for_a_compaction_an_extension_started() {
    for reason in ["manual", "threshold"] {
        let dir = tempfile::tempdir().unwrap();
        let session = compacting(&dir, reason).await;
        let refused = session.prompt("now").await.unwrap();
        assert_eq!(refused.code, Some(RejectionCode::Busy), "{reason}");
        let compact = session.compact(CompactionOptions::default()).await.unwrap();
        assert!(
            matches!(
                compact,
                CompactionOutcome::Rejected {
                    code: RejectionCode::Busy,
                    ..
                }
            ),
            "{reason}: {compact:?}"
        );
        let queued = session.queue(Input::new("later").id(LATER)).await.unwrap();
        assert_eq!(queued.code, None, "{reason}");
        std::fs::write(dir.path().join("release"), "").unwrap();
        let end = timeout(
            Duration::from_secs(5),
            session.await_turn_end(queued.request.seq, Some(LATER)),
        )
        .await
        .unwrap_or_else(|_| panic!("the queued input was lost: {reason}"))
        .unwrap();
        assert_eq!(end, TurnEnd::Outcome(TurnOutcome::completed()), "{reason}");
        session.dispose().await.unwrap();
    }
}

#[tokio::test]
async fn abort_stops_a_compaction_an_extension_started() {
    let dir = tempfile::tempdir().unwrap();
    let session = compacting(&dir, "manual").await;
    // There is no run to steer.
    let steer = session.steer("now").await.unwrap();
    assert_eq!(steer.code, Some(RejectionCode::Busy));
    session.abort().await.unwrap().ensure_accepted().unwrap();
    until(&session, |e| {
        matches!(
            e,
            EventBody::CompactionEnded {
                outcome: CompactionResult::Aborted,
                ..
            }
        )
    })
    .await;
    let idle = session.abort().await.unwrap();
    assert_eq!(idle.code, Some(RejectionCode::NoActiveTurn));
    session.dispose().await.unwrap();
}
