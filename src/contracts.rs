//! The wire contract. Records are the source of truth for all session queries.
//! Derived from Botiverse OAR 0.155.4 under the Apache-2.0 license.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ops::{Add, Deref, Sub},
    path::PathBuf,
    sync::Arc,
};

macro_rules! kinds {
    ($(pub enum $name:ident { $($case:ident),+ $(,)? })+) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all="snake_case")]
        pub enum $name { $($case),+ }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$case => {
                    static S: std::sync::OnceLock<String> = std::sync::OnceLock::new();
                    S.get_or_init(||serde_json::to_value(self).unwrap().as_str().unwrap().to_owned())
                }),+ }
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{f.write_str(self.as_str())}
        }
    )+}
}
kinds! {
    pub enum FailureClass {Auth,Quota,RateLimited,Billing,ModelUnavailable,InputTooLarge,ModelRefused,InvalidRequest,Overloaded,Provider,RuntimeExited,LimitReached,OutputSchema,Unknown}
    pub enum KnownInstallFailureReason { DownloadFailed, NonScriptResponse, ChecksumMismatch, TimedOut, InstallerFailed, NotFoundAfterInstall, UnusableAfterInstall }
    pub enum InstallProgressPhase { Started, Progress, Completed, Failed }
    pub enum InstallProgressUnit { Bytes, Packages, Percent }
    pub enum RuntimeFailureCode { ProjectPackagesBlocked, RuntimeOutdated, RuntimeConfigInvalid }
    pub enum ResumeCwdReason { NotListed, OtherCwd, CwdUnreported, ListingUnavailable }
    pub enum CredentialProblem { Missing, Rejected }
    pub enum RejectionCode { Aborted,Busy,NoActiveTurn,NotQueued,Unsupported,RuntimeExited,SessionReleased,Disposed,RuntimeRefused,SessionNotFound,Error }
    pub enum ControlAction {Prompt,Steer,Queue,Withdraw,StopTask,Abort,Dispose,Compact,Configure,GoalSet,GoalRead,GoalClear}
    pub enum PlacementRequest {Auto,Shared,Isolated}
    pub enum SessionPlacement {Shared,Isolated,InProcess}
    pub enum AttributionTier { None,Opaque,Attributed,Nested }
    pub enum TaskType {Shell,Agent,Tool,Workflow,Other}
    pub enum TaskStatus {Pending,Running,Paused,Completed,Failed,Stopped}
    pub enum TaskEndStatus {Completed,Failed,Stopped}
    pub enum McpStartupStatus { Pending,Ready,Failed,Cancelled }
    pub enum InputEvidence {Acknowledged,TurnItem,Conversation}
    pub enum InputDrop {TurnInterrupted,RuntimeRefused}
    pub enum OriginKind {User,Notification,Automation}
    pub enum ReleaseReason {AbortFallback,Dispose}
    pub enum CompactionResult {Completed,Aborted,Failed}
    pub enum ChangeKind {Added,Modified,Deleted,Unknown}
    pub enum ToolResult {Ok,Failed}
    pub enum LinkKind {ToolCall}
    pub enum DeliverWhen {Now,AfterTurn,WhenIdle,Interrupt}
    pub enum QueueOwner {Adapter}
    pub enum InputAdmission {Native}
    pub enum SettledBy {NativeResponse}
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RequestDirection {
    ToRuntime,
    ToApp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum TurnOutcome {
    Completed {
        #[serde(default, deserialize_with = "present")]
        #[serde(skip_serializing_if = "Option::is_none")]
        structured_output: Option<Value>,
    },
    Aborted,
    Failed {
        failure: FailureClass,
        reason: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<u16>,
        #[serde(skip_serializing_if = "Option::is_none")]
        credential: Option<CredentialProblem>,
        #[serde(skip_serializing_if = "Option::is_none")]
        resets_at: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        rate_limit_type: Option<String>,
    },
}
pub(crate) fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}
impl TurnOutcome {
    pub fn completed() -> Self {
        Self::Completed {
            structured_output: None,
        }
    }
    pub fn failed(failure: FailureClass, reason: impl Into<String>) -> Self {
        Self::Failed {
            failure,
            reason: reason.into(),
            status: None,
            credential: None,
            resets_at: None,
            rate_limit_type: None,
        }
    }
    pub fn is_completed(&self) -> bool {
        matches!(self, Self::Completed { .. })
    }
}

#[derive(Debug, Clone, Default, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub tokens: Option<i64>,
    pub context_window: Option<i64>,
    #[serde(serialize_with = "optional_number")]
    pub percent: Option<f64>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenTotals {
    pub input: i64,
    pub output: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<i64>,
}
impl Add for TokenTotals {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        fn plus(a: Option<i64>, b: Option<i64>) -> Option<i64> {
            a.or(b)
                .map(|_| a.unwrap_or_default().saturating_add(b.unwrap_or_default()))
        }
        Self {
            input: self.input.saturating_add(rhs.input),
            output: self.output.saturating_add(rhs.output),
            reasoning: plus(self.reasoning, rhs.reasoning),
            cache_read: plus(self.cache_read, rhs.cache_read),
            cache_write: plus(self.cache_write, rhs.cache_write),
        }
    }
}
impl Sub for TokenTotals {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        fn diff(a: Option<i64>, b: Option<i64>) -> Option<i64> {
            a.map(|v| v.saturating_sub(b.unwrap_or_default()))
        }
        Self {
            input: self.input.saturating_sub(rhs.input),
            output: self.output.saturating_sub(rhs.output),
            reasoning: diff(self.reasoning, rhs.reasoning),
            cache_read: diff(self.cache_read, rhs.cache_read),
            cache_write: diff(self.cache_write, rhs.cache_write),
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheWriteByTtl {
    #[serde(rename = "5m")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub five_minutes: Option<i64>,
    #[serde(rename = "1h")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub one_hour: Option<i64>,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<TokenTotals>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<TokenTotals>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write_by_ttl: Option<CacheWriteByTtl>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReasoningContent {
    Text { text: String },
    Redacted,
    Empty,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ToolOutputPart {
    Text { text: String },
    Image { media_type: String, data: String },
    Other { value: Value },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    pub path: String,
    pub kind: ChangeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub move_to: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalSnapshot {
    pub objective: String,
    pub status: String,
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<Option<i64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_used: Option<i64>,
    #[serde(serialize_with = "optional_number")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_used_seconds: Option<f64>,
    #[serde(serialize_with = "optional_number")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<f64>,
    #[serde(serialize_with = "optional_number")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<f64>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalSetOptions {
    pub objective: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_budget: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum EventBody {
    McpServerStartup {
        server: String,
        status: McpStartupStatus,
    },
    GoalChanged {
        goal: Option<GoalSnapshot>,
    },
    UserMessage {
        input: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        input_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        native_message_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        turn_id: Option<String>,
        evidence: InputEvidence,
    },
    SessionLinked {
        parent: String,
        child: String,
        via: LinkKind,
    },
    TurnActive {
        #[serde(skip_serializing_if = "Option::is_none")]
        input_id: Option<String>,
    },
    InputQueued {
        input_id: String,
    },
    InputDropped {
        reason: InputDrop,
        #[serde(skip_serializing_if = "Option::is_none")]
        input_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        failure: Option<FailureClass>,
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    InputHandled {
        request_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        input_id: Option<String>,
    },
    TextDelta {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
    },
    Reasoning {
        content: ReasoningContent,
        #[serde(skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },
    ToolCallStarted {
        call_id: String,
        tool: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        server: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tool_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        input: Option<String>,
    },
    ToolCallInput {
        call_id: String,
        input: String,
    },
    ToolCallInputDelta {
        call_id: String,
        delta: String,
    },
    ToolCallProgress {
        call_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output_delta: Option<String>,
    },
    ToolCallEnded {
        call_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        content: Option<Vec<ToolOutputPart>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<ToolResult>,
        #[serde(default, deserialize_with = "present")]
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<Option<i32>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        file_changes: Option<Vec<FileChange>>,
        /// Pre-0.14 records. Converted by the flat event reader.
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
    TurnEnded {
        outcome: TurnOutcome,
        #[serde(skip_serializing_if = "Option::is_none")]
        input_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        input_ids: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        fork_anchor: Option<String>,
    },
    CompactionStarted {
        #[serde(skip_serializing_if = "Option::is_none")]
        compaction_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        trigger: Option<String>,
    },
    CompactionEnded {
        #[serde(skip_serializing_if = "Option::is_none")]
        compaction_id: Option<String>,
        outcome: CompactionResult,
        #[serde(skip_serializing_if = "Option::is_none")]
        trigger: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
        /// The runtime's own measure or estimate of the whole context around the
        /// compaction. Absent where it gives none or counts only the kept messages.
        #[serde(skip_serializing_if = "Option::is_none")]
        tokens_before: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tokens_after: Option<u64>,
    },
    Retry {
        attempt: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        max_attempts: Option<u64>,
        #[serde(serialize_with = "optional_number")]
        #[serde(skip_serializing_if = "Option::is_none")]
        delay_ms: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Usage {
        usage: UsageReport,
    },
    Model {
        model: String,
    },
    Effort {
        effort: Option<String>,
    },
    ServiceTier {
        service_tier: String,
    },
    /// The effective tool names the runtime reports for the agent that produced
    /// this frame, in its own spelling and order.
    Tools {
        tools: Vec<String>,
    },
    TaskStarted {
        task_id: String,
        task_type: TaskType,
        #[serde(skip_serializing_if = "Option::is_none")]
        native_type: Option<String>,
        /// The kind of subagent the runtime reported, such as `Explore`.
        #[serde(skip_serializing_if = "Option::is_none")]
        subagent_type: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tool_call_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        child_session_id: Option<String>,
        /// The `agent_path` of this task's child frames in the same session, when known.
        /// A Claude `SendMessage` wake keeps it, although `tool_call_id` changes.
        #[serde(skip_serializing_if = "Option::is_none")]
        child_agent_path: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        background: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        ambient: Option<bool>,
    },
    TaskUpdated {
        task_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<TaskStatus>,
        /// Learned after a start that could not say it.
        #[serde(skip_serializing_if = "Option::is_none")]
        child_agent_path: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        background: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    TaskEnded {
        task_id: String,
        status: TaskEndStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output_file: Option<String>,
    },
    AppRequestCancelled {
        request_id: String,
    },
    TurnStarted {
        request_id: String,
        input: String,
    },
    InputWithdrawn {
        request_id: String,
        input_id: String,
    },
    ControlRejected {
        request_id: String,
        action: ControlAction,
        code: RejectionCode,
        reason: String,
    },
    AppRequest {
        request_id: String,
        #[serde(rename = "type")]
        ty: String,
    },
    AppAnswered {
        request_id: String,
    },
    Released {
        reason: ReleaseReason,
        native_turn_may_continue: bool,
        work_started_after_cleanup_may_continue: bool,
    },
    Exited {
        code: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}
impl EventBody {
    pub fn text(text: impl Into<String>) -> Self {
        Self::TextDelta {
            text: text.into(),
            message_id: None,
            phase: None,
        }
    }
    pub fn end(outcome: TurnOutcome) -> Self {
        Self::TurnEnded {
            outcome,
            input_id: None,
            input_ids: None,
            fork_anchor: None,
        }
    }
    pub fn link(parent: impl Into<String>, child: impl Into<String>) -> Self {
        Self::SessionLinked {
            parent: parent.into(),
            child: child.into(),
            via: LinkKind::ToolCall,
        }
    }
    pub fn tool_start(
        id: impl Into<String>,
        tool: impl Into<String>,
        input: Option<String>,
    ) -> Self {
        Self::ToolCallStarted {
            call_id: id.into(),
            tool: tool.into(),
            server: None,
            tool_name: None,
            input,
        }
    }
    pub fn tool_end(
        id: impl Into<String>,
        content: Option<Vec<ToolOutputPart>>,
        result: Option<ToolResult>,
    ) -> Self {
        Self::ToolCallEnded {
            call_id: id.into(),
            content,
            result,
            exit_code: None,
            file_changes: None,
            output: None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputImage {
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
}
impl InputImage {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            media_type: None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputOrigin {
    pub kind: OriginKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Input {
    pub input: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<InputImage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<InputOrigin>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carries: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admission: Option<InputAdmission>,
}
impl Input {
    pub fn new(input: impl Into<String>) -> Self {
        Self {
            input: input.into(),
            ..Self::default()
        }
    }
    pub fn id(mut self, id: impl Into<String>) -> Self {
        self.input_id = Some(id.into());
        self
    }
    pub fn image(mut self, path: impl Into<PathBuf>) -> Self {
        self.images.push(InputImage::new(path));
        self
    }
    pub fn is_empty(&self) -> bool {
        self.input.is_empty() && self.images.is_empty()
    }
}
impl From<&str> for Input {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}
impl From<String> for Input {
    fn from(s: String) -> Self {
        Self::new(s)
    }
}
/// Changes to apply together between turns. Omitted fields keep their current values.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionConfiguration {
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// None keeps the current effort. Some(None) requests an explicit reset.
    #[serde(default, deserialize_with = "present")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<Option<String>>,
}
impl SessionConfiguration {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }
    pub fn effort(mut self, effort: impl Into<String>) -> Self {
        self.effort = Some(Some(effort.into()));
        self
    }
    pub fn clear_effort(mut self) -> Self {
        self.effort = Some(None);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum RequestBody {
    Open {
        placement: PlacementRequest,
    },
    GoalSet {
        options: GoalSetOptions,
    },
    GoalRead,
    GoalClear,
    Compact {
        #[serde(skip_serializing_if = "Option::is_none")]
        settled_by: Option<SettledBy>,
    },
    Configure {
        configuration: SessionConfiguration,
    },
    Prompt(Input),
    Steer(Input),
    Queue(Input),
    Withdraw {
        input_id: String,
    },
    StopTask {
        task_id: String,
    },
    Abort,
    Dispose,
    Native {
        #[serde(rename = "type")]
        ty: String,
        native: Value,
    },
}
impl RequestBody {
    pub fn action(&self) -> Option<ControlAction> {
        use ControlAction as A;
        Some(match self {
            Self::Open { .. } | Self::Native { .. } => return None,
            Self::Prompt(_) => A::Prompt,
            Self::Steer(_) => A::Steer,
            Self::Queue(_) => A::Queue,
            Self::Withdraw { .. } => A::Withdraw,
            Self::StopTask { .. } => A::StopTask,
            Self::Abort => A::Abort,
            Self::Dispose => A::Dispose,
            Self::Compact { .. } => A::Compact,
            Self::Configure { .. } => A::Configure,
            Self::GoalSet { .. } => A::GoalSet,
            Self::GoalRead => A::GoalRead,
            Self::GoalClear => A::GoalClear,
        })
    }
    pub fn input(&self) -> Option<&Input> {
        match self {
            Self::Prompt(i) | Self::Steer(i) | Self::Queue(i) => Some(i),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionCleanup {
    Completed {
        #[serde(skip_serializing_if = "Option::is_none")]
        signalled: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        foreign: Option<u32>,
    },
    Failed {
        reason: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        signalled: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        foreign: Option<u32>,
    },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ResponseBody {
    Opened {
        placement: SessionPlacement,
    },
    Cleanup {
        result: SessionCleanup,
    },
    Released {
        reason: ReleaseReason,
        native_turn_may_continue: bool,
        work_started_after_cleanup_may_continue: bool,
    },
    Accepted {
        #[serde(default, deserialize_with = "present")]
        #[serde(skip_serializing_if = "Option::is_none")]
        native: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        queued: Option<QueueOwner>,
    },
    Rejected {
        code: RejectionCode,
        reason: String,
        #[serde(default, deserialize_with = "present")]
        #[serde(skip_serializing_if = "Option::is_none")]
        native: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        failure: Option<FailureClass>,
    },
    Answered {
        native: Value,
    },
    Exited {
        code: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}
impl ResponseBody {
    pub fn accepted() -> Self {
        Self::Accepted {
            native: None,
            queued: None,
        }
    }
    pub fn rejected(code: RejectionCode, reason: impl Into<String>) -> Self {
        Self::Rejected {
            code,
            reason: reason.into(),
            native: None,
            failure: None,
        }
    }
    pub fn queued() -> Self {
        Self::Accepted {
            native: None,
            queued: Some(QueueOwner::Adapter),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_to: Option<String>,
    #[serde(rename = "type")]
    pub ty: String,
    pub native: Value,
    pub events: Vec<EventBody>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub elided: bool,
}
impl FrameBody {
    pub fn new(ty: impl Into<String>, native: Value, events: Vec<EventBody>) -> Self {
        Self {
            ty: ty.into(),
            native,
            events,
            response_to: None,
            elided: false,
        }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordEnvelope {
    pub session_id: String,
    pub agent_path: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_id: Option<String>,
    pub seq: i64,
    pub received_at: i64,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Record {
    Frame {
        body: FrameBody,
    },
    Request {
        id: String,
        direction: RequestDirection,
        body: RequestBody,
    },
    Response {
        request_id: String,
        body: ResponseBody,
    },
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawEvent {
    #[serde(flatten)]
    pub envelope: RecordEnvelope,
    #[serde(flatten)]
    pub record: Record,
}
impl Deref for RawEvent {
    type Target = RecordEnvelope;
    fn deref(&self) -> &RecordEnvelope {
        &self.envelope
    }
}
impl RawEvent {
    pub fn events(&self) -> &[EventBody] {
        match &self.record {
            Record::Frame { body } => &body.events,
            _ => &[],
        }
    }
    pub fn is_root(&self, session_id: &str) -> bool {
        self.session_id == session_id && self.agent_path.is_empty()
    }
    pub fn request_id(&self) -> Option<&str> {
        match &self.record {
            Record::Request { id, .. } => Some(id),
            Record::Response { request_id, .. } => Some(request_id),
            _ => None,
        }
    }
    pub fn request(&self) -> Option<&RequestBody> {
        match &self.record {
            Record::Request { body, .. } => Some(body),
            _ => None,
        }
    }
    pub fn response(&self) -> Option<&ResponseBody> {
        match &self.record {
            Record::Response { body, .. } => Some(body),
            _ => None,
        }
    }
    pub fn cursor(&self) -> Cursor {
        Cursor {
            session_id: self.session_id.clone(),
            after_seq: self.seq,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    #[serde(flatten)]
    pub envelope: RecordEnvelope,
    #[serde(flatten)]
    pub body: EventBody,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub elided: bool,
}
impl Deref for Event {
    type Target = RecordEnvelope;
    fn deref(&self) -> &RecordEnvelope {
        &self.envelope
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cursor {
    pub session_id: String,
    pub after_seq: i64,
}
impl Cursor {
    pub fn start(id: impl Into<String>) -> Self {
        Self {
            session_id: id.into(),
            after_seq: -1,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryResult<T> {
    pub value: T,
    pub seq: i64,
}
pub type RecordRef = Arc<RawEvent>;
pub type Environment = BTreeMap<String, Option<String>>;
impl AsRef<RawEvent> for RawEvent {
    fn as_ref(&self) -> &RawEvent {
        self
    }
}
// JSON.stringify emits integral JS numbers without a fractional part.
pub(crate) fn optional_number<S: serde::Serializer>(
    value: &Option<f64>,
    s: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(v) if v.fract() == 0.0 && v.abs() <= 9_007_199_254_740_991.0 => {
            s.serialize_i64(*v as i64)
        }
        Some(v) => s.serialize_f64(*v),
        None => s.serialize_none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nullable_fields_survive_when_optional_fields_are_omitted() {
        for (event, expected) in [
            (
                EventBody::text("hi"),
                json!({"kind":"text_delta","text":"hi"}),
            ),
            (
                EventBody::GoalChanged { goal: None },
                json!({"kind":"goal_changed","goal":null}),
            ),
            (
                EventBody::Effort { effort: None },
                json!({"kind":"effort","effort":null}),
            ),
            (
                EventBody::Exited {
                    code: None,
                    reason: None,
                },
                json!({"kind":"exited","code":null}),
            ),
        ] {
            assert_eq!(serde_json::to_value(&event).unwrap(), expected);
            assert_eq!(
                serde_json::from_value::<EventBody>(expected).unwrap(),
                event
            );
        }
        let response = ResponseBody::Exited {
            code: None,
            reason: None,
        };
        assert_eq!(
            serde_json::to_value(response).unwrap(),
            json!({"kind":"exited","code":null})
        );
    }

    #[test]
    fn missing_and_explicitly_cleared_session_fields_are_distinct() {
        for value in [json!({}), json!({"effort":null}), json!({"effort":"high"})] {
            let config: SessionConfiguration = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(config).unwrap(), value);
        }
    }
}
