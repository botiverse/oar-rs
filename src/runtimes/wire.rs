//! One reader per native subprocess. Responses are routed before waking
//! callers, so notifications in the same OS read keep their wire positions.
#[cfg(feature = "sdk")]
use super::{
    host_requests::{ApprovalReply, Approvals, Route},
    questions::Question,
};
use super::{identifier, text};
use crate::{
    process::{DiagnosticTail, Launch, Message, Process},
    *,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{oneshot, watch};
use tokio::time::timeout;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Rpc,
    Codex,
    Pi,
    Stream,
    Droid,
    Bottega,
    Dsh,
}
#[derive(Debug, Clone)]
pub struct Packet {
    pub method: String,
    pub native: Value,
    #[cfg(feature = "sdk")]
    pub cancelled_request: Option<String>,
    pub response_to: Option<String>,
    pub error: bool,
    #[cfg(feature = "sdk")]
    pub at: RecordAt,
}
impl Packet {
    pub fn new(method: impl Into<String>, native: Value) -> Self {
        Self {
            method: method.into(),
            native,
            #[cfg(feature = "sdk")]
            cancelled_request: None,
            response_to: None,
            error: false,
            #[cfg(feature = "sdk")]
            at: RecordAt {
                received_at: Some(now_ms()),
                ..Default::default()
            },
        }
    }
}
#[cfg(feature = "sdk")]
pub trait Projector: Send + 'static {
    fn project(&mut self, packet: &mut Packet) -> Vec<EventBody>;
    fn after(&mut self, _k: &SessionKernel, _packet: &Packet) {}
    fn on_exit(&mut self, _kernel: &SessionKernel) {}
    fn on_request(&mut self, _at: &RecordAt) {}
}
pub type Callback = Arc<dyn Fn(&str, &Value) -> Option<Value> + Send + Sync>;
#[cfg(feature = "sdk")]
pub type AsyncCallback = Arc<
    dyn Fn(String, Value) -> futures_util::future::BoxFuture<'static, Option<Value>> + Send + Sync,
>;
pub type Filter = Arc<dyn Fn(&Arc<Wire>, Packet) -> Option<Packet> + Send + Sync>;
pub type Before = Arc<
    dyn Fn(&Arc<Wire>, &Packet) -> Option<futures_util::future::BoxFuture<'static, ()>>
        + Send
        + Sync,
>;
pub type Hook = Arc<dyn Fn(&str, &Value) + Send + Sync>;
#[derive(Clone)]
pub struct WireOptions {
    pub codec: Codec,
    pub stream_callback: Option<Hook>,
    #[cfg(feature = "sdk")]
    pub ack_as_notification: Option<fn(&str) -> bool>,
    pub before: Option<Before>,
    pub stream_session: Option<String>,
    pub filter: Option<Filter>,
    pub reply: Callback,
    #[cfg(feature = "sdk")]
    pub host_questions: bool,
    #[cfg(feature = "sdk")]
    pub host_approvals: bool,
    #[cfg(feature = "sdk")]
    pub sync_exit: bool,
    pub notice: Option<Hook>,
    #[cfg(feature = "sdk")]
    pub asynchronous: Option<AsyncCallback>,
}
impl WireOptions {
    pub fn new(codec: Codec) -> Self {
        Self {
            codec,
            stream_callback: None,
            #[cfg(feature = "sdk")]
            ack_as_notification: None,
            before: None,
            stream_session: None,
            filter: None,
            reply: Arc::new(|_, _| None),
            #[cfg(feature = "sdk")]
            host_questions: false,
            #[cfg(feature = "sdk")]
            host_approvals: false,
            #[cfg(feature = "sdk")]
            sync_exit: false,
            notice: None,
            #[cfg(feature = "sdk")]
            asynchronous: None,
        }
    }
}
#[cfg(feature = "sdk")]
mod sink;
#[cfg(feature = "sdk")]
use sink::{Ingress, Sink};

type OnReply = Box<dyn FnOnce(&Reply) + Send>;
struct Pending {
    observed: Option<OnReply>,
    method: String,
    emit: bool,
    response_to: Option<String>,
    tx: Option<oneshot::Sender<std::result::Result<Value, NativeError>>>,
}
#[derive(Debug, Clone)]
pub struct NativeError {
    pub native: Value,
    pub message: String,
    /// The transport closed without a reply, independently of stderr text.
    pub exited: bool,
}
impl From<NativeError> for Error {
    fn from(e: NativeError) -> Self {
        if e.exited {
            return Error::Rejected {
                code: RejectionCode::RuntimeExited,
                reason: e.message,
            };
        }
        Error::protocol(e.message)
    }
}
impl NativeError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            native: Value::Null,
            message: message.into(),
            exited: false,
        }
    }
    fn exited(message: impl Into<String>) -> Self {
        Self {
            exited: true,
            ..Self::new(message)
        }
    }
    #[cfg(feature = "sdk")]
    pub fn refusal(self) -> ResponseBody {
        if self.exited {
            return ResponseBody::rejected(RejectionCode::RuntimeExited, self.message);
        }
        let failure = super::classify_failure(&self.message);
        ResponseBody::Rejected {
            code: RejectionCode::RuntimeRefused,
            reason: self.message,
            native: (!self.native.is_null()).then_some(self.native),
            failure: (failure != FailureClass::Unknown).then_some(failure),
        }
    }
}
type Reply = std::result::Result<Value, NativeError>;
pub(super) struct AwaitingReply<'a> {
    wire: &'a Wire,
    key: String,
    rx: oneshot::Receiver<Reply>,
}
impl AwaitingReply<'_> {
    pub(super) async fn wait(mut self, method: &str, budget: Duration) -> Reply {
        match timeout(budget, &mut self.rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err(NativeError::exited("runtime disconnected")),
            Err(_) => Err(NativeError::new(format!("timed out waiting for {method}"))),
        }
    }
    /// Like `wait`, but while `busy` holds the runtime is doing other work first:
    /// that time counts against `busy_budget` instead.
    #[cfg(feature = "sdk")]
    pub(super) async fn wait_while(
        mut self,
        method: &str,
        budget: Duration,
        busy: watch::Receiver<bool>,
        busy_budget: Duration,
    ) -> Reply {
        match pausing_timeout(&mut self.rx, budget, busy, busy_budget).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err(NativeError::exited("runtime disconnected")),
            Err(_) => Err(NativeError::new(format!("timed out waiting for {method}"))),
        }
    }
}
#[cfg(feature = "sdk")]
async fn pausing_timeout<F: Future + Unpin>(
    mut work: F,
    mut budget: Duration,
    mut busy: watch::Receiver<bool>,
    mut busy_budget: Duration,
) -> std::result::Result<F::Output, tokio::time::error::Elapsed> {
    loop {
        let left = if *busy.borrow_and_update() {
            &mut busy_budget
        } else {
            &mut budget
        };
        let since = tokio::time::Instant::now();
        let both = async {
            tokio::select! {
                biased;
                done = &mut work => Some(done),
                Ok(()) = busy.changed() => None,
            }
        };
        if let Some(done) = timeout(*left, both).await? {
            return Ok(done);
        }
        *left = left.saturating_sub(since.elapsed());
    }
}
impl Drop for AwaitingReply<'_> {
    fn drop(&mut self) {
        // Futures can be dropped by select! before the internal timeout.
        self.wire.remove_pending(&self.key);
    }
}
enum Destination {
    Packets(Box<dyn Fn(Packet) + Send + Sync>),
    #[cfg(feature = "sdk")]
    Session,
}

pub struct Wire {
    // A text client keeps only the current answer, without a session log.
    destination: Destination,
    process: Arc<Process>,
    options: WireOptions,
    tail: Mutex<Option<tokio::task::JoinHandle<()>>>,
    counter: AtomicU64,
    stopping: AtomicBool,
    // Closing admission and taking all outstanding calls must be atomic.
    pending: Mutex<Option<HashMap<String, Pending>>>,
    #[cfg(feature = "sdk")]
    sink: Sink,
    #[cfg(feature = "sdk")]
    secret_outputs: Mutex<super::questions::SecretOutputs>,
    finished: watch::Receiver<bool>,
    redactor: Redactor,
}
impl Wire {
    #[cfg(feature = "sdk")]
    pub fn open(launch: Launch, options: WireOptions) -> Result<Arc<Self>> {
        Self::open_with_sink(launch, options, Destination::Session)
    }

    pub(super) fn stream_packets(
        launch: Launch,
        options: WireOptions,
        callback: impl Fn(Packet) + Send + Sync + 'static,
    ) -> Result<Arc<Self>> {
        Self::open_with_sink(launch, options, Destination::Packets(Box::new(callback)))
    }

    fn open_with_sink(
        launch: Launch,
        options: WireOptions,
        destination: Destination,
    ) -> Result<Arc<Self>> {
        let (process, mut incoming) = Process::open(&launch)?;
        let (finish, finished) = watch::channel(false);
        #[cfg(feature = "sdk")]
        let sink = Sink::new(&options);
        let wire = Arc::new(Self {
            destination,
            process,
            options,
            tail: Mutex::default(),
            counter: AtomicU64::new(1),
            stopping: AtomicBool::new(false),
            pending: Mutex::new(Some(HashMap::new())),
            #[cfg(feature = "sdk")]
            sink,
            #[cfg(feature = "sdk")]
            secret_outputs: Mutex::default(),
            finished,
            redactor: launch.redactor,
        });
        let weak = Arc::downgrade(&wire);
        tokio::spawn(async move {
            let mut stdout = DiagnosticTail::default();
            while let Some(msg) = incoming.recv().await {
                let Some(this) = weak.upgrade() else { break };
                match msg {
                    Message::Line(line) => match serde_json::from_str::<Value>(&line) {
                        Ok(msg) if msg.is_object() => {
                            if this.options.codec == Codec::Stream
                                && msg["type"] == "result"
                                && !msg["parent_tool_use_id"].is_string()
                            {
                                stdout = DiagnosticTail::default();
                            }
                            this.receive(msg).await
                        }
                        _ if this.options.codec == Codec::Stream => {
                            stdout.append(line.as_bytes());
                            stdout.append(b"\n");
                        }
                        _ => this.frame(Packet::new("unparsed", Value::String(line))),
                    },
                    Message::OutputClosed =>
                    {
                        #[cfg(feature = "sdk")]
                        if this.options.sync_exit {
                            this.finish_notifications(None).await;
                            this.sink.publish(Ingress::OutputClosed);
                        }
                    }
                    Message::Exit(mut exit) => {
                        if this.options.codec == Codec::Stream
                            && !this.stopping.load(Ordering::Acquire)
                        {
                            let details = [
                                stdout
                                    .report(&this.redactor)
                                    .map(|t| format!("stdout (tail):\n{t}")),
                                exit.reason.take().map(|t| format!("stderr (tail):\n{t}")),
                            ]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>();
                            exit.reason = (!details.is_empty()).then(|| details.join("; "));
                        }
                        let reason = exit
                            .reason
                            .clone()
                            .unwrap_or_else(|| "runtime exited".into());
                        this.finish_notifications(Some(&reason)).await;
                        #[cfg(feature = "sdk")]
                        if matches!(this.destination, Destination::Session) {
                            this.sink.publish(Ingress::Exit(exit));
                        }
                        break;
                    }
                }
            }
            finish.send_replace(true);
        });
        Ok(wire)
    }
    // Qwen defers a result while it queries context usage. After EOF no
    // reply can arrive. Release that waiter before joining the notification
    // queue, so TurnEnded can withdraw open requests before OutputClosed.
    // Without deferred work, keep the final diagnostics for startup callers.
    async fn finish_notifications(&self, exit_reason: Option<&str>) {
        let tail = self.tail.lock().take();
        if exit_reason.is_none() && tail.is_none() {
            return;
        }
        let reason = exit_reason.unwrap_or("runtime closed its output stream");
        let calls = self.pending.lock().take().unwrap_or_default();
        for call in calls.into_values() {
            if let Some(tx) = call.tx {
                let _ = tx.send(Err(NativeError::exited(reason)));
            }
        }
        if let Some(task) = tail {
            let _ = task.await;
        }
    }
    /// Preserve the original startup error after waiting for shutdown.
    pub async fn startup<T>(&self, open: impl Future<Output = Result<T>>) -> Result<T> {
        let result = self.process.startup(open).await;
        if result.is_err() {
            let _ = self.close().await;
        }
        result
    }
}
#[cfg(feature = "sdk")]
impl Wire {
    pub fn kernel(&self, id: &str, o: &SessionOptions) -> SessionKernel {
        SessionKernel::build(id.to_owned(), self.redactor.clone(), o.retained_bytes)
    }
    pub fn bind(&self, k: SessionKernel, projector: impl Projector) {
        self.sink.bind(k, projector);
    }
    pub fn app_request(&self, id: impl Into<String>, ty: &str, native: Value) {
        self.app_request_at(id, ty, native, RecordAt::default());
    }
    pub(super) fn app_request_at(
        &self,
        id: impl Into<String>,
        ty: &str,
        native: Value,
        at: RecordAt,
    ) {
        self.sink
            .publish(Ingress::Request(id.into(), ty.into(), native, at, None))
    }
    pub(super) fn app_question(
        &self,
        id: String,
        ty: String,
        native: Value,
        at: RecordAt,
        question: Question,
    ) {
        self.sink.publish(Ingress::Request(
            id,
            ty,
            native,
            at,
            Some(Box::new(question)),
        ))
    }
    pub fn app_answer(&self, id: impl Into<String>, native: Value) {
        self.app_answer_at(id, native, RecordAt::default());
    }
    pub(super) fn app_answer_at(&self, id: impl Into<String>, native: Value, at: RecordAt) {
        self.sink.publish(Ingress::Answer(id.into(), native, at))
    }
}
impl Wire {
    pub fn frame(&self, packet: Packet) {
        match &self.destination {
            Destination::Packets(listener) => listener(packet),
            #[cfg(feature = "sdk")]
            Destination::Session => self.sink.publish(Ingress::Packet(packet, None)),
        }
    }
    pub async fn send(&self, msg: &Value) -> Result<()> {
        let mut owned;
        let msg = if let Some(id) = &self.options.stream_session
            && !super::key(&msg["request"], "type").starts_with("daemon.")
        {
            if msg.get("session_id").is_some_and(|v| v != id) {
                return Err(Error::protocol("outbound session mismatch"));
            }
            owned = msg.clone();
            owned["session_id"] = json!(id);
            &owned
        } else {
            msg
        };
        if self.stopping.load(Ordering::Acquire) || self.process.exited() {
            return Err(NativeError::exited("runtime exited").into());
        }
        // A failed or timed-out write tears down the child. Notifications and
        // stream messages have no pending RPC to carry the exit back to them.
        self.process.send(msg).await.map_err(|e| match e {
            Error::Io(_) | Error::Unavailable(_) | Error::Timeout(_) => {
                NativeError::exited(e.to_string()).into()
            }
            _ => e,
        })
    }
    fn notification(self: &Arc<Self>, p: Packet) {
        // An adapter may read context stats before publishing a turn end.
        // Keep subsequent notifications ordered without blocking the RPC reader.
        let before = self.options.before.as_ref().and_then(|f| f(self, &p));
        let mut tail = self.tail.lock();
        let previous = tail.take().filter(|t| !t.is_finished());
        if before.is_some() || previous.is_some() {
            let wire = self.clone();
            *tail = Some(tokio::spawn(async move {
                if let Some(task) = previous {
                    let _ = task.await;
                }
                if let Some(work) = before {
                    work.await
                }
                wire.filtered(p)
            }));
        } else {
            drop(tail);
            self.filtered(p)
        }
    }
    fn filtered(self: &Arc<Self>, p: Packet) {
        if let Some(filter) = &self.options.filter {
            if let Some(packet) = filter(self, p) {
                self.frame(packet)
            }
        } else {
            self.frame(p)
        }
    }
    pub async fn notify(&self, method: &str, params: Value) -> Result<()> {
        let msg = self.encode(None, method, params);
        self.send(&msg).await
    }
    fn encode(&self, id: Option<&Value>, method: &str, params: Value) -> Value {
        let mut msg = match self.options.codec {
            Codec::Codex if params.is_null() => json!({"method":method}),
            Codec::Codex => json!({"method":method,"params":params}),
            Codec::Rpc => json!({"jsonrpc":"2.0","method":method,"params":params}),
            Codec::Droid => {
                json!({"jsonrpc":"2.0","type":if id.is_some(){"request"}else{"notification"},"factoryApiVersion":"1.0.0","method":method,"params":params})
            }
            Codec::Pi | Codec::Bottega | Codec::Dsh => {
                let mut msg = params;
                msg[if self.options.codec == Codec::Pi {
                    "type"
                } else {
                    "method"
                }] = method.into();
                msg
            }
            Codec::Stream => {
                let mut request = params;
                if method.starts_with("daemon.") {
                    request["type"] = method.into()
                } else if self.options.stream_session.is_some() && method == "get_models" {
                    request["type"] = "daemon.get_models".into()
                } else {
                    request["subtype"] = method.into()
                }
                json!({"type":"control_request","request_id":id,"request":request})
            }
        };
        if self.options.codec != Codec::Stream
            && let Some(id) = id
        {
            msg["id"] = id.clone()
        }
        msg
    }
    fn remove_pending(&self, key: &str) -> Option<Pending> {
        self.pending.lock().as_mut()?.remove(key)
    }
    async fn issue(
        &self,
        method: &str,
        params: Value,
        pending: Pending,
        fixed: Option<&str>,
    ) -> std::result::Result<String, NativeError> {
        if self.stopping.load(Ordering::Acquire) || self.process.exited() {
            return Err(NativeError::exited("runtime exited"));
        }
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let id = if let Some(fixed) = fixed {
            json!(fixed)
        } else if matches!(
            self.options.codec,
            Codec::Stream | Codec::Droid | Codec::Pi | Codec::Bottega | Codec::Dsh
        ) {
            json!(uuid::Uuid::new_v4().to_string())
        } else {
            json!(n)
        };
        let key = identifier(&id);
        let msg = self.encode(Some(&id), method, params);
        {
            let mut pending_calls = self.pending.lock();
            let Some(calls) = pending_calls.as_mut() else {
                return Err(NativeError::exited("runtime exited"));
            };
            if calls.contains_key(&key) {
                return Err(NativeError::new("duplicate native RPC id"));
            }
            calls.insert(key.clone(), pending);
        }
        if let Err(e) = self.send(&msg).await {
            self.remove_pending(&key);
            return Err(match e {
                Error::Rejected {
                    code: RejectionCode::RuntimeExited,
                    reason,
                } => NativeError::exited(reason),
                _ => NativeError::new(e.to_string()),
            });
        }
        Ok(key)
    }
    pub async fn call(&self, method: &str, params: Value) -> Reply {
        self.request(method, params, false, None, Duration::from_secs(30))
            .await
    }
    #[cfg(feature = "sdk")]
    pub async fn step(&self, method: &str, params: Value) -> Reply {
        self.request(method, params, true, None, Duration::from_secs(60))
            .await
    }
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        emit: bool,
        response_to: Option<String>,
        budget: Duration,
    ) -> Reply {
        self.request_with_id(method, params, emit, response_to, budget, None)
            .await
    }
    pub async fn request_with_id(
        &self,
        method: &str,
        params: Value,
        emit: bool,
        response_to: Option<String>,
        budget: Duration,
        fixed: Option<&str>,
    ) -> Reply {
        #[cfg(feature = "sdk")]
        let started = std::time::Instant::now();
        let call = self
            .request_untraced(method, params, emit, response_to, budget, fixed)
            .await;
        #[cfg(feature = "sdk")]
        if self.options.codec == Codec::Rpc {
            crate::telemetry::response(
                method,
                started,
                budget,
                call.as_ref()
                    .map_err(|e| (e.message.as_str(), !e.native.is_null())),
            );
        }
        call
    }
    pub async fn request_untraced(
        &self,
        method: &str,
        params: Value,
        emit: bool,
        response_to: Option<String>,
        budget: Duration,
        fixed: Option<&str>,
    ) -> Reply {
        self.send_request(method, params, emit, response_to, fixed)
            .await?
            .wait(method, budget)
            .await
    }
    /// Finish writing before releasing the caller's admission lock. The
    /// response may arrive much later, or require another control to settle.
    pub(super) async fn send_request(
        &self,
        method: &str,
        params: Value,
        emit: bool,
        response_to: Option<String>,
        fixed: Option<&str>,
    ) -> std::result::Result<AwaitingReply<'_>, NativeError> {
        let (tx, rx) = oneshot::channel();
        let key = self
            .issue(
                method,
                params,
                Pending {
                    observed: None,
                    method: method.into(),
                    emit,
                    response_to,
                    tx: Some(tx),
                },
                fixed,
            )
            .await?;
        Ok(AwaitingReply {
            wire: self,
            key,
            rx,
        })
    }
    /// Update adapter state synchronously at the reply's position on the wire.
    /// Notifications in the same buffer may already finish the turn.
    #[cfg(feature = "sdk")]
    pub async fn observed(
        &self,
        method: &str,
        params: Value,
        observe: impl FnOnce(&Reply) + Send + 'static,
    ) -> Reply {
        let (tx, rx) = oneshot::channel();
        let key = self
            .issue(
                method,
                params,
                Pending {
                    observed: Some(Box::new(observe)),
                    method: method.into(),
                    emit: false,
                    response_to: None,
                    tx: Some(tx),
                },
                None,
            )
            .await?;
        AwaitingReply {
            wire: self,
            key,
            rx,
        }
        .wait(method, Duration::from_secs(30))
        .await
    }
    /// The eventual response is turn evidence, not the control acknowledgement.
    #[cfg(feature = "sdk")]
    pub async fn begin_call(
        &self,
        method: &str,
        params: Value,
    ) -> Result<oneshot::Receiver<Reply>> {
        let (tx, rx) = oneshot::channel();
        self.issue(
            method,
            params,
            Pending {
                observed: None,
                method: method.into(),
                emit: false,
                response_to: None,
                tx: Some(tx),
            },
            None,
        )
        .await?;
        Ok(rx)
    }
    pub async fn start(&self, method: &str, params: Value, request_id: &str) -> Result<()> {
        let fixed = (self.options.codec == Codec::Droid).then_some(request_id);
        self.issue(
            method,
            params,
            Pending {
                observed: None,
                method: method.into(),
                emit: true,
                response_to: Some(request_id.into()),
                tx: None,
            },
            fixed,
        )
        .await?;
        Ok(())
    }
    fn settle(self: &Arc<Self>, key: &str, native: Value, error: bool) -> bool {
        self.settle_record(key, native, error, None)
    }
    fn settle_record(
        self: &Arc<Self>,
        key: &str,
        native: Value,
        error: bool,
        record: Option<Value>,
    ) -> bool {
        let Some(p) = self.remove_pending(key) else {
            return false;
        };
        if p.emit {
            let mut packet = Packet::new(p.method, record.unwrap_or_else(|| native.clone()));
            packet.error = error;
            packet.response_to = p.response_to;
            if packet.method == "droid.compact_session" {
                self.notification(packet)
            } else {
                self.frame(packet)
            }
        }
        if let Some(tx) = p.tx {
            let reply = if error {
                let mut native = native;
                self.redactor.value(&mut native);
                let reason = native
                    .as_str()
                    .or_else(|| native["message"].as_str())
                    .or_else(|| native["error"].as_str())
                    .unwrap_or("native request refused");
                Err(NativeError {
                    message: self.redactor.text(reason),
                    native,
                    exited: false,
                })
            } else {
                Ok(native)
            };
            if let Some(observe) = p.observed {
                observe(&reply);
            }
            let _ = tx.send(reply);
        }
        true
    }
    async fn receive(self: &Arc<Self>, msg: Value) {
        let codec = self.options.codec;
        let ty = msg["type"].as_str().unwrap_or("");
        if codec == Codec::Stream {
            if let Some(id) = &self.options.stream_session
                && msg
                    .get("session_id")
                    .is_some_and(|v| !v.is_null() && v != id)
            {
                self.stop();
                return;
            }
            if ty == "control_response" {
                let r = &msg["response"];
                let id = identifier(&r["request_id"]);
                let error = r["subtype"] == "error";
                let body = if error {
                    r["error"].clone()
                } else {
                    msg.clone()
                };
                if self.settle(&id, body, error) {
                    return;
                }
            }
            if ty == "control_request" {
                let method = text(&msg["request"], "subtype").unwrap_or_else(|| ty.into());
                if let Some(observe) = &self.options.stream_callback {
                    observe(&method, &msg["request"]);
                    return;
                }
                self.frame(Packet::new(ty, msg.clone()));
                self.reverse(msg["request_id"].clone(), method, msg).await;
                return;
            }
        } else if matches!(codec, Codec::Pi | Codec::Bottega | Codec::Dsh) {
            if ty == "response" || ty == "reply" || ty == "error" {
                let key = identifier(&msg["id"]);
                if codec == Codec::Bottega || codec == Codec::Dsh {
                    let error = msg.get("result").is_none();
                    let mut data = msg[if error { "error" } else { "result" }].clone();
                    if error && codec == Codec::Dsh && data.is_object() {
                        for field in ["code", "capability"] {
                            if let Some(v) = msg.get(field) {
                                data[field] = v.clone()
                            }
                        }
                    }
                    if self.settle(&key, data, error) {
                        return;
                    }
                } else if self.settle(&key, msg.clone(), ty == "error" || msg["success"] == false) {
                    return;
                }
            }
        } else if let Some(method) = text(&msg, "method") {
            let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
            if !msg["id"].is_null() {
                self.reverse(
                    msg["id"].clone(),
                    method,
                    if codec == Codec::Droid { msg } else { params },
                )
                .await;
                return;
            }
            #[cfg(feature = "sdk")]
            if codec == Codec::Rpc && self.options.host_approvals && method == "$/cancel_request" {
                if let Some(id @ (Value::String(_) | Value::Number(_))) = params.get("requestId") {
                    self.sink.withdraw_acp(&identifier(id));
                }
                return;
            }
            #[cfg(feature = "sdk")]
            let params = {
                let mut params = params;
                if method == "rawResponseItem/completed" && codec == Codec::Codex {
                    self.secret_outputs.lock().scrub(&mut params)
                }
                params
            };
            if let Some(hook) = &self.options.notice {
                hook(&method, &params)
            }
            self.notification(Packet::new(
                method,
                if codec == Codec::Droid { msg } else { params },
            ));
            return;
        } else if !msg["id"].is_null()
            && (msg.get("result").is_some() || msg.get("error").is_some())
        {
            let error = !msg["error"].is_null();
            let body = if error { &msg["error"] } else { &msg["result"] };
            if self.settle_record(
                &identifier(&msg["id"]),
                body.clone(),
                error,
                (codec == Codec::Droid).then(|| msg.clone()),
            ) {
                return;
            }
        }
        if let Some(hook) = &self.options.notice {
            hook(ty, &msg)
        }
        let kind = if ty.is_empty() { "unknown" } else { ty }.to_owned();
        self.notification(Packet::new(kind, msg));
    }
    async fn reverse(self: &Arc<Self>, id: Value, method: String, params: Value) {
        match &self.destination {
            Destination::Packets(_) => {
                // Text clients never enqueue a host request, even if a downstream
                // dependency also enables the SDK.
                let reply = (self.options.reply)(&method, self.reply_data(&params)).unwrap_or_else(
                    || json!({"error":{"code":-32601,"message":"unsupported request"}}),
                );
                let _ = self.write_reply(id, reply).await;
            }
            #[cfg(feature = "sdk")]
            Destination::Session => self.reverse_session(id, method, params).await,
        }
    }
    fn reply_data<'a>(&self, params: &'a Value) -> &'a Value {
        match self.options.codec {
            Codec::Stream => &params["request"],
            Codec::Droid => &params["params"],
            _ => params,
        }
    }
    #[cfg(feature = "sdk")]
    async fn reverse_session(self: &Arc<Self>, id: Value, method: String, params: Value) {
        if self.options.ack_as_notification.is_some_and(|f| f(&method)) {
            if self.write_reply(id, json!({"result":{}})).await.is_ok() {
                self.notification(Packet::new(method, params))
            }
            return;
        }
        if self.options.host_approvals
            && let Some(route) = Route::parse(self.options.codec, &method)
            && (!matches!(route, Route::StreamJson)
                || (id.is_string()
                    && params["request"].is_object()
                    && super::user_question_of(&method, &params).is_none()))
        {
            if !self.sink.hold(self, id, route, method, params) {
                self.stop();
            }
            return;
        }
        let key = identifier(&id);
        let at = RecordAt {
            session_id: text(&params, "sessionId"),
            received_at: Some(now_ms()),
            ..Default::default()
        };
        let data = self.reply_data(&params);
        if self.options.host_questions
            && let Some(prompt) = super::user_question_of(&method, data)
        {
            let question = Question::new(id, prompt, data);
            self.app_question(key, method, params, at, question);
            return;
        }
        self.app_request_at(&key, &method, params.clone(), at.clone());
        let reply = (self.options.reply)(&method, data);
        if reply.is_none()
            && let Some(callback) = &self.options.asynchronous
        {
            let answer = callback(method, params);
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                let reply = answer.await.unwrap_or_else(
                    || json!({"error":{"code":-32601,"message":"unsupported request"}}),
                );
                let Some(w) = weak.upgrade() else { return };
                if w.write_reply(id, reply.clone()).await.is_ok() {
                    w.sink.publish(Ingress::Answer(
                        key,
                        reply.get("result").cloned().unwrap_or(reply),
                        at,
                    ))
                }
            });
            return;
        }
        // Stream-json profiles can deliberately leave a control request
        // visible to the host without sending a native response.
        if self.options.codec == Codec::Stream && reply.is_none() {
            return;
        }
        let reply = reply.unwrap_or_else(
            || json!({"error":{"code":-32601,"message":format!("unsupported request: {method}")}}),
        );
        if self.write_reply(id.clone(), reply.clone()).await.is_ok() {
            self.sink
                .publish(Ingress::Answer(key, self.recorded_reply(id, reply), at))
        }
    }
    #[cfg(feature = "sdk")]
    fn recorded_reply(&self, id: Value, mut reply: Value) -> Value {
        match self.options.codec {
            Codec::Rpc => reply.get("result").cloned().unwrap_or(reply),
            Codec::Stream => {
                reply["request_id"] = id;
                json!({"type":"control_response","response":reply})
            }
            _ => reply,
        }
    }
    async fn write_reply(&self, id: Value, reply: Value) -> Result<()> {
        let mut msg = reply;
        match self.options.codec {
            Codec::Stream => {
                msg["request_id"] = id;
                msg = json!({"type":"control_response","response":msg});
            }
            Codec::Codex => msg["id"] = id,
            Codec::Droid => {
                msg["id"] = id;
                msg["jsonrpc"] = "2.0".into();
                msg["factoryApiVersion"] = "1.0.0".into();
                msg["type"] = "response".into()
            }
            _ => {
                msg["jsonrpc"] = "2.0".into();
                msg["id"] = id;
            }
        }
        self.send(&msg).await
    }
}
#[cfg(feature = "sdk")]
impl Wire {
    pub(super) fn host_approvals(&self) -> bool {
        self.options.host_approvals
    }
    pub(super) fn clear_approvals(&self) {
        if self.host_approvals() {
            self.sink.clear_approvals();
        }
    }
    // ACP withdrawals also require a native cancellation response. They
    // never produce an Answered record, and may originate on the reader.
    pub(super) fn cancel_acp(self: &Arc<Self>, id: Value) {
        let w = self.clone();
        tokio::spawn(async move {
            let body = json!({"result":super::acp::approvals::cancelled()});
            if w.write_reply(id, body).await.is_err() {
                w.stop();
            }
        });
    }

    pub(super) async fn answer_approval(
        self: &Arc<Self>,
        id: &str,
        decision: ApprovalDecision,
    ) -> AnswerApprovalOutcome {
        use AnswerApprovalRejectionCode as Code;
        let wire = self.clone();
        let request_id = id.to_owned();
        let mut write = Box::pin(async move {
            let id = &request_id;
            if wire.process.exited() || wire.stopping.load(Ordering::Acquire) {
                return AnswerApprovalOutcome::rejected(id, Code::RuntimeExited, "runtime exited");
            }
            let (reply, writing) = match wire.sink.claim(id, decision) {
                Ok(held) => held,
                Err(outcome) => return outcome,
            };
            let ApprovalReply {
                native_id,
                body,
                at,
            } = reply;
            let reject = |error: Error| {
                let code = match error {
                    Error::Rejected {
                        code: RejectionCode::RuntimeExited,
                        ..
                    } => Code::RuntimeExited,
                    Error::Rejected {
                        code: RejectionCode::Disposed | RejectionCode::SessionReleased,
                        ..
                    } => Code::Disposed,
                    _ => Code::Error,
                };
                AnswerApprovalOutcome::rejected(id, code, wire.redactor.text(&error.to_string()))
            };
            if let Err(error) = wire.write_reply(native_id.clone(), body.clone()).await {
                return reject(error);
            }
            let native = wire.recorded_reply(native_id, body);
            let response = match writing.commit(native, at) {
                Ok(response) => response,
                Err(error) => return reject(error),
            };
            AnswerApprovalOutcome::Answered {
                request_id,
                seq: response.seq,
                response,
            }
        });
        // A subscriber can complete a ready write inline. Once a write is
        // pending, keep it alive even when the caller drops its future.
        if let std::task::Poll::Ready(outcome) = futures_util::poll!(&mut write) {
            return outcome;
        }
        tokio::spawn(write).await.unwrap_or_else(|_| {
            AnswerApprovalOutcome::rejected(id, Code::Error, "approval write interrupted")
        })
    }
    pub(super) async fn answer_question(
        &self,
        kernel: &SessionKernel,
        id: &str,
        answer: UserQuestionAnswer,
    ) -> AnswerQuestionOutcome {
        if self.process.exited() || self.stopping.load(Ordering::Acquire) {
            return AnswerQuestionOutcome::rejected(id, "runtime_exited", "runtime exited");
        }
        let (question, writing) = match self.sink.claim_question(id) {
            Ok(held) => held,
            Err(outcome) => return outcome,
        };
        let result = self
            .send_answer(kernel, &question, answer)
            .await
            .and_then(|native| writing.commit(native, question.at.clone()));
        AnswerQuestionOutcome::from_write(kernel, id, result)
    }

    async fn send_answer(
        &self,
        kernel: &SessionKernel,
        question: &Question,
        answer: UserQuestionAnswer,
    ) -> Result<Value> {
        question.prompt.validate_answer(&answer)?;
        if self.options.codec == Codec::Rpc {
            return super::muse::send_answer(
                self,
                kernel.id(),
                &question.native_id,
                &question.prompt,
                answer,
            )
            .await;
        }
        if self.options.codec == Codec::Codex {
            self.secret_outputs.lock().remember(question, &answer)
        }
        let (wire, recorded) =
            super::questions::reply(self.options.codec, question, &answer, &self.redactor);
        self.write_reply(question.native_id.clone(), wire).await?;
        Ok(self.recorded_reply(question.native_id.clone(), recorded))
    }
}
impl Wire {
    pub(super) fn is_alive(&self) -> bool {
        !self.stopping.load(Ordering::Acquire) && !self.process.exited()
    }
    pub(super) async fn exit_error(&self) -> Error {
        self.exited().await;
        let reason = self.process.wait().await.and_then(|e| e.reason);
        NativeError::exited(reason.unwrap_or_else(|| "runtime exited".into())).into()
    }
    pub async fn exited(&self) {
        let mut finished = self.finished.clone();
        let _ = finished.wait_for(|v| *v).await;
    }
    pub async fn close(&self) -> Result<Option<ResponseBody>> {
        self.close_session(false).await
    }
    pub(super) async fn close_session(&self, signal: bool) -> Result<Option<ResponseBody>> {
        self.stopping.store(true, Ordering::Release);
        let exit = if signal {
            self.process.terminate().await?
        } else {
            self.process.close().await?
        };
        let mut finished = self.finished.clone();
        let published = timeout(Duration::from_secs(2), finished.wait_for(|v| *v))
            .await
            .is_ok();
        // A one-shot query keeps its result. Only a session owner releases
        // resources on the strength of a confirmed close.
        #[cfg(feature = "sdk")]
        if self.sink.bound() {
            exit.confirm_cleanup()?;
        }
        if !published {
            return Ok(Some(ResponseBody::Exited {
                code: exit.code,
                reason: exit.reason,
            }));
        }
        Ok(None)
    }
}
#[cfg(feature = "sdk")]
impl Wire {
    pub async fn resources(&self) -> Result<Option<Value>> {
        Ok(self.process.resources().await?.map(|r| json!(r)))
    }
    pub async fn observe_descendants(&self) {
        self.process.observe_descendants().await;
    }
    pub async fn capture_descendants(&self) {
        self.process.capture_descendants().await;
    }
    pub fn root_pid(&self) -> u32 {
        self.process.pid
    }
}
impl Wire {
    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        self.process.stop()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    // Simulate the interval between a dead pipe and publication of process exit.
    #[tokio::test]
    async fn closed_stdin_is_an_exit_for_stream_messages_and_acp_notifications() {
        for codec in [Codec::Stream, Codec::Rpc] {
            let dir = tempfile::tempdir().unwrap();
            let launch = Launch::new("/bin/sh")
                .cwd(dir.path())
                .args(["-c", "exec 0<&-; : > closed; exec /bin/sleep 8"]);
            let wire = Wire::stream_packets(launch, WireOptions::new(codec), |_| {}).unwrap();
            timeout(Duration::from_secs(3), async {
                while !dir.path().join("closed").is_file() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let result = match codec {
                Codec::Stream => wire.send(&json!({"type":"user"})).await,
                _ => {
                    wire.notify("session/cancel", json!({"sessionId":"s"}))
                        .await
                }
            };
            wire.close().await.unwrap();
            assert!(
                matches!(
                    result,
                    Err(Error::Rejected {
                        code: RejectionCode::RuntimeExited,
                        ..
                    })
                ),
                "{codec:?}: {result:?}"
            );
        }
    }
    #[cfg(feature = "sdk")]
    #[tokio::test]
    async fn dispose_reports_unconfirmed_cleanup_on_every_attempt() {
        struct Pass;
        impl Projector for Pass {
            fn project(&mut self, _: &mut Packet) -> Vec<EventBody> {
                vec![]
            }
        }
        struct Driver(Arc<Wire>);
        #[async_trait::async_trait]
        impl SessionAdapter for Driver {
            async fn dispatch(
                &self,
                _: &RawEvent,
                _: &RequestBody,
                _: &[LoadedImage],
            ) -> Result<ResponseBody> {
                unreachable!()
            }
            async fn close(&self) -> Result<Option<ResponseBody>> {
                self.0.close().await
            }
        }
        let launch = Launch::new("/bin/sh").args(["-c", "read -r line || exit 0"]);
        let wire = Wire::open(launch, WireOptions::new(Codec::Stream)).unwrap();
        let k = SessionKernel::new("s");
        wire.bind(k.clone(), Pass);
        wire.process.fail_cleanup("process table unavailable");
        let s = Session::from_adapter(k, Default::default(), Arc::new(Driver(wire)));
        let (first, second) = tokio::join!(s.dispose(), s.dispose());
        for result in [first, second, s.dispose().await] {
            let Err(Error::CleanupUnconfirmed(reason)) = result else {
                panic!("{result:?}")
            };
            assert_eq!(reason, "process table unavailable");
        }
        // The exit answers the first attempt. The retry must not be accepted.
        let expected = "process cleanup unconfirmed: process table unavailable";
        let records = s.records();
        let replies: Vec<_> = records.iter().filter_map(|r| r.response()).collect();
        assert_eq!(
            replies,
            [
                &ResponseBody::Exited {
                    code: Some(0),
                    reason: Some(expected.into()),
                },
                &ResponseBody::rejected(RejectionCode::Error, expected),
            ]
        );
    }
}

#[cfg(all(test, feature = "sdk"))]
mod deadline_tests {
    use super::*;
    use tokio::time::sleep;
    const SECOND: Duration = Duration::from_secs(1);

    /// Whether work of `takes` seconds ends within a budget of 30 seconds, or
    /// 600 while busy, when the runtime is busy during the given seconds.
    async fn answered(takes: u32, busy: &[(u32, u32)]) -> bool {
        let (tx, rx) = watch::channel(false);
        let mut edges = busy.to_vec();
        edges.reverse();
        let script = async move {
            let mut now = 0;
            while let Some((from, to)) = edges.pop() {
                sleep(SECOND * (from - now)).await;
                tx.send_replace(true);
                sleep(SECOND * (to - from)).await;
                tx.send_replace(false);
                now = to;
            }
        };
        let work = Box::pin(sleep(SECOND * takes));
        tokio::join!(pausing_timeout(work, SECOND * 30, rx, SECOND * 600), script)
            .0
            .is_ok()
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_deadline_stands_still_while_the_runtime_is_busy() {
        assert!(answered(29, &[]).await);
        assert!(!answered(31, &[]).await);
        assert!(answered(320, &[(1, 300)]).await);
        assert!(!answered(340, &[(1, 300)]).await, "the first second counts");
        assert!(!answered(900, &[(1, 700)]).await, "busy time is bounded");
        assert!(
            !answered(800, &[(1, 400), (402, 700)]).await,
            "busy periods share one budget"
        );
    }
}
