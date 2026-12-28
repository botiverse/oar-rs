//! Ports of upstream tests/tasks.test.ts: which frames belong to a task's child.
use oar::runtimes::{
    Packet, Projector, acp::AcpProjection, kimi::KapProjection, stream::StreamProjection,
};
use oar::{RawEvent, tasks_of};
use serde_json::{Value, json};

fn record(seq: usize, path: &Value, events: &Value) -> RawEvent {
    serde_json::from_value(json!({
        "kind":"frame","sessionId":"root","agentPath":path,"seq":seq,"receivedAt":seq * 10,
        "body":{"type":"native","native":{},"events":events},
    }))
    .unwrap()
}
fn tasks(records: &[RawEvent]) -> Value {
    json!(tasks_of(records, Some("root")).value)
}
/// Each native message's agent path and events, and the tasks they add up to.
fn claude(resumed: bool, messages: &[Value]) -> (Vec<(Value, Value)>, Value) {
    let mut projection = StreamProjection::new("claude", resumed);
    projection.prompted("external");
    let frames: Vec<_> = messages
        .iter()
        .flat_map(|message| projection.fold(message.clone()))
        .map(|command| {
            let mut command = json!(command);
            assert_eq!(command["kind"], "frame");
            (
                command["agentPath"].take(),
                command["body"]["events"].take(),
            )
        })
        .collect();
    let records: Vec<_> = frames
        .iter()
        .enumerate()
        .map(|(seq, (path, events))| record(seq, path, events))
        .collect();
    (frames, tasks(&records))
}
fn call(parent: Option<&str>, id: &str, name: &str) -> Value {
    json!({"type":"assistant","parent_tool_use_id":parent,"message":{"id":format!("m-{id}"),"role":"assistant","content":[{"type":"tool_use","id":id,"name":name,"input":{}}]}})
}
fn started(task: &str, call: &str) -> Value {
    json!({"type":"system","subtype":"task_started","task_id":task,"tool_use_id":call,"task_type":"local_agent","subagent_type":"Explore","description":"Inspect","is_backgrounded":true})
}
fn says(parent: &str, task: &str, id: &str) -> Value {
    json!({"type":"assistant","parent_tool_use_id":parent,"agent_id":task,"message":{"id":id,"role":"assistant","model":"sonnet","content":[{"type":"text","text":id}]}})
}
fn done(task: &str, call: &str) -> Value {
    json!({"type":"system","subtype":"task_notification","task_id":task,"tool_use_id":call,"status":"completed"})
}
fn task_started(call: &str, path: Option<Value>) -> Value {
    let mut event = json!({"kind":"task_started","taskId":"a1","taskType":"agent","nativeType":"local_agent","subagentType":"Explore","description":"Inspect","toolCallId":call,"background":true});
    if let Some(path) = path {
        event["childAgentPath"] = path
    }
    event
}
fn text(id: &str) -> Value {
    json!({"kind":"text_delta","text":id,"messageId":id})
}

#[test]
fn a_woken_claude_subagent_keeps_the_path_it_was_spawned_with() {
    let (frames, tasks) = claude(
        false,
        &[
            call(None, "spawn", "Agent"),
            started("a1", "spawn"),
            says("spawn", "a1", "first"),
            done("a1", "spawn"),
            call(None, "send", "SendMessage"),
            started("a1", "send"),
            says("spawn", "a1", "second"),
        ],
    );
    assert_eq!(
        frames[1].1,
        json!([task_started("spawn", Some(json!(["spawn"])))])
    );
    assert_eq!(
        frames[2],
        (
            json!(["spawn"]),
            json!([{"kind":"model","model":"sonnet"}, text("first")])
        )
    );
    assert_eq!(
        frames[5].1,
        json!([task_started("send", Some(json!(["spawn"])))])
    );
    assert_eq!(frames[6], (json!(["spawn"]), json!([text("second")])));
    assert_eq!(
        tasks,
        json!([{"taskId":"a1","sessionId":"root","agentPath":[],"taskType":"agent","nativeType":"local_agent","subagentType":"Explore","description":"Inspect","toolCallId":"send","childAgentPath":["spawn"],"background":true,"status":"running","startedAt":50}])
    );
}
#[test]
fn after_a_resume_the_first_child_frame_says_the_path() {
    let link = json!({"kind":"task_updated","taskId":"a1","childAgentPath":["spawn"]});
    let model = json!({"kind":"model","model":"sonnet"});
    let (frames, tasks) = claude(
        true,
        &[
            call(None, "send", "SendMessage"),
            started("a1", "send"),
            says("spawn", "a1", "first"),
            says("spawn", "a1", "second"),
            done("a1", "send"),
            started("a1", "again"),
        ],
    );
    assert_eq!(frames[1].1, json!([task_started("send", None)]));
    assert_eq!(frames[2].1, json!([link, model, text("first")]));
    assert_eq!(frames[3].1, json!([text("second")]));
    assert_eq!(
        frames[5].1,
        json!([task_started("again", Some(json!(["spawn"])))])
    );
    assert_eq!(tasks[0]["childAgentPath"], json!(["spawn"]));

    // A tool result or an error of the CLI's own can be that first frame too.
    let result = json!({"type":"user","parent_tool_use_id":"spawn","agent_id":"a1","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tool","content":"ok"}]}});
    let mut error = says("spawn", "a1", "error");
    error["is_api_error_message"] = json!(true);
    error["message"]["model"] = json!("<synthetic>");
    let (frames, _) = claude(
        true,
        &[
            started("a1", "send"),
            result.clone(),
            says("spawn", "a1", "x"),
        ],
    );
    assert_eq!(frames[1].1[0], link);
    assert_eq!(frames[1].1[1]["kind"], "tool_call_ended");
    assert_eq!(frames[2].1, json!([model, text("x")]));
    let (frames, _) = claude(true, &[started("a1", "send"), error]);
    assert_eq!(frames[1].1, json!([link]));
}
#[test]
fn a_nested_claude_subagent_has_the_whole_path() {
    let (frames, tasks) = claude(
        false,
        &[
            call(None, "outer", "Agent"),
            started("o", "outer"),
            call(Some("outer"), "inner", "Task"),
            // Claude does not say here which subagent started it.
            started("i", "inner"),
            says("inner", "i", "nested"),
        ],
    );
    assert_eq!(frames[3].0, json!([]));
    assert_eq!(frames[3].1[0]["childAgentPath"], json!(["outer", "inner"]));
    assert_eq!(frames[4].0, json!(["outer", "inner"]));
    assert_eq!(frames[4].1[0]["kind"], "model", "nothing new to say");
    assert_eq!(tasks[1]["childAgentPath"], json!(["outer", "inner"]));
}
#[test]
fn a_command_has_no_child_path() {
    let mut command = started("b", "spawn");
    command["task_type"] = json!("local_bash");
    let (frames, _) = claude(false, &[call(None, "spawn", "Agent"), command]);
    assert_eq!(frames[1].1[0]["taskType"], "shell");
    assert!(frames[1].1[0].get("childAgentPath").is_none());
}
#[test]
fn a_task_view_keeps_the_path_and_finds_the_parent() {
    let root = json!([]);
    let start = |call: &str| json!({"kind":"task_started","taskId":"t","taskType":"agent","toolCallId":call});
    let end = json!([{"kind":"task_ended","taskId":"t","status":"completed"}]);
    let mut first = start("spawn");
    first["childAgentPath"] = json!(["spawn"]);
    let again = [
        record(0, &root, &json!([first])),
        record(1, &root, &end),
        record(2, &root, &json!([start("send")])),
    ];
    assert_eq!(
        tasks(&again),
        json!([{"taskId":"t","sessionId":"root","agentPath":[],"taskType":"agent","toolCallId":"send","childAgentPath":["spawn"],"status":"running","startedAt":20}])
    );
    // Without a start, the child's own frame makes the row and the parent's end takes it over.
    let child = json!(["spawn"]);
    let link = json!([{"kind":"task_updated","taskId":"t","childAgentPath":child}]);
    assert_eq!(
        tasks(&[record(0, &child, &link), record(1, &root, &end)]),
        json!([{"taskId":"t","sessionId":"root","agentPath":[],"taskType":"other","childAgentPath":["spawn"],"status":"completed","endedAt":10}])
    );
}
#[test]
fn kimi_corrects_the_path_once_it_knows_the_call() {
    let mut projection = KapProjection::default();
    let mut task = json!({"type":"task","agent_id":"main","task_id":"t","child_agent_id":"agent","kind":"subagent","status":"running"});
    assert_eq!(
        json!(projection.fold(task.clone()).body.events),
        json!([{"kind":"task_started","taskId":"t","taskType":"agent","nativeType":"subagent","childAgentPath":["t"]}])
    );
    task["parent_tool_call_id"] = json!("call");
    assert_eq!(
        json!(projection.fold(task).body.events),
        json!([{"kind":"task_updated","taskId":"t","status":"running","childAgentPath":["call"]}])
    );
    let child = json!({"type":"agent","agent_id":"agent","model":"m"});
    assert_eq!(projection.fold(child).at.agent_path, ["call"]);
}
#[test]
fn other_runtimes_report_the_kind_of_subagent() {
    let qwen = json!({"type":"system","subtype":"task_started","data":{"task_id":"t","subagent_type":"Explore"}});
    for (runtime, message) in [("qoder", started("t", "spawn")), ("qwen", qwen)] {
        let frame = json!(StreamProjection::new(runtime, false).fold(message));
        let event = &frame[0]["body"]["events"][0];
        assert_eq!(event["subagentType"], "Explore", "{runtime}");
        assert!(event.get("childAgentPath").is_none(), "{runtime}");
    }
    let mut grok = Packet::new(
        "_x.ai/session_notification",
        json!({"sessionId":"root","update":{"sessionUpdate":"subagent_spawned","subagent_id":"t","subagent_type":"Explore","child_session_id":"c"}}),
    );
    let events = json!(AcpProjection::new("grok", "root").project(&mut grok));
    let event = events.as_array().unwrap().last().unwrap();
    assert_eq!(event["nativeType"], "Explore");
    assert_eq!(event["subagentType"], "Explore");
}
