use oar::runtimes::{
    kimi::KapProjection, muse::MuseProjection, pi::PiProjection, stream::StreamProjection,
};
use oar::{EventBody, ViewNotice};
use serde_json::{Value, json};

/// The compaction end as it goes over the wire.
fn ended(events: &[EventBody]) -> Value {
    json!(events.last().unwrap())
}
fn kimi(sizes: Value) -> Value {
    let mut item = json!({"type":"system","kind":"compaction","item_id":"c","status":"ended","outcome":"completed","trigger":"auto"});
    item.as_object_mut()
        .unwrap()
        .extend(sizes.as_object().unwrap().clone());
    let frame = json!({"type":"item.ended","agent_id":"main","turn_id":"t","item":item});
    ended(&KapProjection::default().fold(frame).body.events)
}

/// The sizes are from upstream's experiments/kimi-kap-wire/wire-samples.jsonl.
#[test]
fn kimi_reports_both_sizes_and_zero_means_it_kept_none() {
    assert_eq!(
        kimi(json!({"tokens_before":31_035,"tokens_after":30_812})),
        json!({"kind":"compaction_ended","compactionId":"c","outcome":"completed","trigger":"auto","tokensBefore":31_035,"tokensAfter":30_812})
    );
    assert_eq!(
        kimi(json!({"tokens_before":0})),
        json!({"kind":"compaction_ended","compactionId":"c","outcome":"completed","trigger":"auto"})
    );
    // A fraction that rounds to nothing is no size either.
    assert_eq!(
        kimi(json!({"tokens_before":1.6,"tokens_after":0.4})),
        json!({"kind":"compaction_ended","compactionId":"c","outcome":"completed","trigger":"auto","tokensBefore":2})
    );
}

#[test]
fn muse_reports_its_token_budget_before_and_after() {
    let item = json!({"itemId":"c","kind":"compaction","status":"completed","trigger":"auto","tokensBefore":182_000,"tokensAfter":41_000});
    let (body, _) =
        MuseProjection::new("s").fold("item/completed", json!({"sessionId":"s","item":item}));
    assert_eq!(
        ended(&body.events),
        json!({"kind":"compaction_ended","compactionId":"c","outcome":"completed","trigger":"auto","tokensBefore":182_000,"tokensAfter":41_000})
    );
}

/// Both count only the kept messages afterwards, so only the first size is reported.
#[test]
fn claude_and_pi_report_only_the_size_before() {
    let boundary = json!({"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"auto","pre_tokens":22_593,"post_tokens":1_386}});
    let claude: Vec<_> = StreamProjection::new("claude", false)
        .fold(boundary)
        .into_iter()
        .flat_map(|command| json!(command)["body"]["events"].as_array().unwrap().clone())
        .collect();
    assert_eq!(
        claude,
        [
            json!({"kind":"compaction_ended","outcome":"completed","trigger":"auto","tokensBefore":22_593})
        ]
    );
    let end = json!({"type":"compaction_end","reason":"threshold","aborted":false,"willRetry":false,"result":{"summary":"s","firstKeptEntryId":"e","tokensBefore":22_593,"estimatedTokensAfter":1_386}});
    assert_eq!(
        ended(&PiProjection::default().fold(end, None).events),
        json!({"kind":"compaction_ended","outcome":"completed","trigger":"threshold","tokensBefore":22_593})
    );
}

#[test]
fn a_compaction_notice_keeps_the_sizes() {
    let event = json!({"kind":"compaction_ended","outcome":"completed","tokensBefore":182_000,"tokensAfter":41_000});
    let event: EventBody = serde_json::from_value(event).unwrap();
    assert_eq!(
        json!(ViewNotice::from_event(&event)),
        json!({"cause":"compaction_ended","outcome":"completed","tokensBefore":182_000,"tokensAfter":41_000})
    );
}
