mod resp;
mod sse;

use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::get,
    Router,
};
use futures_util::stream;
use std::{convert::Infallible, sync::Arc, time::Duration};

use crate::resp::{RedisAddr, RedisClient};
use crate::sse::Hub;

struct AppState {
    redis: RedisClient,
    hub: Hub,
}

#[tokio::main]
async fn main() {
    let redis_url =
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379/0".to_owned());
    let listen_addr =
        std::env::var("LISTEN_ADDR").unwrap_or_else(|_| "0.0.0.0:9000".to_owned());

    let state = Arc::new(AppState {
        redis: RedisClient::new(RedisAddr::parse(&redis_url)),
        hub: Hub::default(),
    });

    // Bridge Redis pub/sub ("b/<chan>/<push_id>") into local SSE broadcast channels.
    let sub_state = Arc::clone(&state);
    tokio::spawn(async move {
        sub_state
            .redis
            .psubscribe_loop("b/*", |channel, payload| {
                let mut parts = channel.splitn(3, '/');
                let _prefix = parts.next();
                if let (Some(chan), Some(push_id)) = (parts.next(), parts.next()) {
                    let hub = sub_state.hub.clone();
                    let chan = chan.to_owned();
                    let push_id = push_id.to_owned();
                    tokio::spawn(async move {
                        hub.publish(&chan, push_id, payload).await;
                    });
                }
            })
            .await;
    });

    let app = Router::new()
        .route("/", get(health).head(health))
        .route("/b/", get(health).head(health))
        // Accept both /b/{chan} (Nginx pass-through) and /{chan} (prefix-stripped proxies).
        .route("/b/{chan}", get(sse_stream))
        .route("/{chan}", get(sse_stream))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&listen_addr)
        .await
        .expect("failed to bind listen address");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("server error");
}

async fn health() -> StatusCode {
    StatusCode::OK
}

async fn sse_stream(
    State(state): State<Arc<AppState>>,
    Path(chan): Path<String>,
    headers: HeaderMap,
) -> Response {
    let last_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let (replay, rx) = state.hub.subscribe(&chan, last_id.as_deref()).await;

    let replay_stream = stream::iter(replay.into_iter().map(|ev| {
        Ok::<Event, Infallible>(Event::default().id(ev.id).data(ev.data))
    }));

    let live_stream = tokio_stream::StreamExt::filter_map(
        tokio_stream::wrappers::BroadcastStream::new(rx),
        |res| match res {
            Ok(ev) => Some(Ok::<Event, Infallible>(
                Event::default().id(ev.id).data(ev.data),
            )),
            // Slow consumers drop lagged frames; Last-Event-ID handles recovery on reconnect.
            Err(_) => None,
        },
    );

    let combined = futures_util::StreamExt::chain(replay_stream, live_stream);
    let sse = Sse::new(combined).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(25))
            .text("keepalive"),
    );

    let mut resp = sse.into_response();
    // Tell Nginx not to buffer SSE chunks.
    resp.headers_mut().insert(
        header::HeaderName::from_static("x-accel-buffering"),
        header::HeaderValue::from_static("no"),
    );
    resp
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
