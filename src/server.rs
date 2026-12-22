use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::ServeDir;

use crate::error::ClipError;
use crate::fetch::build_client;
use crate::pipeline::{self, display_path, preview_url, ClipOutput};
use crate::store::{self, ClipRecord};

pub struct AppState {
    pub output: PathBuf,
    pub origin: String,
    pub addr: String,
    pub client: reqwest::Client,
    pub lock: Mutex<()>,
    pub close_wechat_tab: AtomicBool,
    pub auto_clip_enabled: AtomicBool,
    pub popout_enabled: AtomicBool,
    /// 同一时间只允许一个微信 UI 自动化线程操作标签/剪贴板。
    pub ui_busy: AtomicBool,
    /// 托盘退出时通知后台线程收尾。
    pub shutdown: AtomicBool,
    pub popout_state_path: PathBuf,
}

fn auto_clip_default() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct SettingsData {
    #[serde(default)]
    close_wechat_tab: bool,
    #[serde(default = "auto_clip_default")]
    auto_clip_enabled: bool,
    #[serde(default)]
    popout_enabled: bool,
}

impl Default for SettingsData {
    fn default() -> Self {
        Self {
            close_wechat_tab: false,
            auto_clip_enabled: true,
            popout_enabled: false,
        }
    }
}

impl AppState {
    pub fn settings_data(&self) -> SettingsData {
        SettingsData {
            close_wechat_tab: self.close_wechat_tab.load(Ordering::Relaxed),
            auto_clip_enabled: self.auto_clip_enabled.load(Ordering::Relaxed),
            popout_enabled: self.popout_enabled.load(Ordering::Relaxed),
        }
    }

    /// 托盘菜单和 HTTP 设置共用同一个 settings.json；同步写一个很小的文件。
    pub fn persist_settings(&self, auto_clip: bool, popout: bool) -> Result<(), String> {
        let data = SettingsData {
            auto_clip_enabled: auto_clip,
            popout_enabled: popout,
            ..self.settings_data()
        };
        write_settings(&self.output, &data)?;
        self.auto_clip_enabled.store(auto_clip, Ordering::Relaxed);
        self.popout_enabled.store(popout, Ordering::Relaxed);
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
struct SettingsPatch {
    close_wechat_tab: Option<bool>,
    auto_clip_enabled: Option<bool>,
    popout_enabled: Option<bool>,
}

#[derive(Deserialize)]
struct ClipRequest {
    url: String,
    html: Option<String>,
    #[serde(default)]
    force: bool,
}

#[derive(Serialize)]
struct ClipResponse {
    ok: bool,
    status: String,
    message: String,
    title: String,
    account: String,
    dir: String,
    markdown: String,
    preview_path: String,
    preview_url: String,
    source_url: String,
    image_count: usize,
    image_failed: usize,
    need_html: bool,
}

#[derive(Serialize)]
struct ClipList {
    clips: Vec<ClipListItem>,
}

#[derive(Serialize)]
struct ClipListItem {
    title: String,
    account: String,
    author: String,
    published: String,
    saved_at: String,
    dir: String,
    source_url: String,
    image_count: usize,
    image_failed: usize,
    markdown: String,
    preview_url: String,
}

pub async fn serve(
    addr: &str,
    output: PathBuf,
    origin: String,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), std::io::Error> {
    let state = prepare_state(&output, origin, addr)?;
    serve_state(state, addr, shutdown).await
}

pub fn prepare_state(
    output: &Path,
    origin: String,
    addr: &str,
) -> Result<Arc<AppState>, std::io::Error> {
    std::fs::create_dir_all(output)?;
    let settings = read_settings(output);
    Ok(Arc::new(AppState {
        close_wechat_tab: AtomicBool::new(settings.close_wechat_tab),
        auto_clip_enabled: AtomicBool::new(settings.auto_clip_enabled),
        popout_enabled: AtomicBool::new(settings.popout_enabled),
        output: output.to_path_buf(),
        origin,
        addr: addr.to_string(),
        client: build_client(),
        lock: Mutex::new(()),
        ui_busy: AtomicBool::new(false),
        shutdown: AtomicBool::new(false),
        popout_state_path: default_popout_state_path(output),
    }))
}

fn default_popout_state_path(output: &Path) -> PathBuf {
    if let Some(path) = std::env::var_os("WXCLIP_POPOUT_STATE") {
        return PathBuf::from(path);
    }
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(base)
            .join("wx-clipper")
            .join("wechat-popout-state.json");
    }
    output.join(".wechat-popout-state.json")
}

pub async fn serve_state(
    state: Arc<AppState>,
    addr: &str,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), std::io::Error> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    serve_listener(state, listener, shutdown).await
}

pub async fn serve_listener(
    state: Arc<AppState>,
    listener: tokio::net::TcpListener,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), std::io::Error> {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods(Any)
        .allow_headers(Any);
    let app = Router::new()
        .route("/", get(home))
        .route("/health", get(health))
        .route("/wx-clipper.user.js", get(userscript))
        .route("/api/clip", post(clip))
        .route("/api/clips", get(list_clips))
        .route("/api/settings", get(get_settings).post(set_settings))
        .nest_service("/files", ServeDir::new(state.output.clone()))
        .layer(DefaultBodyLimit::max(20 * 1024 * 1024))
        .layer(cors);
    #[cfg(windows)]
    crate::wechat_watch::start(state.clone());
    #[cfg(windows)]
    crate::popout::start(state.clone());
    let app = app.with_state(state);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

async fn home() -> Html<&'static str> {
    Html(include_str!("../static/index.html"))
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION")
    }))
}

async fn userscript(State(state): State<Arc<AppState>>) -> Response {
    let body = include_str!("../userscript/wx-clipper.user.js")
        .replace("http://127.0.0.1:17331", &state.origin);
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "inline; filename=\"wx-clipper.user.js\"",
            ),
        ],
        body,
    )
        .into_response()
}

async fn clip(State(state): State<Arc<AppState>>, Json(req): Json<ClipRequest>) -> Response {
    let _guard = state.lock.lock().await;
    match pipeline::clip_article(&state.client, &state.output, &req.url, req.html, req.force).await
    {
        Ok(output) => (StatusCode::OK, Json(ClipResponse::from_output(output))).into_response(),
        Err(err) => {
            let status = match &err {
                ClipError::BadUrl => StatusCode::BAD_REQUEST,
                ClipError::Blocked => StatusCode::CONFLICT,
                ClipError::Empty => StatusCode::UNPROCESSABLE_ENTITY,
                ClipError::Fetch(_) => StatusCode::BAD_GATEWAY,
                ClipError::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (status, Json(ClipResponse::from_error(&err))).into_response()
        }
    }
}

async fn get_settings(State(state): State<Arc<AppState>>) -> Json<SettingsData> {
    Json(state.settings_data())
}

async fn set_settings(
    State(state): State<Arc<AppState>>,
    Json(patch): Json<SettingsPatch>,
) -> Response {
    let current = state.settings_data();
    let next = SettingsData {
        close_wechat_tab: patch.close_wechat_tab.unwrap_or(current.close_wechat_tab),
        auto_clip_enabled: patch.auto_clip_enabled.unwrap_or(current.auto_clip_enabled),
        popout_enabled: patch.popout_enabled.unwrap_or(current.popout_enabled),
    };
    if let Err(err) = write_settings(&state.output, &next) {
        return (StatusCode::INTERNAL_SERVER_ERROR, err).into_response();
    }
    state
        .close_wechat_tab
        .store(next.close_wechat_tab, Ordering::Relaxed);
    state
        .auto_clip_enabled
        .store(next.auto_clip_enabled, Ordering::Relaxed);
    state
        .popout_enabled
        .store(next.popout_enabled, Ordering::Relaxed);
    #[cfg(windows)]
    crate::tray::notify_changed();
    Json(next).into_response()
}

fn settings_path(output: &Path) -> PathBuf {
    output.join("settings.json")
}

fn read_settings(output: &Path) -> SettingsData {
    std::fs::read_to_string(settings_path(output))
        .ok()
        .and_then(|text| serde_json::from_str::<SettingsData>(&text).ok())
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) fn close_wechat_tab_from_json(text: &str) -> bool {
    serde_json::from_str::<SettingsData>(text)
        .map(|body| body.close_wechat_tab)
        .unwrap_or(false)
}

fn write_settings(output: &Path, data: &SettingsData) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(data).map_err(|err| err.to_string())?;
    std::fs::write(settings_path(output), bytes).map_err(|err| err.to_string())
}

async fn list_clips(State(state): State<Arc<AppState>>) -> Response {
    match store::list_records(&state.output).await {
        Ok(records) => {
            let output = state.output.clone();
            let clips = records
                .into_iter()
                .map(|record| ClipListItem::from_record(&output, record))
                .collect();
            Json(ClipList { clips }).into_response()
        }
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response(),
    }
}

impl ClipResponse {
    fn from_output(output: ClipOutput) -> Self {
        Self {
            ok: true,
            status: output.status.into(),
            message: output.message,
            title: output.title,
            account: output.account,
            dir: output.dir,
            markdown: output.markdown_path,
            preview_path: output.preview_path,
            preview_url: output.preview_url,
            source_url: output.source_url,
            image_count: output.image_count,
            image_failed: output.image_failed,
            need_html: false,
        }
    }

    fn from_error(err: &ClipError) -> Self {
        Self {
            ok: false,
            status: err.status_code().into(),
            message: err.to_string(),
            title: String::new(),
            account: String::new(),
            dir: String::new(),
            markdown: String::new(),
            preview_path: String::new(),
            preview_url: String::new(),
            source_url: String::new(),
            image_count: 0,
            image_failed: 0,
            need_html: err.need_html(),
        }
    }
}

impl ClipListItem {
    fn from_record(output: &std::path::Path, record: ClipRecord) -> Self {
        Self {
            markdown: display_path(&output.join(&record.dir).join("article.md")),
            preview_url: preview_url(&record.dir),
            title: record.title,
            account: record.account,
            author: record.author,
            published: record.published,
            saved_at: record.saved_at,
            dir: record.dir,
            source_url: record.source_url,
            image_count: record.image_count,
            image_failed: record.image_failed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::close_wechat_tab_from_json;

    #[test]
    fn missing_settings_keep_wechat_tab_open() {
        assert!(!close_wechat_tab_from_json(""));
        assert!(!close_wechat_tab_from_json("{}"));
        assert!(!close_wechat_tab_from_json("not json"));
    }

    #[test]
    fn settings_remember_closing_the_wechat_tab() {
        assert!(close_wechat_tab_from_json(r#"{"close_wechat_tab":true}"#));
        assert!(!close_wechat_tab_from_json(r#"{"close_wechat_tab":false}"#));
    }
}
