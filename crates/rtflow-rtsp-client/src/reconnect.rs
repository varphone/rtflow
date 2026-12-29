use super::*;
use rtflow_core::error::ErrorCode;

/// Per-call ±25% jitter around `delay`, via the shared core backoff
/// formula with a 2x ceiling so upward jitter is never clamped away.
/// Random (not attempt-deterministic) so clients that failed together
/// do not reconnect in one synchronized herd.
pub(super) fn jittered_backoff(delay: Duration, _attempt: u32) -> Duration {
    rtflow_core::backoff::exponential_backoff(delay, 1.0, delay.saturating_mul(2), 0.25, 1)
}

/// How one connected session ended, as reported to the reconnect driver.
pub enum SessionOutcome {
    /// The session ended on its own. The driver calls
    /// `on_failure(code, report)`, increments the attempt counter when
    /// `count_failure` is set, then backs off via `delay_for` /
    /// `wait_backoff` before reconnecting.
    Ended {
        code: ErrorCode,
        count_failure: bool,
        report: bool,
    },
    /// The session ended terminally (a permanent error was already
    /// surfaced to the consumer by `run_session`); the driver returns
    /// without backoff and without failure hooks.
    Terminal(ErrorCode),
    /// Stop looping now (lifecycle gate closed, cancelled, consumer
    /// gone); the driver returns without failure hooks.
    Stop,
}

/// Why one connect attempt did not produce a session.
pub enum ConnectFailure {
    /// No attempt was made (shutdown raced the connect, or a permanent
    /// local configuration error); the driver stops without recording
    /// a failure against anything.
    Stop,
    /// Nothing to connect to right now (for example every endpoint
    /// circuit is open); back off for the given delay without
    /// recording a failure.
    RetryAfter(Duration),
    /// The attempt failed with this code. Never terminal and never
    /// handed to `on_terminal`; connectors that cap attempts or abort
    /// on permanent errors must use the `Error` variant so the driver
    /// can surface the error itself.
    Code(ErrorCode),
    /// The attempt produced this error.
    Error(Error),
}

/// Why [`run_reconnect_loop`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReconnectExit {
    /// The connector lifecycle gate (`before_attempt`) closed.
    Idle,
    /// A backoff wait was cancelled (`wait_backoff` returned true).
    Cancelled,
    /// The connector asked to stop (shutdown, or a session returned
    /// `SessionOutcome::Stop`).
    Stopped,
    /// Terminal failure: permanent error, exhausted attempts, or a
    /// session that ended terminally.
    Failed(ErrorCode),
}

/// Hooks that drive [`run_reconnect_loop`].
///
/// The driver owns the shared skeleton both reconnect loops need:
/// attempt counting (reset on every successful connect), failure
/// recording dispatch, terminal/abort handling, and cancellable
/// backoff waits. Everything policy-shaped stays with the connector:
/// endpoint selection and health (proxy), URL/redirect handling and
/// attempt caps (single-URL client), the delay formula, lifecycle
/// gating, and what a session does while it is up.
///
/// Hook contract, in call order per iteration: `before_attempt`
/// (false ends the loop as `Idle`), then `connect`, then either the
/// failure hooks (`on_failure`, or `on_terminal` on the terminal and
/// attempts-exhausted paths — never both) plus a backoff wait, or
/// `on_connected` followed by `run_session` and the same failure
/// dispatch for `Ended` outcomes.
#[async_trait::async_trait]
pub trait ReconnectConnector: Send {
    type Session: Send;

    /// Produce the next session. `attempts` is the current consecutive
    /// failure count (0 right after a successful connect or at start).
    async fn connect(&mut self, attempts: u32) -> Result<Self::Session, ConnectFailure>;

    /// Consume one established session until it ends, the lifecycle
    /// gate closes, or cancellation lands.
    async fn run_session(&mut self, session: &mut Self::Session) -> SessionOutcome;

    /// Delay before the next attempt after `attempts` consecutive
    /// failures (the driver increments before calling, except for
    /// `Ended` outcomes with `count_failure = false`).
    fn delay_for(&mut self, attempts: u32) -> Duration;

    /// Emit any backoff signal for `(attempts, delay)`, then sleep.
    /// Returns true when the wait was cancelled and the loop must stop.
    async fn wait_backoff(&mut self, attempts: u32, delay: Duration) -> bool;

    /// Lifecycle gate checked before every attempt (proxy idle
    /// detection). Returning false ends the loop as `Idle`.
    fn before_attempt(&mut self) -> bool {
        true
    }

    /// A connect just succeeded (including a connector-supplied first
    /// session); the driver resets its attempt counter right after.
    fn on_connected(&mut self, _session: &mut Self::Session) {}

    /// A non-terminal failure was recorded. `report` distinguishes
    /// failures the connector surfaces as events/logs from quiet ones
    /// (for example a session that simply ended).
    fn on_failure(&mut self, _code: ErrorCode, _report: bool) {}

    /// Whether this error ends the loop permanently (for example the
    /// `RetryClass::Never` class). Checked before attempt counting.
    fn is_terminal(&self, _error: &Error) -> bool {
        false
    }

    /// Consecutive connect failures after which the loop gives up;
    /// 0 retries forever. Only `Error` failures reach `on_terminal`.
    fn max_attempts(&self) -> u32 {
        0
    }

    /// Terminal path: surface the error (event, consumer delivery).
    /// The driver returns `Failed` right after; `on_failure` is not
    /// called for this failure.
    fn on_terminal(&mut self, _error: Error) {}
}

/// Run the shared reconnect skeleton over `connector` until it stops,
/// is cancelled, goes idle, or fails terminally. `first` optionally
/// supplies an already-established session for the opening iteration
/// (its connect error, if any, belongs to the caller).
pub async fn run_reconnect_loop<C>(connector: &mut C, first: Option<C::Session>) -> ReconnectExit
where
    C: ReconnectConnector,
{
    let mut attempts = 0u32;
    let mut pending = first;
    loop {
        if !connector.before_attempt() {
            return ReconnectExit::Idle;
        }
        let mut session = match pending.take() {
            Some(session) => session,
            None => match connector.connect(attempts).await {
                Ok(session) => session,
                Err(ConnectFailure::Stop) => return ReconnectExit::Stopped,
                Err(ConnectFailure::RetryAfter(delay)) => {
                    attempts = attempts.saturating_add(1);
                    if connector.wait_backoff(attempts, delay).await {
                        return ReconnectExit::Cancelled;
                    }
                    continue;
                }
                Err(ConnectFailure::Code(code)) => {
                    connector.on_failure(code, true);
                    attempts = attempts.saturating_add(1);
                    let max = connector.max_attempts();
                    if max != 0 && attempts >= max {
                        return ReconnectExit::Failed(code);
                    }
                    let delay = connector.delay_for(attempts);
                    if connector.wait_backoff(attempts, delay).await {
                        return ReconnectExit::Cancelled;
                    }
                    continue;
                }
                Err(ConnectFailure::Error(error)) => {
                    if connector.is_terminal(&error) {
                        let code = error.code();
                        tracing::warn!(error = %error, "reconnect aborted by permanent error");
                        connector.on_terminal(error);
                        return ReconnectExit::Failed(code);
                    }
                    let code = error.code();
                    attempts = attempts.saturating_add(1);
                    let max = connector.max_attempts();
                    if max != 0 && attempts >= max {
                        tracing::warn!(error = %error, attempts, "reconnect attempts exhausted");
                        connector.on_terminal(error);
                        return ReconnectExit::Failed(code);
                    }
                    connector.on_failure(code, true);
                    let delay = connector.delay_for(attempts);
                    if connector.wait_backoff(attempts, delay).await {
                        return ReconnectExit::Cancelled;
                    }
                    continue;
                }
            },
        };
        connector.on_connected(&mut session);
        attempts = 0;
        match connector.run_session(&mut session).await {
            SessionOutcome::Stop => return ReconnectExit::Stopped,
            SessionOutcome::Terminal(code) => return ReconnectExit::Failed(code),
            SessionOutcome::Ended {
                code,
                count_failure,
                report,
            } => {
                connector.on_failure(code, report);
                if count_failure {
                    attempts = attempts.saturating_add(1);
                }
                let delay = connector.delay_for(attempts);
                if connector.wait_backoff(attempts, delay).await {
                    return ReconnectExit::Cancelled;
                }
            }
        }
    }
}

pub struct ReconnectingPlaySession {
    pub description: MediaDescription,
    pub(super) id: SessionId,
    pub(super) receiver: super::queue::FrameReceiver,
    pub(super) cancel: CancellationToken,
    pub(super) task: JoinHandle<()>,
}

impl ReconnectingPlaySession {
    /// Stable identifier correlating this session's [`ClientEvent`]s.
    pub fn session_id(&self) -> SessionId {
        self.id
    }

    pub async fn next(&mut self) -> Option<Result<AccessUnit>> {
        self.receiver.recv().await
    }

    pub async fn teardown(self) -> rtflow_core::error::Result<()> {
        self.cancel.cancel();
        self.task.abort();
        Ok(())
    }
}

impl Drop for ReconnectingPlaySession {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.task.abort();
    }
}

/// Single-URL connector for the shared reconnect driver: one URL
/// (following REDIRECTs when enabled), a fixed doubling policy with
/// its own delay state, and frame forwarding into the bounded output
/// queue. Endpoint selection, circuit health, and lifecycle gating
/// are what richer connectors (the server proxy) add on top.
pub(super) struct SingleUrlConnector {
    pub(super) current_url: url::Url,
    pub(super) options: ClientOptions,
    pub(super) policy: ClientReconnectPolicy,
    pub(super) tx: super::queue::FrameSender,
    pub(super) sink: Option<Arc<dyn EventSink>>,
    pub(super) id: SessionId,
    pub(super) started: Instant,
    pub(super) cancel: CancellationToken,
    pub(super) delay: Duration,
}

#[async_trait::async_trait]
impl ReconnectConnector for SingleUrlConnector {
    type Session = PlaySession;

    async fn connect(&mut self, _attempts: u32) -> Result<Self::Session, ConnectFailure> {
        RtspClient::connect(self.current_url.clone(), self.options.clone())
            .await
            .map_err(ConnectFailure::Error)
    }

    async fn run_session(&mut self, session: &mut Self::Session) -> SessionOutcome {
        loop {
            tokio::select! {
                _ = self.cancel.cancelled() => return SessionOutcome::Stop,
                frame = session.next() => match frame {
                    Some(Ok(unit)) => {
                        if self.tx.try_send(Ok(unit)).is_err() {
                            return SessionOutcome::Stop;
                        }
                    }
                    Some(Err(error)) => {
                        // A server REDIRECT is followed for the next
                        // reconnect attempt when enabled; it is not a
                        // media failure.
                        if let Error::Redirect(location) = &error
                            && self.options.follow_redirects
                            && let Ok(next) = url::Url::parse(location)
                            && redirect_allowed(&self.current_url, &next, &self.options)
                        {
                            emit_client_event(
                                &self.sink,
                                ClientEvent::Redirect {
                                    id: self.id,
                                    location: location.clone(),
                                },
                            );
                            self.current_url = next;
                            tracing::warn!(session_id = %self.id, "RTSP client session ended; reconnecting");
                            return SessionOutcome::Ended {
                                code: error.code(),
                                count_failure: false,
                                report: false,
                            };
                        }
                        // Transient errors (keep-alive failures, IO
                        // hiccups) surface to the consumer and then
                        // trigger a reconnect; permanent ones end the
                        // session for good.
                        let permanent = matches!(error.retry_class(), RetryClass::Never);
                        let code = error.code();
                        if self.tx.try_send(Err(error)).is_err() {
                            return SessionOutcome::Stop;
                        }
                        if permanent {
                            return SessionOutcome::Terminal(code);
                        }
                        tracing::warn!(session_id = %self.id, "RTSP client session ended; reconnecting");
                        return SessionOutcome::Ended {
                            code,
                            count_failure: false,
                            report: false,
                        };
                    }
                    None => {
                        tracing::warn!(session_id = %self.id, "RTSP client session ended; reconnecting");
                        return SessionOutcome::Ended {
                            code: ErrorCode::UpstreamUnavailable,
                            count_failure: false,
                            report: false,
                        };
                    }
                }
            }
        }
    }

    fn on_connected(&mut self, _session: &mut Self::Session) {
        self.delay = self.policy.initial_delay;
    }

    fn delay_for(&mut self, attempts: u32) -> Duration {
        jittered_backoff(self.delay, attempts)
    }

    async fn wait_backoff(&mut self, attempts: u32, delay: Duration) -> bool {
        emit_client_event(
            &self.sink,
            ClientEvent::ReconnectBackoff {
                id: self.id,
                attempt: attempts,
                delay,
            },
        );
        tokio::select! {
            _ = self.cancel.cancelled() => true,
            _ = sleep(delay) => {
                self.delay = self.delay.saturating_mul(2).min(self.policy.max_delay);
                false
            }
        }
    }

    fn on_failure(&mut self, code: ErrorCode, report: bool) {
        if report {
            tracing::warn!(session_id = %self.id, code = ?code, "RTSP client reconnect failed");
        }
    }

    fn is_terminal(&self, error: &Error) -> bool {
        matches!(error.retry_class(), RetryClass::Never)
    }

    fn max_attempts(&self) -> u32 {
        self.policy.max_attempts
    }

    fn on_terminal(&mut self, error: Error) {
        let code = error.code();
        emit_client_event(&self.sink, ClientEvent::Failed { id: self.id, code });
        emit_client_event(
            &self.sink,
            ClientEvent::Closed {
                id: self.id,
                elapsed: self.started.elapsed(),
                error: Some(code),
            },
        );
        let _ = self.tx.try_send(Err(error));
    }
}

#[allow(clippy::large_enum_variant)]
pub(super) fn redirect_allowed(
    current: &url::Url,
    next: &url::Url,
    options: &ClientOptions,
) -> bool {
    options.allow_cross_origin_redirect
        || (next.scheme() == current.scheme()
            && next.host_str() == current.host_str()
            && next.port_or_known_default() == current.port_or_known_default())
}
