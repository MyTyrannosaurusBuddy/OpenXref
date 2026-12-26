//! Explicit opt-in loopback-only h2c HTTP/2 prior-knowledge transport for
//! #182: per-stream `RST_STREAM(CANCEL)` cooperative cancellation of
//! `GET /api/v1/search` only.
//!
//! The default HTTP/1 `axum::serve` path in `lib.rs` is untouched. This module
//! uses `h2::server` directly so it can distinguish the protocol-level
//! per-stream reset reason from connection errors (FIN/EOF/GOAWAY) before
//! deciding whether to arm the existing #179 `SearchCancelFlag`. Normal
//! completion, another stream's reset, non-CANCEL reset reasons and
//! connection errors never cancel this stream's search.

use axum::body::{Body, Bytes};
use axum::http::{Method, Request, Response};
use axum::Router;
use futures_util::StreamExt;
use h2::server::SendResponse;
use h2::{Reason, RecvStream};
use std::future::Future;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tower::ServiceExt;

use crate::SearchCancelFlag;

// Conservative fixed transport bounds for the explicit opt-in loopback h2c
// mode only (#182). The default HTTP/1 `axum::serve` path is unaffected.
pub(crate) const MAX_ACTIVE_CONNECTIONS: usize = 32;
pub(crate) const MAX_STREAMS_PER_CONNECTION: u32 = 16;
pub(crate) const MAX_ACTIVE_STREAM_TASKS: usize = 32;
pub(crate) const MAX_SEND_BUFFER_BYTES: usize = 64 * 1024;
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const RESPONSE_WRITE_IDLE_TIMEOUT: Duration = Duration::from_secs(2);

/// Request extension inserted only by the h2c search route handler so the
/// existing `/api/v1/search` handler can arm one explicit per-stream flag
/// without changing the default HTTP/1 path (where the extension is absent).
#[derive(Debug, Clone)]
pub(crate) struct H2SearchCancelContext {
    pub(crate) flag: SearchCancelFlag,
}

/// Serve the existing router over HTTP/2 prior knowledge (h2c) on a loopback
/// listener. Callers must validate loopback binding and explicit opt-in before
/// calling this function; `serve()` does so for `--h2c-search-cancel`.
pub(crate) async fn serve_h2c(listener: TcpListener, app: Router) -> Result<(), std::io::Error> {
    let connections = Arc::new(Semaphore::new(MAX_ACTIVE_CONNECTIONS));
    let streams = Arc::new(Semaphore::new(MAX_ACTIVE_STREAM_TASKS));
    let mut accept_backoff = Duration::from_millis(10);
    loop {
        let (socket, _peer) = match listener.accept().await {
            Ok(accepted) => {
                accept_backoff = Duration::from_millis(10);
                accepted
            }
            Err(error) => {
                // A transient listener error must not terminate the new opt-in
                // h2c server; bounded retry/backoff is local to this listener.
                record_stream_event(
                    0,
                    "listener_accept_error",
                    Some(format!("{:?}", error.kind())),
                );
                tokio::time::sleep(accept_backoff).await;
                accept_backoff = (accept_backoff * 2).min(Duration::from_millis(500));
                continue;
            }
        };
        let Ok(connection_permit) = connections.clone().try_acquire_owned() else {
            record_stream_event(0, "connection_rejected_limit", None);
            // Explicit rejection before handshake or any app handler work.
            drop(socket);
            continue;
        };
        record_stream_event(0, "connection_slot_acquired", None);
        let app = app.clone();
        let streams = streams.clone();
        tokio::spawn(async move {
            let result = handle_connection(socket, app, streams).await;
            drop(connection_permit);
            record_stream_event(0, "connection_slot_released", None);
            if let Err(error) = result {
                record_stream_event(0, "connection_finished_with_error", Some(error.to_string()));
            }
        });
    }
}

async fn handle_connection(
    socket: TcpStream,
    app: Router,
    streams: Arc<Semaphore>,
) -> Result<(), h2::Error> {
    let mut builder = h2::server::Builder::new();
    builder
        .max_concurrent_streams(MAX_STREAMS_PER_CONNECTION)
        .max_send_buffer_size(MAX_SEND_BUFFER_BYTES);
    let handshake = builder.handshake::<_, Bytes>(socket);
    let mut connection = match tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake).await {
        Ok(Ok(connection)) => connection,
        Ok(Err(error)) => return Err(error),
        Err(_) => {
            record_stream_event(0, "connection_handshake_timeout", None);
            return Ok(());
        }
    };

    let mut stream_tasks = JoinSet::new();
    let connection_result = loop {
        // Reap completed stream tasks promptly so a long-lived connection's
        // JoinSet cannot retain one completed handle/result per historical
        // request and bypass the active transport bound.
        reap_completed_stream_tasks(&mut stream_tasks);
        observe_stream_task_set_len(stream_tasks.len());
        tokio::select! {
            accepted = connection.accept() => {
                match accepted {
                    Some(Ok((request, mut respond))) => {
                        let stream_id = respond.stream_id().as_u32();
                        let Ok(stream_permit) = streams.clone().try_acquire_owned() else {
                            record_stream_event(stream_id, "stream_rejected_limit", None);
                            respond.send_reset(Reason::REFUSED_STREAM);
                            continue;
                        };
                        record_stream_event(stream_id, "stream_slot_acquired", None);
                        let app = app.clone();
                        stream_tasks.spawn(async move {
                            let result = handle_stream(app, request, respond, stream_id).await;
                            // Keep the global transport slot until handler/response
                            // cleanup completes (including non-CANCEL/connection-error
                            // branches that let the handler finish naturally).
                            drop(stream_permit);
                            record_stream_event(stream_id, "stream_slot_released", None);
                            (stream_id, result)
                        });
                        observe_stream_task_set_len(stream_tasks.len());
                    }
                    Some(Err(error)) => break Err(error),
                    None => break Ok(()),
                }
            }
            joined = stream_tasks.join_next(), if !stream_tasks.is_empty() => {
                if let Some(Ok((stream_id, _))) = joined {
                    record_stream_event(stream_id, "stream_task_reaped", None);
                }
                reap_completed_stream_tasks(&mut stream_tasks);
                observe_stream_task_set_len(stream_tasks.len());
            }
        }
    };
    // The connection slot is also held until every live stream task has
    // completed its handler/response cleanup and has been reaped.
    while let Some(joined) = stream_tasks.join_next().await {
        if let Ok((stream_id, _)) = joined {
            record_stream_event(stream_id, "stream_task_reaped", None);
        }
    }
    observe_stream_task_set_len(0);
    connection_result
}

fn reap_completed_stream_tasks(stream_tasks: &mut JoinSet<(u32, Result<(), String>)>) {
    while let Some(joined) = stream_tasks.try_join_next() {
        if let Ok((stream_id, _)) = joined {
            record_stream_event(stream_id, "stream_task_reaped", None);
        }
    }
}

#[cfg(test)]
fn observe_stream_task_set_len(len: usize) {
    test_observation::observe_stream_task_set_len(len);
}

#[cfg(not(test))]
#[inline]
fn observe_stream_task_set_len(_len: usize) {}

enum HandlerPoll {
    Complete(Result<Response<Body>, std::convert::Infallible>),
    Reset(Result<Reason, h2::Error>),
}

async fn handle_stream(
    app: Router,
    request: Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
    stream_id: u32,
) -> Result<(), String> {
    let is_search_get = request.method() == Method::GET && request.uri().path() == "/api/v1/search";
    let cancel_flag = is_search_get.then(SearchCancelFlag::new);
    if is_search_get {
        record_stream_event(stream_id, "search_accepted", None);
    }

    let (parts, recv) = request.into_parts();
    let body = h2_request_body(recv);
    let mut axum_request = Request::from_parts(parts, body);
    if let Some(flag) = &cancel_flag {
        axum_request
            .extensions_mut()
            .insert(H2SearchCancelContext { flag: flag.clone() });
    }
    let mut handler = Box::pin(app.oneshot(axum_request));

    if let Some(flag) = cancel_flag {
        // Poll the handler first so a response that is already ready wins over
        // a simultaneous reset (late reset must not rewrite a completed
        // request). Only an explicit RST_STREAM(CANCEL) for this stream arms
        // the existing cooperative cancellation flag; an h2 connection error
        // (TCP EOF/FIN/GOAWAY/reset connection) or any other reset reason is
        // not treated as cancellation.
        let outcome = std::future::poll_fn(|cx| {
            if let Poll::Ready(result) = handler.as_mut().poll(cx) {
                return Poll::Ready(HandlerPoll::Complete(result));
            }
            match respond.poll_reset(cx) {
                Poll::Ready(reset) => Poll::Ready(HandlerPoll::Reset(reset)),
                Poll::Pending => Poll::Pending,
            }
        })
        .await;
        match outcome {
            HandlerPoll::Complete(Ok(response)) => {
                record_stream_event(stream_id, "search_completed", None);
                send_axum_response(respond, response).await?;
                Ok(())
            }
            HandlerPoll::Complete(Err(never)) => match never {},
            HandlerPoll::Reset(Ok(Reason::CANCEL)) => {
                record_stream_event(stream_id, "stream_reset_cancel", Some("CANCEL".to_string()));
                flag.cancel();
                // Dropping the handler future is the existing cooperative
                // ownership boundary: queued wait drops count only as
                // queue_cancelled, admitted-before-start exits through
                // search_cancelled_before_start, and a running worker stops at
                // its next checkpoint with the flag already set. The blocking
                // worker is never aborted, and the lease/store/permit remain
                // owned by #173/#179 recovery paths.
                drop(handler);
                Ok(())
            }
            HandlerPoll::Reset(Ok(other_reason)) => {
                record_stream_event(
                    stream_id,
                    "stream_reset_other_not_cancelled",
                    Some(format!("{other_reason:?}")),
                );
                // Non-CANCEL per-stream reset: never arm search cancellation;
                // let the existing handler finish normally so its metrics and
                // resource cleanup are unchanged, and do not fabricate a
                // response for the reset stream.
                let _ = handler.await;
                Ok(())
            }
            HandlerPoll::Reset(Err(connection_error)) => {
                record_stream_event(
                    stream_id,
                    if connection_error.is_go_away() {
                        "connection_goaway_not_cancelled"
                    } else {
                        "connection_error_not_cancelled"
                    },
                    Some(format!("go_away={}", connection_error.is_go_away())),
                );
                // Connection-level EOF/FIN/SHUT_WR/GOAWAY/reset is not an
                // explicit per-stream CANCEL. Do not cancel; let the handler
                // finish and handle its normal cleanup.
                let _ = handler.await;
                Ok(())
            }
        }
    } else {
        match handler.await {
            Ok(response) => send_axum_response(respond, response).await,
            Err(never) => match never {},
        }
    }
}

fn h2_request_body(mut recv: RecvStream) -> Body {
    let stream = futures_util::stream::poll_fn(move |cx| match recv.poll_data(cx) {
        Poll::Pending => Poll::Pending,
        Poll::Ready(None) => Poll::Ready(None),
        Poll::Ready(Some(Ok(data))) => {
            let len = data.len();
            if let Err(error) = recv.flow_control().release_capacity(len) {
                return Poll::Ready(Some(Err(std::io::Error::other(error))));
            }
            Poll::Ready(Some(Ok::<Bytes, std::io::Error>(data)))
        }
        Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(std::io::Error::other(error)))),
    });
    Body::from_stream(stream)
}

async fn send_data_with_capacity(
    send: &mut h2::SendStream<Bytes>,
    mut data: Bytes,
    end_of_stream: bool,
) -> Result<(), String> {
    if data.is_empty() {
        return send
            .send_data(Bytes::new(), end_of_stream)
            .map_err(|error| error.to_string());
    }
    while !data.is_empty() {
        let capacity = send.capacity();
        if capacity == 0 {
            send.reserve_capacity(data.len());
            let wait_for_capacity = std::future::poll_fn(|cx| send.poll_capacity(cx));
            match tokio::time::timeout(RESPONSE_WRITE_IDLE_TIMEOUT, wait_for_capacity).await {
                Ok(Some(Ok(_))) => continue,
                Ok(Some(Err(error))) => return Err(error.to_string()),
                Ok(None) => return Err("HTTP/2 send stream closed".to_string()),
                Err(_) => {
                    let stream_id = send.stream_id().as_u32();
                    record_stream_event(
                        stream_id,
                        "response_write_idle_timeout",
                        Some(format!(
                            "idle_ms={}",
                            RESPONSE_WRITE_IDLE_TIMEOUT.as_millis()
                        )),
                    );
                    // Close/drop the stuck response stream; NOT CANCEL and not
                    // a search cancellation. The stream task then releases its
                    // transport slot without aborting any blocking worker.
                    send.send_reset(Reason::INTERNAL_ERROR);
                    return Err("HTTP/2 response write idle timeout".to_string());
                }
            }
        }
        let chunk_len = capacity.min(data.len());
        let chunk = data.split_to(chunk_len);
        let end = end_of_stream && data.is_empty();
        send.send_data(chunk, end)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

async fn send_axum_response(
    mut respond: SendResponse<Bytes>,
    response: Response<Body>,
) -> Result<(), String> {
    let (parts, body) = response.into_parts();
    let mut head = Response::from_parts(parts, ());
    {
        let headers = head.headers_mut();
        for name in [
            "connection",
            "keep-alive",
            "proxy-connection",
            "transfer-encoding",
            "upgrade",
        ] {
            headers.remove(name);
        }
    }
    let mut send = respond
        .send_response(head, false)
        .map_err(|error| error.to_string())?;
    let mut body_stream = body.into_data_stream();
    while let Some(chunk) = body_stream.next().await {
        match chunk {
            Ok(data) => send_data_with_capacity(&mut send, data, false).await?,
            Err(_) => {
                send.send_reset(Reason::INTERNAL_ERROR);
                return Err("response body error".to_string());
            }
        }
    }
    send_data_with_capacity(&mut send, Bytes::new(), true).await
}

#[cfg(test)]
pub(crate) use test_observation::{clear as clear_events, snapshot as events_snapshot};

#[cfg(test)]
fn record_stream_event(stream_id: u32, kind: &'static str, detail: Option<String>) {
    test_observation::record(stream_id, kind, detail);
}

#[cfg(not(test))]
#[inline]
fn record_stream_event(_stream_id: u32, _kind: &'static str, _detail: Option<String>) {}

#[cfg(test)]
pub(crate) mod test_observation {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Mutex, OnceLock};

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct StreamEvent {
        pub(crate) stream_id: u32,
        pub(crate) kind: &'static str,
        pub(crate) detail: Option<String>,
    }

    fn events_slot() -> &'static Mutex<Vec<StreamEvent>> {
        static EVENTS: OnceLock<Mutex<Vec<StreamEvent>>> = OnceLock::new();
        EVENTS.get_or_init(|| Mutex::new(Vec::new()))
    }

    static ACTIVE_CONNECTION_SLOTS: AtomicUsize = AtomicUsize::new(0);
    static ACTIVE_STREAM_SLOTS: AtomicUsize = AtomicUsize::new(0);
    static CONNECTION_REJECTIONS: AtomicUsize = AtomicUsize::new(0);
    static STREAM_REJECTIONS: AtomicUsize = AtomicUsize::new(0);
    static WRITE_IDLE_TIMEOUTS: AtomicUsize = AtomicUsize::new(0);
    static RETAINED_STREAM_TASKS: AtomicUsize = AtomicUsize::new(0);
    static RETAINED_STREAM_TASKS_PEAK: AtomicUsize = AtomicUsize::new(0);

    pub(crate) fn clear() {
        events_slot().lock().unwrap().clear();
    }

    pub(crate) fn record(stream_id: u32, kind: &'static str, detail: Option<String>) {
        match kind {
            "connection_slot_acquired" => {
                ACTIVE_CONNECTION_SLOTS.fetch_add(1, Ordering::SeqCst);
            }
            "connection_slot_released" => {
                let _ = ACTIVE_CONNECTION_SLOTS.try_update(
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                    |value| Some(value.saturating_sub(1)),
                );
            }
            "stream_slot_acquired" => {
                ACTIVE_STREAM_SLOTS.fetch_add(1, Ordering::SeqCst);
            }
            "stream_slot_released" => {
                let _ =
                    ACTIVE_STREAM_SLOTS.try_update(Ordering::SeqCst, Ordering::SeqCst, |value| {
                        Some(value.saturating_sub(1))
                    });
            }
            "connection_rejected_limit" => {
                CONNECTION_REJECTIONS.fetch_add(1, Ordering::SeqCst);
            }
            "stream_rejected_limit" => {
                STREAM_REJECTIONS.fetch_add(1, Ordering::SeqCst);
            }
            "response_write_idle_timeout" => {
                WRITE_IDLE_TIMEOUTS.fetch_add(1, Ordering::SeqCst);
            }
            _ => {}
        }
        events_slot().lock().unwrap().push(StreamEvent {
            stream_id,
            kind,
            detail,
        });
    }

    pub(crate) fn snapshot() -> Vec<StreamEvent> {
        events_slot().lock().unwrap().clone()
    }

    pub(crate) fn active_connection_slots() -> usize {
        ACTIVE_CONNECTION_SLOTS.load(Ordering::SeqCst)
    }

    pub(crate) fn active_stream_slots() -> usize {
        ACTIVE_STREAM_SLOTS.load(Ordering::SeqCst)
    }

    pub(crate) fn connection_rejections() -> usize {
        CONNECTION_REJECTIONS.load(Ordering::SeqCst)
    }

    pub(crate) fn stream_rejections() -> usize {
        STREAM_REJECTIONS.load(Ordering::SeqCst)
    }

    pub(crate) fn write_idle_timeouts() -> usize {
        WRITE_IDLE_TIMEOUTS.load(Ordering::SeqCst)
    }

    pub(crate) fn observe_stream_task_set_len(len: usize) {
        RETAINED_STREAM_TASKS.store(len, Ordering::SeqCst);
        RETAINED_STREAM_TASKS_PEAK.fetch_max(len, Ordering::SeqCst);
    }

    pub(crate) fn stream_task_set_len() -> usize {
        RETAINED_STREAM_TASKS.load(Ordering::SeqCst)
    }

    pub(crate) fn stream_task_set_peak() -> usize {
        RETAINED_STREAM_TASKS_PEAK.load(Ordering::SeqCst)
    }

    pub(crate) fn reset_stream_task_set_metrics() {
        RETAINED_STREAM_TASKS.store(0, Ordering::SeqCst);
        RETAINED_STREAM_TASKS_PEAK.store(0, Ordering::SeqCst);
    }
}
