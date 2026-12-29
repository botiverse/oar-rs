use super::*;
#[derive(Default)]
pub struct KapProjection {
    models: HashMap<String, String>,
    effort: HashMap<String, String>,
    history: HashSet<String>,
    system: HashSet<String>,
    snapshots: HashSet<String>,
    active: HashMap<String, String>,
    started: HashSet<String>,
    ended: HashSet<String>,
    steps: HashMap<String, HashMap<i64, TokenTotals>>,
    tokens: HashMap<String, TokenTotals>,
    paths: HashMap<String, Vec<String>>,
    subscribed: HashSet<String>,
    prompts: HashMap<String, Vec<String>>,
    users: HashSet<String>,
    tools: HashSet<String>,
    emitted: HashMap<String, usize>,
    inputs: HashMap<String, String>,
    finished: HashSet<String>,
    compactions: HashSet<String>,
    compacted: HashSet<String>,
    /// Agents whose failed compaction item still awaits its `compaction.cancelled` notice.
    compaction_failed: HashSet<Vec<String>>,
    /// By agent path: the `compacting_started_at` whose start was reported, and
    /// whether its item or notice arrived.
    compaction_live: HashMap<Vec<String>, (String, bool)>,
    tasks: HashSet<String>,
    done: HashSet<String>,
    seen: HashSet<String>,
    thinking: HashSet<String>,
    pub(super) live: Arc<Mutex<Live>>,
}
pub struct KapFrame {
    pub at: RecordAt,
    pub body: FrameBody,
    pub subscribe: Vec<String>,
    pub interaction: Option<(String, String)>,
}
pub fn kap_usage(v: &Value) -> Option<TokenTotals> {
    let cache_read = v["input_cache_read"].as_i64();
    let cache_write = v["input_cache_creation"].as_i64();
    let input = v["input_other"].as_i64();
    let output = v["output"].as_i64();
    if [input, output, cache_read, cache_write]
        .iter()
        .all(Option::is_none)
    {
        return None;
    }
    Some(TokenTotals {
        input: input
            .unwrap_or_default()
            .saturating_add(cache_read.unwrap_or_default())
            .saturating_add(cache_write.unwrap_or_default()),
        output: output.unwrap_or_default(),
        reasoning: None,
        cache_read,
        cache_write,
    })
}
fn turn_outcome(t: &Value) -> TurnOutcome {
    use FailureClass::*;
    if t["outcome"] == "completed" {
        return TurnOutcome::completed();
    }
    let end = key(t, "end_reason");
    if t["outcome"] == "interrupted" || matches!(end, "user_cancelled" | "aborted") {
        return TurnOutcome::Aborted;
    }
    let e = &t["error"];
    let status = e["status_code"].as_u64().and_then(|s| s.try_into().ok());
    let code = key(e, "code");
    let failure = match code {
        "provider.auth_error" => Auth,
        "provider.rate_limit" => RateLimited,
        "provider.overloaded" => Overloaded,
        "provider.filtered" => ModelRefused,
        _ if matches!(end, "filtered" | "blocked") => ModelRefused,
        "context.overflow" => InputTooLarge,
        "model.not_configured" | "model.config_invalid" => ModelUnavailable,
        "loop.max_steps_exceeded" => LimitReached,
        _ if end == "max_steps" => LimitReached,
        "provider.connection_error" => Provider,
        _ => status
            .map(failure_from_status)
            .filter(|f| *f != Unknown)
            .unwrap_or(if code == "provider.api_error" {
                Provider
            } else {
                Unknown
            }),
    };
    let reason = first_string(e, &["message", "code"]).unwrap_or_else(|| {
        if end.is_empty() {
            "Kimi turn failed".into()
        } else {
            format!("Turn ended ({end})")
        }
    });
    TurnOutcome::Failed {
        reason,
        failure,
        status,
        credential: (failure == Auth && status == Some(401)).then_some(CredentialProblem::Rejected),
        resets_at: None,
        rate_limit_type: None,
    }
}
impl KapProjection {
    fn usage(&mut self, agent: &str, t: TokenTotals, ev: &mut Vec<E>) {
        let t = TokenTotals {
            input: t.input.max(0),
            output: t.output.max(0),
            cache_read: t.cache_read.map(|n| n.max(0)),
            cache_write: t.cache_write.map(|n| n.max(0)),
            ..t
        };
        if t.input == 0
            && t.output == 0
            && t.cache_read.unwrap_or_default() == 0
            && t.cache_write.unwrap_or_default() == 0
        {
            return;
        }
        let total = self.tokens.entry(agent.into()).or_default();
        *total = *total + t;
        ev.push(E::Usage {
            usage: UsageReport {
                tokens: Some(*total),
                ..Default::default()
            },
        })
    }
    fn update(&mut self, agent: &str, turn: &str, v: &Value, ev: &mut Vec<E>) {
        if self.history.contains(turn) || self.system.contains(turn) {
            return;
        }
        let step = &v["step"];
        if let (Some(i), Some(t)) = (step["index"].as_i64(), kap_usage(&step["usage"])) {
            let prev = self
                .steps
                .entry(turn.into())
                .or_default()
                .insert(i, t)
                .unwrap_or_default();
            self.usage(agent, t - prev, ev);
        }
        let retry = &v["retry"];
        if let Some(attempt) = retry["attempt"].as_u64() {
            ev.push(E::Retry {
                attempt,
                max_attempts: retry["max_attempts"].as_u64(),
                delay_ms: retry["delay_ms"].as_f64(),
                reason: text(&retry["error"], "message"),
            })
        }
    }
    fn turn(&mut self, agent: &str, t: &Value, start: bool, ev: &mut Vec<E>) -> Option<String> {
        let id = text(t, "turn_id")?;
        if t["kind"] == "system" {
            self.system.insert(id);
            return None;
        }
        if self.system.contains(&id) || self.history.contains(&id) {
            return None;
        }
        if start {
            if !self.started.insert(id.clone()) {
                return None;
            }
            self.active.insert(agent.into(), id.clone());
            if agent == "main" {
                self.live.lock().start(&id, t)
            }
            ev.push(E::TurnActive { input_id: None })
        } else {
            if !self.ended.insert(id.clone()) {
                return None;
            }
            if self.active.get(agent) == Some(&id) {
                self.active.remove(agent);
            }
            let summed = self
                .steps
                .remove(&id)
                .unwrap_or_default()
                .into_values()
                .fold(TokenTotals::default(), |a, b| a + b);
            if let Some(t) = kap_usage(&t["usage"]) {
                self.usage(agent, t - summed, ev)
            }
            let ids = self.prompts.remove(&id).unwrap_or_default();
            let outcome = turn_outcome(t);
            if agent == "main" {
                self.live.lock().end(&id, &outcome)
            }
            ev.push(E::TurnEnded {
                outcome,
                input_id: (ids.len() == 1).then(|| ids[0].clone()),
                input_ids: (ids.len() > 1).then_some(ids),
                fork_anchor: None,
            })
        }
        Some(id)
    }
    fn child(&mut self, path: &[String], call: &str, child: &str, subscribe: &mut Vec<String>) {
        if child == "main" || child.is_empty() {
            return;
        }
        self.paths.entry(child.into()).or_insert_with(|| {
            let mut p = path.to_vec();
            p.push(call.into());
            p
        });
        if self.subscribed.insert(child.into()) {
            subscribe.push(child.into())
        }
    }
    fn task(
        &mut self,
        path: &[String],
        v: &Value,
        snapshot: bool,
        ev: &mut Vec<E>,
        subscribe: &mut Vec<String>,
    ) {
        let Some(id) = text(v, "task_id") else { return };
        self.live.lock().tasks.insert(
            id.clone(),
            text(v, "agent_id").unwrap_or_else(|| "main".into()),
        );
        let child = key(v, "child_agent_id");
        let prior = self.paths.get(child).and_then(|p| p.last()).cloned();
        let call = text(v, "parent_tool_call_id");
        if call.is_some() && prior.is_some() && call != prior {
            self.paths.remove(child);
            self.models.remove(child);
            self.effort.remove(child);
        }
        let call = call.or_else(|| prior.filter(|p| p != &id));
        self.child(path, call.as_deref().unwrap_or(&id), child, subscribe);
        let child_agent_path = self.paths.get(child).cloned();
        if snapshot {
            if path.is_empty() && v["status"] == "ended" {
                self.tasks.insert(id.clone());
                self.done.insert(id);
            }
            return;
        }
        let description = text(v, "description");
        let background = v["detached"].as_bool();
        if self.tasks.insert(id.clone()) {
            let task_type = match key(v, "kind") {
                "subagent" => TaskType::Agent,
                "shell" => TaskType::Shell,
                _ => TaskType::Other,
            };
            ev.push(E::TaskStarted {
                subagent_type: None,
                task_id: id.clone(),
                task_type,
                native_type: text(v, "kind"),
                tool_call_id: call,
                description,
                background,
                child_session_id: None,
                child_agent_path,
                model: None,
                ambient: None,
            })
        } else if v["status"] == "running" {
            ev.push(E::TaskUpdated {
                task_id: id.clone(),
                status: Some(TaskStatus::Running),
                child_agent_path,
                description,
                background,
                error: None,
            })
        }
        if v["status"] == "ended" && self.done.insert(id.clone()) {
            ev.push(E::TaskEnded {
                task_id: id,
                status: task_status(key(v, "outcome")).unwrap_or(TaskEndStatus::Failed),
                summary: text(v, "result_summary"),
                output: None,
                output_file: None,
            })
        }
    }
    fn item(
        &mut self,
        path: &[String],
        turn: &str,
        item: &Value,
        start: bool,
        ev: &mut Vec<E>,
        subscribe: &mut Vec<String>,
    ) {
        let Some(id) = text(item, "item_id") else {
            return;
        };
        let kind = key(item, "type");
        // A compaction lives in a system turn, so only its own items pass in a live one.
        if self.history.contains(turn) || kind != "system" && self.system.contains(turn) {
            return;
        }
        match kind {
            "user_message" => {
                let input = key(item, "text");
                if (start && input.is_empty()) || !self.users.insert(id.clone()) {
                    return;
                }
                let ids: Vec<_> = list(&item["prompt_ids"])
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                if !turn.is_empty() {
                    let known = self.prompts.entry(turn.into()).or_default();
                    for pid in &ids {
                        if !known.contains(pid) {
                            known.push(pid.clone())
                        }
                    }
                }
                if path.is_empty() {
                    self.live.lock().echo(&ids)
                }
                ev.push(E::UserMessage {
                    input: input.into(),
                    input_id: ids.first().cloned(),
                    native_message_id: Some(id),
                    turn_id: (!turn.is_empty()).then(|| turn.into()),
                    evidence: InputEvidence::TurnItem,
                })
            }
            "assistant_message" | "reasoning" => {
                if kind == "reasoning" {
                    self.thinking.insert(id.clone());
                }
                let full = key(item, "text");
                let n = self.emitted.entry(id.clone()).or_default();
                if full.len() > *n {
                    let delta = full.get(*n..).unwrap_or(full).into();
                    *n = full.len();
                    if kind == "reasoning" {
                        ev.push(reasoning(Some(delta), Some(id)))
                    } else {
                        ev.push(E::TextDelta {
                            text: delta,
                            message_id: Some(id),
                            phase: None,
                        })
                    }
                } else if !start && kind == "reasoning" && *n == 0 {
                    ev.push(reasoning(Some(String::new()), Some(id)))
                }
            }
            "tool_call" => {
                for child in list(&item["agent_refs"]) {
                    self.child(path, &id, key(child, "agent_id"), subscribe)
                }
                let input = detail(&item["input"]);
                if self.tools.insert(id.clone()) {
                    ev.push(E::tool_start(
                        &id,
                        text(item, "name").unwrap_or_else(|| "unknown".into()),
                        input.clone(),
                    ));
                    if let Some(input) = input {
                        self.inputs.insert(id.clone(), input);
                    } else if let Some(delta) = first_string(item, &["input_text"]) {
                        ev.push(E::ToolCallInputDelta {
                            call_id: id.clone(),
                            delta,
                        })
                    }
                } else if !start
                    && !self.finished.contains(&id)
                    && let Some(input) = input
                    && self.inputs.get(&id) != Some(&input)
                {
                    self.inputs.insert(id.clone(), input.clone());
                    ev.push(E::ToolCallInput {
                        call_id: id.clone(),
                        input,
                    })
                }
                if start || !self.finished.insert(id.clone()) {
                    return;
                }
                let result = if item["error"].is_string() || item["outcome"] == "failed" {
                    Some(ToolResult::Failed)
                } else if item["outcome"] == "completed" {
                    Some(ToolResult::Ok)
                } else {
                    None
                };
                let content = tool_content(if item["output"].is_null() {
                    &item["error"]
                } else {
                    &item["output"]
                });
                let exit_code = item["fields"].get("exit_code").and_then(|v| {
                    if v.is_null() {
                        Some(None)
                    } else {
                        v.as_i64()?.try_into().ok().map(Some)
                    }
                });
                ev.push(E::ToolCallEnded {
                    call_id: id,
                    result,
                    content,
                    exit_code,
                    output: None,
                    file_changes: None,
                })
            }
            "system" if item["kind"] == "compaction" => {
                if self.compacted.contains(&id) {
                    return;
                }
                let at = item["created_at"].as_str().filter(|s| !s.is_empty());
                let live = self.start_reported(path, at);
                let older = !live && self.start_reported(path, None);
                if live && !start {
                    self.end_live_compaction(path)
                }
                let mut l = self.live.lock();
                let trigger = Some(first_string(item, &["trigger"]).unwrap_or_else(|| {
                    if path.is_empty() && l.compact && !older {
                        "manual"
                    } else {
                        "auto"
                    }
                    .into()
                }));
                if self.compactions.insert(id.clone()) && !live {
                    ev.push(E::CompactionStarted {
                        compaction_id: Some(id.clone()),
                        trigger: trigger.clone(),
                    })
                }
                if !start && self.compacted.insert(id.clone()) {
                    if !older && trigger.as_deref() == Some("manual") && path.is_empty() {
                        l.compacted()
                    }
                    let outcome = match key(item, "outcome") {
                        "interrupted" | "cancelled" | "canceled" => CompactionResult::Aborted,
                        "failed" => CompactionResult::Failed,
                        _ => CompactionResult::Completed,
                    };
                    ev.push(E::CompactionEnded {
                        compaction_id: Some(id),
                        trigger,
                        request_id: None,
                        outcome,
                        reason: text(&item["error"], "message"),
                        tokens_before: context_tokens(&item["tokens_before"]),
                        tokens_after: context_tokens(&item["tokens_after"]),
                    })
                }
            }
            _ => {}
        }
    }
    /// Kimi announces a compaction only through `compacting` in the agent's state.
    /// Its item, which has the id, comes at the end. The state is sent again when
    /// other fields change, so `compacting_started_at` tells one from the next.
    fn compacting_state(&mut self, path: &[String], v: &Value, ev: &mut Vec<E>) {
        if v["compacting"] != true {
            return;
        }
        // A failed item without a notice must not swallow the notice of the next compaction.
        self.compaction_failed.remove(path);
        let Some(at) = first_string(v, &["compacting_started_at"]) else {
            return;
        };
        if self
            .compaction_live
            .get(path)
            .is_some_and(|(seen, _)| *seen == at)
        {
            return;
        }
        self.compaction_live.insert(path.to_vec(), (at, false));
        let manual = path.is_empty() && self.live.lock().compact;
        ev.push(E::CompactionStarted {
            compaction_id: None,
            trigger: Some(if manual { "manual" } else { "auto" }.into()),
        })
    }
    /// Whether the agent's state already reported this compaction's start. An item
    /// older than that start is from a snapshot.
    fn start_reported(&self, path: &[String], item_at: Option<&str>) -> bool {
        self.compaction_live.get(path).is_some_and(|(at, ended)| {
            !ended
                && item_at.is_none_or(|item| {
                    match (
                        chrono::DateTime::parse_from_rfc3339(item),
                        chrono::DateTime::parse_from_rfc3339(at),
                    ) {
                        (Ok(item), Ok(at)) => item >= at,
                        _ => item >= at.as_str(),
                    }
                })
        })
    }
    fn end_live_compaction(&mut self, path: &[String]) {
        if let Some((_, ended)) = self.compaction_live.get_mut(path) {
            *ended = true
        }
    }
    /// Remembers a failed item until its notice. Only for live frames: an item in a
    /// `turns` snapshot has no notice to come. Any other live item starts afresh,
    /// except one that repeats what the projection already has.
    fn track_failed_compaction(&mut self, path: &[String], turn: &str, item: &Value, ended: bool) {
        let Some(id) = text(item, "item_id") else {
            return;
        };
        if !item["type"].is_string() {
            return;
        }
        let compaction = item["type"] == "system" && item["kind"] == "compaction";
        if self.history.contains(turn)
            || item["type"] != "system" && self.system.contains(turn)
            || compaction && self.compacted.contains(&id)
        {
            return;
        }
        if compaction && ended && item["outcome"] == "failed" {
            self.compaction_failed.insert(path.to_vec());
        } else {
            self.compaction_failed.remove(path);
        }
    }
    /// Kimi sends this notice for every compaction that did not finish. A failed
    /// one has its item first. A cancelled one has no item, so the notice is its
    /// only end.
    fn compaction_cancelled(&mut self, path: &[String], ev: &mut Vec<E>) {
        if self.compaction_failed.remove(path) {
            return;
        }
        let mut l = self.live.lock();
        let manual = path.is_empty() && l.compact;
        if manual {
            l.compacted()
        }
        drop(l);
        let trigger = Some(if manual { "manual" } else { "auto" }.to_owned());
        if !self.start_reported(path, None) {
            ev.push(E::CompactionStarted {
                compaction_id: None,
                trigger: trigger.clone(),
            })
        }
        self.end_live_compaction(path);
        ev.push(E::CompactionEnded {
            compaction_id: None,
            trigger,
            request_id: None,
            outcome: CompactionResult::Aborted,
            reason: None,
            tokens_before: None,
            tokens_after: None,
        })
    }
    pub fn fold(&mut self, v: Value) -> KapFrame {
        let ty = key(&v, "type");
        let agent = v["agent_id"].as_str().unwrap_or("main");
        let root = agent == "main";
        let path = if root {
            vec![]
        } else {
            self.paths
                .get(agent)
                .cloned()
                .unwrap_or_else(|| vec![agent.into()])
        };
        let turn = v["turn_id"]
            .as_str()
            .unwrap_or_else(|| key(&v["turn"], "turn_id"));
        let mut span = if !turn.is_empty() && !self.system.contains(turn) {
            Some(turn.into())
        } else {
            self.active.get(agent).cloned()
        };
        let mut ev = vec![];
        let mut subscribe = vec![];
        let mut interaction = None;
        match ty {
            "agent" => {
                if let Some(model) = first_string(&v, &["model"])
                    && self.models.get(agent) != Some(&model)
                {
                    self.models.insert(agent.into(), model.clone());
                    ev.push(E::Model { model })
                }
                if let Some(effort) = first_string(&v, &["thinking"])
                    && self.effort.get(agent) != Some(&effort)
                {
                    self.effort.insert(agent.into(), effort.clone());
                    ev.push(E::Effort {
                        effort: Some(effort),
                    })
                } else if v.get("thinking") == Some(&Value::Null)
                    && self.effort.remove(agent).is_some()
                {
                    ev.push(E::Effort { effort: None })
                }
                self.compacting_state(&path, &v, &mut ev)
            }
            "context" => {
                if let Some(n) = v["context_tokens"].as_i64() {
                    let context_window = v["max_context_tokens"].as_i64();
                    let percent = context_window
                        .filter(|w| *w > 0)
                        .map(|w| (n as f64 * 100. / w as f64).min(100.));
                    ev.push(E::Usage {
                        usage: UsageReport {
                            context: Some(ContextUsage {
                                tokens: Some(n),
                                context_window,
                                percent,
                            }),
                            ..Default::default()
                        },
                    })
                }
            }
            "task" => self.task(&path, &v, false, &mut ev, &mut subscribe),
            "task.list" => {
                for task in list(&v["tasks"]) {
                    self.task(&path, task, true, &mut ev, &mut subscribe)
                }
            }
            "interaction" => {
                if let Some(id) = text(&v, "interaction_id").filter(|id| !id.trim().is_empty()) {
                    if v["status"] == "pending" && !self.seen.contains(&id) {
                        // A new interaction kind must never inherit the automatic
                        // approval. Leave it as a native frame, without consuming
                        // the ID of a later request OAR does know.
                        if let kind @ ("approval" | "question") = key(&v, "kind") {
                            self.seen.insert(id.clone());
                            self.live.lock().pending.insert(id.clone());
                            interaction = Some((id, kind.to_owned()))
                        }
                    } else if v["status"] == "ended"
                        && self.live.lock().pending.remove(&id)
                        && matches!(key(&v, "outcome"), "cancelled" | "canceled")
                    {
                        ev.push(E::AppRequestCancelled { request_id: id })
                    }
                }
            }
            "turns" => {
                let first = self.snapshots.insert(agent.into());
                for t in list(&v["turns"]) {
                    let turn = key(t, "turn_id");
                    if root && first && t["status"] == "ended" && !self.started.contains(turn) {
                        self.history.insert(turn.into());
                        if t["kind"] == "system" {
                            self.system.insert(turn.into());
                        }
                    }
                    if self.history.contains(turn) {
                        continue;
                    }
                    span = self.turn(agent, t, true, &mut ev).or(span);
                    for item in list(&t["items"]) {
                        self.item(
                            &path,
                            turn,
                            item,
                            item["status"] == "running",
                            &mut ev,
                            &mut subscribe,
                        )
                    }
                    if t["status"] == "ended" {
                        span = self.turn(agent, t, false, &mut ev).or(span)
                    }
                }
            }
            "turn.started" | "turn.ended" => {
                let start = ty == "turn.started";
                let changed = self.turn(agent, &v["turn"], start, &mut ev);
                if start && changed.is_some() {
                    self.compaction_failed.remove(&path);
                }
                span = changed.or(span)
            }
            "turn.updated" => self.update(agent, turn, &v, &mut ev),
            "notice" if v["code"] == "compaction.cancelled" => {
                self.compaction_cancelled(&path, &mut ev)
            }
            "item.started" | "item.ended" => {
                self.track_failed_compaction(&path, turn, &v["item"], ty == "item.ended");
                self.item(
                    &path,
                    turn,
                    &v["item"],
                    ty == "item.started",
                    &mut ev,
                    &mut subscribe,
                )
            }
            "item.updated" if !self.history.contains(turn) => {
                if let Some(id) = text(&v, "item_id") {
                    let set = &v["set"];
                    for child in list(&set["agent_refs"]) {
                        self.child(&path, &id, key(child, "agent_id"), &mut subscribe)
                    }
                    if let Some(input) = detail(&set["input"]) {
                        self.inputs.insert(id.clone(), input.clone());
                        ev.push(E::ToolCallInput {
                            call_id: id.clone(),
                            input,
                        })
                    }
                    if let Some(output) = text(set, "output") {
                        ev.push(E::ToolCallProgress {
                            call_id: id,
                            output: Some(output),
                            output_delta: None,
                        })
                    }
                }
            }
            "item.delta" if !self.history.contains(turn) => {
                if let (Some(id), Some(delta)) = (text(&v, "item_id"), first_string(&v, &["delta"]))
                {
                    match key(&v, "field") {
                        "text" => {
                            *self.emitted.entry(id.clone()).or_default() += delta.len();
                            if self.thinking.contains(&id) {
                                ev.push(reasoning(Some(delta), Some(id)))
                            } else {
                                ev.push(E::TextDelta {
                                    text: delta,
                                    message_id: Some(id),
                                    phase: None,
                                })
                            }
                        }
                        "input_text" => ev.push(E::ToolCallInputDelta { call_id: id, delta }),
                        "output" => ev.push(E::ToolCallProgress {
                            call_id: id,
                            output: None,
                            output_delta: Some(delta),
                        }),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        let at = RecordAt {
            agent_path: path,
            span_id: span,
            ..Default::default()
        };
        KapFrame {
            at,
            body: FrameBody::new(ty.to_owned(), v, ev),
            subscribe,
            interaction,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    /// A cancelled compaction has only its notice. A failed one before it whose
    /// own notice never came must not swallow that.
    #[test]
    fn a_cancelled_compaction_ends_after_an_unannounced_failure() {
        let item = |id: &str, outcome: &str| json!({"type":"system","kind":"compaction","item_id":id,"status":"ended","outcome":outcome,"trigger":"auto"});
        let live = |id, outcome| json!({"type":"item.ended","agent_id":"a","turn_id":"t","item":item(id, outcome)});
        let snapshot = json!({"type":"turns","agent_id":"a","turns":[{"turn_id":"t","kind":"agent","status":"ended","outcome":"completed","items":[item("c","failed")]}]});
        let start = json!({"type":"agent","agent_id":"a","compacting":true});
        for earlier in [
            vec![],
            vec![snapshot],
            vec![live("c", "failed"), start],
            vec![live("c", "failed"), live("d", "completed")],
        ] {
            let mut p = KapProjection::default();
            for frame in earlier {
                p.fold(frame);
            }
            let notice = json!({"type":"notice","agent_id":"a","code":"compaction.cancelled"});
            assert!(matches!(
                &p.fold(notice).body.events[..],
                [
                    E::CompactionStarted { .. },
                    E::CompactionEnded {
                        outcome: CompactionResult::Aborted,
                        ..
                    }
                ]
            ));
        }
    }
    fn compactions(frames: impl IntoIterator<Item = Value>) -> Vec<Value> {
        let mut p = KapProjection::default();
        frames
            .into_iter()
            .map(|frame| {
                let mut events = p.fold(frame).body.events;
                events.retain(|e| {
                    matches!(e, E::CompactionStarted { .. } | E::CompactionEnded { .. })
                });
                json!(events)
            })
            .collect()
    }
    fn state(compacting: bool, at: Option<&str>) -> Value {
        json!({"type":"agent","agent_id":"a","compacting":compacting,"compacting_started_at":at})
    }
    fn ended(id: &str, at: &str) -> Value {
        json!({"type":"system","kind":"compaction","item_id":id,"status":"ended","outcome":"completed","trigger":"auto","created_at":at})
    }
    fn live_end(id: &str, at: &str) -> Value {
        json!({"type":"item.ended","agent_id":"a","turn_id":"t","item":ended(id, at)})
    }
    const START: &str = "2026-12-28T04:21:17.577Z";
    const END: &str = "2026-12-28T04:21:47.703Z";
    #[test]
    fn a_compaction_starts_when_the_agents_state_says_so() {
        let start = json!({"kind":"compaction_started","trigger":"auto"});
        let end = json!({"kind":"compaction_ended","compactionId":"c","outcome":"completed","trigger":"auto"});
        let next = state(true, Some("2026-12-28T04:25:00.000Z"));
        assert_eq!(
            compactions([
                state(true, Some(START)),
                state(true, Some(START)),
                live_end("c", END),
                state(false, None),
                next
            ]),
            [
                json!([start]),
                json!([]),
                json!([end]),
                json!([]),
                json!([start])
            ]
        );
        // Too short for the agent's state to say it: the item still gives a start.
        let short = json!({"kind":"compaction_started","compactionId":"c","trigger":"auto"});
        assert_eq!(compactions([live_end("c", END)]), [json!([short, end])]);
        // An older compaction in a snapshot does not take the running one's start.
        let old = json!({"type":"turns","agent_id":"a","turns":[{"turn_id":"t","kind":"agent","status":"ended","outcome":"completed","items":[ended("old", "2026-12-28T04:00:00.000Z")]}]});
        let events = compactions([state(true, Some(START)), old, live_end("c", END)]);
        assert_eq!(events[1][0]["compactionId"], "old");
        assert_eq!(events[2], json!([end]));
    }
    fn root(id: &str, outcome: &str) -> Value {
        json!({"type":"item.ended","agent_id":"main","turn_id":"t","item":{"type":"system","kind":"compaction","item_id":id,"status":"ended","outcome":outcome,"trigger":"manual"}})
    }
    fn events(p: &mut KapProjection, frame: Value) -> Value {
        json!(p.fold(frame).body.events)
    }
    fn cancelled(p: &mut KapProjection) -> Value {
        events(
            p,
            json!({"type":"notice","agent_id":"main","code":"compaction.cancelled"}),
        )
    }
    #[test]
    fn only_the_root_compaction_that_is_running_is_manual() {
        let mut p = KapProjection::default();
        p.fold(json!({"type":"turns","agent_id":"main","turns":[]}));
        p.live.lock().compact = true;
        let child = json!({"type":"system","kind":"compaction","item_id":"c","status":"ended","outcome":"completed","trigger":""});
        let got = events(
            &mut p,
            json!({"type":"item.ended","agent_id":"a","turn_id":"t","item":child}),
        );
        assert_eq!(got[1]["trigger"], "auto");
        p.fold(json!({"type":"agent","agent_id":"main","compacting":true,"compacting_started_at":START}));
        let old = json!({"type":"system","kind":"compaction","item_id":"old","status":"ended","outcome":"completed","created_at":"2026-12-28T04:00:00.000Z"});
        let got = events(
            &mut p,
            json!({"type":"turns","agent_id":"main","turns":[{"turn_id":"s","kind":"system","status":"ended","items":[old]}]}),
        );
        assert_eq!(got[1]["trigger"], "auto");
        assert!(
            p.live.lock().compact,
            "the running compaction has not ended"
        );
    }
    #[test]
    fn a_failed_compaction_waits_for_its_notice_only_until_something_else_happens() {
        let message = json!({"type":"item.ended","agent_id":"main","turn_id":"u","item":{"type":"assistant_message","item_id":"m","status":"ended","text":"ok"}});
        let turn = json!({"type":"turn.started","agent_id":"main","turn":{"turn_id":"u","kind":"agent","status":"running"}});
        for next in [message, turn] {
            let mut p = KapProjection::default();
            p.fold(root("c", "failed"));
            p.fold(next);
            assert_eq!(cancelled(&mut p)[1]["outcome"], "aborted");
        }
        // The same item again has no second notice to come.
        let mut p = KapProjection::default();
        p.fold(root("c", "failed"));
        assert_eq!(cancelled(&mut p), json!([]));
        assert_eq!(events(&mut p, root("c", "failed")), json!([]));
        assert_eq!(cancelled(&mut p)[1]["outcome"], "aborted");
    }
    #[test]
    fn a_compaction_from_before_the_session_opened_is_not_reported() {
        let mut p = KapProjection::default();
        let mut old = root("c", "failed");
        old["turn_id"] = json!("s");
        p.fold(json!({"type":"turns","agent_id":"main","turns":[{"turn_id":"s","kind":"system","status":"ended","items":[old["item"]]}]}));
        assert_eq!(events(&mut p, old), json!([]));
        assert_eq!(cancelled(&mut p)[1]["outcome"], "aborted");
    }
    #[test]
    fn a_cancelled_compaction_item_is_an_abort() {
        for outcome in ["cancelled", "canceled", "interrupted"] {
            let got = events(&mut KapProjection::default(), root("c", outcome));
            assert_eq!(got[1]["outcome"], "aborted", "{outcome}");
        }
    }
    #[test]
    fn replayed_and_older_items_do_not_close_a_running_compaction() {
        // A replayed already-ended compaction without created_at must not close a newer live one.
        let mut p = KapProjection::default();
        p.fold(root("old", "completed"));
        assert_eq!(
            events(
                &mut p,
                json!({"type":"agent","agent_id":"main","compacting":true,"compacting_started_at":START}),
            ),
            json!([{"kind":"compaction_started","trigger":"auto"}])
        );
        assert_eq!(events(&mut p, root("old", "completed")), json!([]));
        assert_eq!(
            events(
                &mut p,
                json!({"type":"item.ended","agent_id":"main","turn_id":"t2","item":ended("new", END)}),
            ),
            json!([{"kind":"compaction_ended","compactionId":"new","outcome":"completed","trigger":"auto"}])
        );
        // An older snapshot item with explicit manual trigger and differing RFC3339 precision
        // must compare chronologically and must not clear the running manual compaction.
        let mut p = KapProjection::default();
        p.fold(json!({"type":"turns","agent_id":"main","turns":[]}));
        p.live.lock().compact = true;
        p.fold(json!({"type":"agent","agent_id":"main","compacting":true,"compacting_started_at":START}));
        let old = json!({"type":"system","kind":"compaction","item_id":"old-manual","status":"ended","outcome":"completed","trigger":"manual","created_at":"2026-12-28T04:21:17Z"});
        let got = events(
            &mut p,
            json!({"type":"turns","agent_id":"main","turns":[{"turn_id":"s","kind":"system","status":"ended","items":[old]}]}),
        );
        assert_eq!(got.as_array().unwrap().len(), 2);
        assert!(p.live.lock().compact);
        // A malformed failed compaction item without item_id must not swallow a later cancellation.
        let mut p = KapProjection::default();
        let bad = json!({"type":"item.ended","agent_id":"main","turn_id":"t","item":{"type":"system","kind":"compaction","status":"ended","outcome":"failed"}});
        assert_eq!(events(&mut p, bad), json!([]));
        assert_eq!(cancelled(&mut p)[1]["outcome"], "aborted");
    }
}
