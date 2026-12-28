use oar::runtimes::{dsh::DshProjection, stream::StreamProjection};
use oar::{EventBody, RawEvent, initial_session_view, tools_of, view_of};
use serde_json::{Value, json};

fn init(runtime: &str, tools: Value) -> Vec<Value> {
    let init = json!({"type":"system","subtype":"init","session_id":"s","model":"m","tools":tools});
    StreamProjection::new(runtime, false)
        .fold(init)
        .into_iter()
        .flat_map(|command| json!(command)["body"]["events"].as_array().unwrap().clone())
        .filter(|event| event["kind"] == "tools")
        .collect()
}

#[test]
fn a_stream_json_init_reports_its_tools_unless_the_list_is_malformed() {
    for runtime in ["claude", "qoder", "qwen"] {
        for names in [json!(["Bash", "mcp__echo__echo"]), json!([])] {
            assert_eq!(
                init(runtime, names.clone()),
                [json!({"kind":"tools","tools":names})]
            );
        }
        for malformed in [Value::Null, json!(["Bash", 7]), json!([""])] {
            assert!(init(runtime, malformed).is_empty(), "{runtime}");
        }
    }
}

#[test]
fn dsh_reports_its_request_tools_only_when_a_well_formed_list_changes() {
    let mut dsh = DshProjection::new("root");
    let mut header = |session: &str, tools: Value| {
        let data = json!({"header":{"config":{},"tools":tools}});
        let event = json!({"type":"request/header","seq":1,"time":2,"data":data});
        let line =
            json!({"type":"native","channel":"session/event","sessionId":session,"event":event});
        json!(dsh.fold(line).0.events)
    };
    let both = json!([{"name":"bash"},{"name":"read"}]);
    let reported = |names: Value| json!([{"kind":"tools","tools":names}]);
    assert_eq!(
        header("root", both.clone()),
        reported(json!(["bash", "read"]))
    );
    assert_eq!(header("root", both.clone()), json!([]));
    assert_eq!(
        header("root", json!([{"name":"bash"},{"name":""}])),
        json!([])
    );
    assert_eq!(header("child", both), reported(json!(["bash", "read"])));
    assert_eq!(header("root", json!([])), reported(json!([])));
}

fn record(seq: i64, session: &str, path: &[&str], events: Value) -> RawEvent {
    serde_json::from_value(json!({"kind":"frame","seq":seq,"sessionId":session,"agentPath":path,"receivedAt":seq,"body":{"type":"native","native":{},"events":events}})).unwrap()
}
fn tools(names: Value) -> Value {
    json!([{"kind":"tools","tools":names}])
}

#[test]
fn only_the_root_agent_sets_the_sessions_tools() {
    let mut records = vec![
        record(0, "root", &[], tools(json!(["Bash", "Read"]))),
        record(1, "root", &["child"], tools(json!(["ChildOnly"]))),
        record(2, "child", &[], tools(json!(["Other"]))),
    ];
    let expected = Some(vec!["Bash".to_owned(), "Read".to_owned()]);
    assert_eq!(tools_of(&records[..0], Some("root")).value, None);
    assert_eq!(tools_of(&records, Some("root")).value, expected);
    assert_eq!(view_of(&records, "test", Some("root")).tools, expected);
    records.push(record(3, "root", &[], tools(json!([]))));
    assert_eq!(tools_of(&records, Some("root")).value, Some(vec![]));
    assert_eq!(view_of(&records, "test", Some("root")).tools, Some(vec![]));
}

#[test]
fn a_view_drops_a_childs_tools_once_it_learns_the_true_root() {
    let link = json!([{"kind":"session_linked","parent":"root","child":"child","via":"tool_call"}]);
    let mut view = initial_session_view(None);
    view.observe(
        &record(0, "child", &[], tools(json!(["ChildOnly"]))),
        "test",
    );
    assert!(view.tools.is_some());
    view.observe(&record(1, "root", &[], link), "test");
    assert_eq!(view.root_session_id.as_deref(), Some("root"));
    assert_eq!(view.tools, None);
}

#[test]
fn an_event_from_another_sdk_round_trips() {
    let wire = json!({"kind":"tools","tools":["Bash"]});
    let event: EventBody = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(json!(event), wire);
}
