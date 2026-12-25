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
use h2::server::{handshake, SendResponse};
use h2::{Reason, RecvStream};
use std::future::Future;
use std::task::Poll;
use tokio::net::{TcpListener, TcpStream};
use tower::ServiceExt;

use crate::SearchCancelFlag;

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
    loop {
        let (socket, _peer) = listener.accept().await?;
        let app = app.clone();
        tokio::spawn(async move {
            let _ = handle_connection(socket, app).await;
        });
    }
}

async fn handle_connection(socket: TcpStream, app: Router) -> Result<(), h2::Error> {
    let mut connection = handshake(socket).await?;
    while let Some(accepted) = connection.accept().await {
        match accepted {
            Ok((request, respond)) => {
                let app = app.clone();
                tokio::spawn(async move {
                    let _ = handle_stream(app, request, respond).await;
                });
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

enum HandlerPoll {
    Complete(Result<Response<Body>, std::convert::Infallible>),
    Reset(Result<Reason, h2::Error>),
}

async fn handle_stream(
    app: Router,
    request: Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
) -> Result<(), String> {
    let is_search_get = request.method() == Method::GET && request.uri().path() == "/api/v1/search";
    let cancel_flag = is_search_get.then(SearchCancelFlag::new);
    let stream_id = respond.stream_id().as_u32();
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
            match std::future::poll_fn(|cx| send.poll_capacity(cx)).await {
                Some(Ok(_)) => continue,
                Some(Err(error)) => return Err(error.to_string()),
                None => return Err("HTTP/2 send stream closed".to_string()),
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

    pub(crate) fn clear() {
        events_slot().lock().unwrap().clear();
    }

    pub(crate) fn record(stream_id: u32, kind: &'static str, detail: Option<String>) {
        events_slot().lock().unwrap().push(StreamEvent {
            stream_id,
            kind,
            detail,
        });
    }

    pub(crate) fn snapshot() -> Vec<StreamEvent> {
        events_slot().lock().unwrap().clone()
    }
}
