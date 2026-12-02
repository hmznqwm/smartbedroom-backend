mod db;
mod gsheet;
mod models;

use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Notify;
use tower_http::{
    cors::{Any, CorsLayer},
    trace::TraceLayer,
};
use tracing::{info, warn};

use crate::{
    db::AppDb,
    gsheet::{push_row_to_google_sheet, GsheetSinkConfig},
    models::{is_allowed_command, EnqueueCommandRequest, TelemetryPayload},
};

#[derive(Clone)]
struct AppState {
    db: AppDb,
    http_client: reqwest::Client,
    gsheet: GsheetSinkConfig,
    gsheet_notify: Arc<Notify>,
    api_key: Option<String>,
}

#[derive(Deserialize)]
struct HistoryQuery {
    #[serde(default = "default_history_limit")]
    limit: i64,
}

fn default_history_limit() -> i64 {
    100
}

fn check_auth(headers: &HeaderMap, expected_key: Option<&str>) -> Result<(), StatusCode> {
    let Some(expected) = expected_key.filter(|k| !k.is_empty()) else {
        return Ok(());
    };
    let supplied = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .or_else(|| {
            headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
        });
    if supplied == Some(expected) {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

async fn health(State(state): State<AppState>) -> impl IntoResponse {
    Json(json!({
        "ok": true,
        "service": "smartbedroom-backend",
        "gsheet_mode": state.gsheet.mode_name(),
    }))
}

async fn post_telemetry(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(payload): Json<TelemetryPayload>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&headers, state.api_key.as_deref()) {
        return (code, Json(json!({"ok": false, "error": "unauthorized"}))).into_response();
    }

    let now = Utc::now();
    if let Err(e) = state.db.save_latest_telemetry(&payload, now).await {
        warn!("Failed to save latest telemetry: {e}");
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"ok": false, "error": "db_error"})),
        )
            .into_response();
    }

    match state.db.maybe_record_history(&payload, now).await {
        Ok(Some(_)) => {
            state.gsheet_notify.notify_one();
        }
        Ok(None) => {}
        Err(e) => warn!("Failed to record history: {e}"),
    }

    let commands = state.db.pop_pending_commands(10).await.unwrap_or_default();

    Json(json!({
        "ok": true,
        "commands": commands,
    }))
    .into_response()
}

async fn get_latest_telemetry(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&headers, state.api_key.as_deref()) {
        return (code, Json(json!({"ok": false, "error": "unauthorized"}))).into_response();
    }

    let now = Utc::now();
    match state.db.get_latest_telemetry(now).await {
        Ok(Some((payload, updated_at, online))) => {
            let mut val = serde_json::to_value(&payload).unwrap_or_else(|_| json!({}));
            if let Some(obj) = val.as_object_mut() {
                obj.insert("valid".to_string(), json!(online && payload.valid));
                obj.insert("online".to_string(), json!(online));
                obj.insert(
                    "server_timestamp".to_string(),
                    json!(updated_at.to_rfc3339()),
                );
            }
            Json(val).into_response()
        }
        Ok(None) => Json(json!({
            "valid": false,
            "online": false,
            "status": "Menunggu data dari ESP32..."
        }))
        .into_response(),
        Err(e) => {
            warn!("Failed to load latest telemetry: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"valid": false, "online": false, "error": "db_error"})),
            )
                .into_response()
        }
    }
}

async fn get_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<HistoryQuery>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&headers, state.api_key.as_deref()) {
        return (code, Json(json!({"ok": false, "error": "unauthorized"}))).into_response();
    }

    match state.db.list_history(query.limit).await {
        Ok(records) => Json(json!({
            "ok": true,
            "records": records,
        }))
        .into_response(),
        Err(e) => {
            warn!("Failed to list history: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": "db_error"})),
            )
                .into_response()
        }
    }
}

async fn delete_history(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&headers, state.api_key.as_deref()) {
        return (code, Json(json!({"ok": false, "error": "unauthorized"}))).into_response();
    }

    match state.db.clear_history().await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => {
            warn!("Failed to clear history: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": "db_error"})),
            )
                .into_response()
        }
    }
}

async fn post_command(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EnqueueCommandRequest>,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&headers, state.api_key.as_deref()) {
        return (code, Json(json!({"ok": false, "error": "unauthorized"}))).into_response();
    }

    if !is_allowed_command(&req.action) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "unsupported_command"})),
        )
            .into_response();
    }

    match state.db.enqueue_command(&req.action, Utc::now()).await {
        Ok(id) => Json(json!({
            "ok": true,
            "queued_id": id,
            "action": req.action.trim(),
        }))
        .into_response(),
        Err(e) => {
            warn!("Failed to enqueue command: {e}");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"ok": false, "error": "db_error"})),
            )
                .into_response()
        }
    }
}

async fn flush_gsheet_once(state: &AppState) -> usize {
    if matches!(state.gsheet, GsheetSinkConfig::Disabled) {
        return 0;
    }
    let pending = match state.db.pending_gsheet_rows(20).await {
        Ok(rows) => rows,
        Err(e) => {
            warn!("Failed to query pending gsheet rows: {e}");
            return 0;
        }
    };

    let mut sent = 0;
    for (id, row) in pending {
        match push_row_to_google_sheet(&state.http_client, &state.gsheet, &row).await {
            Ok(()) => {
                if let Err(e) = state.db.mark_gsheet_synced(id).await {
                    warn!("Failed to mark row {id} synced: {e}");
                } else {
                    sent += 1;
                }
            }
            Err(err) => {
                warn!("Google Sheet sync error for row {id}: {err}");
                break;
            }
        }
    }
    sent
}

async fn post_gsheet_flush(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(code) = check_auth(&headers, state.api_key.as_deref()) {
        return (code, Json(json!({"ok": false, "error": "unauthorized"}))).into_response();
    }
    let synced = flush_gsheet_once(&state).await;
    Json(json!({
        "ok": true,
        "synced": synced,
        "mode": state.gsheet.mode_name(),
    }))
    .into_response()
}

fn spawn_gsheet_worker(state: AppState, interval_secs: u64) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs.max(10)));
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = state.gsheet_notify.notified() => {}
            }
            let synced = flush_gsheet_once(&state).await;
            if synced > 0 {
                info!("Synced {synced} row(s) to Google Sheets");
            }
        }
    });
}

fn build_router(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);

    Router::new()
        .route("/health", get(health))
        .route("/api/telemetry", post(post_telemetry))
        .route("/api/telemetry/latest", get(get_latest_telemetry))
        .route("/api/history", get(get_history).delete(delete_history))
        .route("/api/commands", post(post_command))
        .route("/api/gsheet/flush", post(post_gsheet_flush))
        .layer(cors)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG")
                .unwrap_or_else(|_| "smartbedroom_backend=info,tower_http=info".to_string()),
        )
        .init();

    let database_url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "sqlite://smartbedroom.db?mode=rwc".to_string());
    let db = AppDb::connect(&database_url)
        .await
        .expect("Failed to connect SQLite database");

    let http_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .build()
        .expect("Failed to build reqwest client");

    let gsheet = GsheetSinkConfig::from_env();
    let api_key = std::env::var("API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let state = AppState {
        db,
        http_client,
        gsheet,
        gsheet_notify: Arc::new(Notify::new()),
        api_key,
    };

    let interval_secs = std::env::var("GSHEET_INTERVAL_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(60);
    spawn_gsheet_worker(state.clone(), interval_secs);

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8080);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    info!(
        "SmartBedroom Rust backend listening on http://{addr} (gsheet={})",
        state.gsheet.mode_name()
    );

    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind TCP listener");
    axum::serve(listener, build_router(state))
        .await
        .expect("Server exited unexpectedly");
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use serde_json::Value;
    use tokio::sync::Mutex;
    use tower::ServiceExt;

    async fn make_test_state(gsheet: GsheetSinkConfig, api_key: Option<String>) -> AppState {
        let db = AppDb::connect("sqlite::memory:").await.unwrap();
        let http_client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .no_proxy()
            .build()
            .unwrap();
        AppState {
            db,
            http_client,
            gsheet,
            gsheet_notify: Arc::new(Notify::new()),
            api_key,
        }
    }

    #[tokio::test]
    async fn telemetry_records_history_and_returns_queued_commands() {
        let state = make_test_state(GsheetSinkConfig::Disabled, None).await;
        let app = build_router(state);

        // 1. Mobile app queues a lamp command
        let cmd_req = Request::builder()
            .method("POST")
            .uri("/api/commands")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"action":"/lamp_on"}"#))
            .unwrap();
        let cmd_res = app.clone().oneshot(cmd_req).await.unwrap();
        assert_eq!(cmd_res.status(), StatusCode::OK);

        // 2. ESP32 posts telemetry and picks up queued command
        let tele_req = Request::builder()
            .method("POST")
            .uri("/api/telemetry")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{
                    "valid": true,
                    "dht_ok": true,
                    "temp": 24.5,
                    "hum": 46.0,
                    "motion_per_min": 0,
                    "sound_dba": 27.5,
                    "gas_ppm": 55.0,
                    "gas_raw": 410,
                    "sound_raw": 1400,
                    "pir_count": 2,
                    "relay": false,
                    "auto": true,
                    "lamp": false,
                    "preheating": false
                }"#,
            ))
            .unwrap();
        let tele_res = app.clone().oneshot(tele_req).await.unwrap();
        assert_eq!(tele_res.status(), StatusCode::OK);
        let tele_body = tele_res.into_body().collect().await.unwrap().to_bytes();
        let tele_json: Value = serde_json::from_slice(&tele_body).unwrap();
        assert_eq!(tele_json["ok"], true);
        assert_eq!(tele_json["commands"], json!(["/lamp_on"]));

        // 3. Mobile app reads latest telemetry and history
        let latest_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/telemetry/latest")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let latest_bytes = latest_res.into_body().collect().await.unwrap().to_bytes();
        let latest_json: Value = serde_json::from_slice(&latest_bytes).unwrap();
        assert_eq!(latest_json["valid"], true);
        assert_eq!(latest_json["online"], true);
        assert_eq!(latest_json["temp"], 24.5);

        let hist_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/history?limit=10")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let hist_bytes = hist_res.into_body().collect().await.unwrap().to_bytes();
        let hist_json: Value = serde_json::from_slice(&hist_bytes).unwrap();
        assert_eq!(hist_json["ok"], true);
        let records = hist_json["records"].as_array().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["status"], "Indeks tinggi");
        assert_eq!(records[0]["measurements"]["score"], 100.0);
    }

    #[tokio::test]
    async fn gsheet_flush_pushes_recorded_rows_to_apps_script_webhook() {
        let received_rows: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = received_rows.clone();

        let mock_app = Router::new().route(
            "/exec",
            post(move |Json(body): Json<Value>| {
                let captured = captured.clone();
                async move {
                    captured.lock().await.push(body);
                    Json(json!({"ok": true, "row": 2}))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock_app).await.unwrap();
        });

        let webhook_url = format!("http://{mock_addr}/exec");
        let state = make_test_state(
            GsheetSinkConfig::AppsScriptWebhook { webhook_url },
            None,
        )
        .await;
        let app = build_router(state.clone());

        let tele_req = Request::builder()
            .method("POST")
            .uri("/api/telemetry")
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{
                    "valid": true,
                    "dht_ok": true,
                    "temp": 25.0,
                    "hum": 49.0,
                    "motion_per_min": 1,
                    "sound_dba": 32.0,
                    "gas_ppm": 90.0,
                    "preheating": false
                }"#,
            ))
            .unwrap();
        app.clone().oneshot(tele_req).await.unwrap();

        let synced = flush_gsheet_once(&state).await;
        assert_eq!(synced, 1);

        let rows = received_rows.lock().await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["temp"], "25.0");
        assert_eq!(rows[0]["hum"], "49.0");
        assert_eq!(rows[0]["category"], "Indeks sedang");

        // Flushing again should skip already-synced rows
        assert_eq!(flush_gsheet_once(&state).await, 0);
    }

    #[tokio::test]
    async fn api_key_rejects_unauthenticated_requests_when_configured() {
        let state = make_test_state(
            GsheetSinkConfig::Disabled,
            Some("secret-room-key".to_string()),
        )
        .await;
        let app = build_router(state);

        let unauth_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/history")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth_res.status(), StatusCode::UNAUTHORIZED);

        let auth_res = app
            .oneshot(
                Request::builder()
                    .uri("/api/history")
                    .header("x-api-key", "secret-room-key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(auth_res.status(), StatusCode::OK);
    }
}
