#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use base64::Engine;
use bilibili_crawler_service::DouyinCommentCrawlerBackend;
use bilibilicrawler_desktop::backend::{
    migrate_legacy_install_outputs, DesktopBackend, DouyinSessionController, EventSink,
};
use bilibilicrawler_desktop::douyin::transport_adapter::DouyinWebviewTransport;
use bilibilicrawler_desktop::douyin::DouyinSessionCoordinator;
use bilibilicrawler_desktop::session_store::hide_file;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};

struct TauriEventSink {
    app: AppHandle,
}

impl EventSink for TauriEventSink {
    fn emit(&self, payload: Value) {
        if let Err(err) = self.app.emit_to("main", "sidecar-event", payload) {
            log::warn!("failed to emit sidecar-event: {err}");
        }
    }
}

struct BackendState {
    runtime: Option<tokio::runtime::Runtime>,
    backend: Result<DesktopBackend, String>,
    douyin: Arc<DouyinSessionCoordinator>,
}

impl BackendState {
    fn initialize(app: &AppHandle) -> Self {
        let sink: Arc<dyn EventSink> = Arc::new(TauriEventSink { app: app.clone() });
        let profile_dir = match douyin_webview_profile_dir() {
            Ok(dir) => dir,
            Err(err) => {
                log::warn!("failed to resolve douyin webview profile dir: {err}");
                std::env::temp_dir()
                    .join("com.local.bilibilicrawler")
                    .join("webview2")
                    .join("douyin")
                    .join("default")
            }
        };
        let douyin = Arc::new(DouyinSessionCoordinator::new(
            app.clone(),
            profile_dir,
            Arc::clone(&sink),
        ));

        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("bili-desktop-rt")
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                return Self {
                    runtime: None,
                    backend: Err(format!("无法启动异步运行时: {err}")),
                    douyin,
                };
            }
        };

        let douyin_backend = Arc::new(DouyinCommentCrawlerBackend::new(
            DouyinWebviewTransport::new(Arc::clone(&douyin)),
        ));
        let douyin_session: Arc<dyn DouyinSessionController> = Arc::clone(&douyin) as _;
        let mut builder = DesktopBackend::builder(sink, runtime.handle().clone())
            .douyin_backend(douyin_backend)
            .douyin_session(douyin_session);
        if let Ok(session_path) = bilibili_session_path() {
            builder = builder.bilibili_session_path(session_path);
        }
        let backend = builder
            .build()
            .map_err(|err| format!("初始化原生 Rust 后端引擎失败: {}", err.message));

        Self {
            runtime: Some(runtime),
            backend,
            douyin,
        }
    }

    fn douyin_coordinator(&self) -> Arc<DouyinSessionCoordinator> {
        Arc::clone(&self.douyin)
    }

    fn dispatch(&self, request: Value) -> Result<(), String> {
        match &self.backend {
            Ok(backend) => backend.dispatch(request),
            Err(err) => Err(err.clone()),
        }
    }

    fn backend_clone(&self) -> Result<DesktopBackend, String> {
        self.backend.clone()
    }

    fn shutdown(&self) {
        self.douyin.shutdown();
        if let Ok(backend) = &self.backend {
            backend.shutdown();
        }
    }
}

impl Drop for BackendState {
    fn drop(&mut self) {
        self.shutdown();
        // Drop the backend (closing its dispatcher channel) before shutting down Tokio.
        self.backend = Err("backend shut down".to_string());
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_background();
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UiConfig {
    theme: String,
    #[serde(default = "default_word_cloud_theme")]
    word_cloud_theme: String,
    background_path: String,
    background_opacity: f64,
    background_blur: bool,
    background_mode: String,
    background_version: Option<u64>,
    #[serde(default)]
    llm_base_url: String,
    #[serde(default)]
    llm_model: String,
    #[serde(default)]
    analysis_source: String,
    #[serde(default)]
    analysis_strategy: String,
    #[serde(default)]
    analysis_sample_size: u64,
    #[serde(default)]
    analysis_batch_size: u64,
    #[serde(default)]
    analysis_chart_keys: Vec<String>,
    #[serde(default)]
    analysis_custom_modules: Vec<CustomModule>,
}

/// A user-authored analysis angle. The id indexes results and historical
/// reports, so it is generated once by the UI and never rewritten here.
///
/// There is deliberately no `enabled` flag: `analysis_chart_keys` is the one
/// selection list, and a second source of truth could contradict it.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CustomModule {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    prompt: String,
}

fn default_word_cloud_theme() -> String {
    "auto".to_string()
}

fn normalize_word_cloud_theme(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "light" => "light".to_string(),
        "dark" => "dark".to_string(),
        _ => "auto".to_string(),
    }
}

fn default_ui_config() -> UiConfig {
    UiConfig {
        theme: "light".to_string(),
        word_cloud_theme: default_word_cloud_theme(),
        background_path: String::new(),
        background_opacity: 0.22,
        background_blur: true,
        background_mode: "cover".to_string(),
        background_version: None,
        llm_base_url: "https://api.openai.com/v1".to_string(),
        llm_model: String::new(),
        analysis_source: "all".to_string(),
        analysis_strategy: "sample".to_string(),
        analysis_sample_size: 300,
        analysis_batch_size: 80,
        analysis_chart_keys: default_analysis_chart_keys(),
        analysis_custom_modules: Vec::new(),
    }
}

fn ensure_main_window(window: &tauri::WebviewWindow) -> Result<(), String> {
    if window.label() != "main" {
        return Err("unauthorized window".into());
    }
    Ok(())
}

#[tauri::command]
fn read_ui_config(window: tauri::WebviewWindow) -> Result<UiConfig, String> {
    ensure_main_window(&window)?;
    read_ui_config_from_disk()
}

#[tauri::command]
fn write_ui_config(window: tauri::WebviewWindow, config: UiConfig) -> Result<UiConfig, String> {
    ensure_main_window(&window)?;
    let config = normalize_ui_config(config);
    save_ui_config(&config)?;
    Ok(config)
}

#[tauri::command]
fn set_background_from_path(
    window: tauri::WebviewWindow,
    source: String,
) -> Result<UiConfig, String> {
    ensure_main_window(&window)?;
    let source_path = PathBuf::from(source);
    if !source_path.is_file() {
        return Err("选择的背景图片不存在".to_string());
    }

    let ext = source_path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .ok_or_else(|| "背景图片缺少文件扩展名".to_string())?;
    if !matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp") {
        return Err("只支持 png、jpg、jpeg、webp、bmp 背景图片".to_string());
    }

    let background_dir = user_data_dir()?.join("backgrounds");
    fs::create_dir_all(&background_dir).map_err(|err| err.to_string())?;
    let target = background_dir.join(format!("background.{ext}"));
    if source_path != target {
        fs::copy(&source_path, &target).map_err(|err| err.to_string())?;
    }

    let mut config = read_ui_config_from_disk()?;
    config.background_path = target.to_string_lossy().to_string();
    config.background_mode = "cover".to_string();
    config.background_version = Some(background_version(&target)?);
    let config = normalize_ui_config(config);
    save_ui_config(&config)?;
    Ok(config)
}

#[tauri::command]
fn clear_background(window: tauri::WebviewWindow) -> Result<UiConfig, String> {
    ensure_main_window(&window)?;
    let mut config = read_ui_config_from_disk()?;
    config.background_path.clear();
    config.background_version = None;
    let config = normalize_ui_config(config);
    save_ui_config(&config)?;
    Ok(config)
}

#[tauri::command]
fn read_background_data_url(
    window: tauri::WebviewWindow,
    path: String,
) -> Result<String, String> {
    ensure_main_window(&window)?;
    let path = PathBuf::from(path);
    if !path.is_file() {
        return Err("背景图片文件不存在".to_string());
    }
    let mime = background_mime(&path)?;
    let bytes = fs::read(&path).map_err(|err| format!("读取背景图片失败: {err}"))?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{mime};base64,{encoded}"))
}

#[tauri::command]
fn send_sidecar_request(
    window: tauri::WebviewWindow,
    state: State<BackendState>,
    request: Value,
) -> Result<(), String> {
    ensure_main_window(&window)?;
    state.dispatch(request)
}

#[tauri::command]
async fn rerender_word_cloud(
    window: tauri::WebviewWindow,
    state: State<'_, BackendState>,
    word_cloud_theme: Option<String>,
    ui_theme: Option<String>,
) -> Result<Value, String> {
    ensure_main_window(&window)?;
    let backend = state.backend_clone()?;
    let (disk_wc_theme, disk_ui_theme) = match read_ui_config_from_disk() {
        Ok(cfg) => (Some(cfg.word_cloud_theme), Some(cfg.theme)),
        Err(_) => (None, None),
    };
    backend
        .rerender_word_cloud(
            word_cloud_theme.or(disk_wc_theme),
            ui_theme.or(disk_ui_theme),
        )
        .await
}

fn read_ui_config_from_disk() -> Result<UiConfig, String> {
    let path = ui_config_path()?;
    if !path.exists() {
        return Ok(default_ui_config());
    }

    let raw = fs::read_to_string(&path).map_err(|err| err.to_string())?;
    let config: UiConfig = serde_json::from_str(&raw).map_err(|err| err.to_string())?;
    Ok(normalize_ui_config(config))
}

fn save_ui_config(config: &UiConfig) -> Result<(), String> {
    let path = ui_config_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let raw = serde_json::to_string_pretty(config).map_err(|err| err.to_string())?;
    fs::write(path, raw).map_err(|err| err.to_string())
}

fn normalize_ui_config(mut config: UiConfig) -> UiConfig {
    if config.theme != "dark" {
        config.theme = "light".to_string();
    }
    config.word_cloud_theme = normalize_word_cloud_theme(&config.word_cloud_theme);
    if config.background_mode != "contain" {
        config.background_mode = "cover".to_string();
    }
    config.background_opacity = config.background_opacity.clamp(0.0, 1.0);
    if !config.background_path.is_empty() && !Path::new(&config.background_path).exists() {
        config.background_path.clear();
        config.background_version = None;
    }
    config.llm_base_url = config.llm_base_url.trim().trim_end_matches('/').to_string();
    if config.llm_base_url.is_empty() {
        config.llm_base_url = "https://api.openai.com/v1".to_string();
    }
    config.llm_model = config.llm_model.trim().to_string();
    if !matches!(config.analysis_source.as_str(), "comments" | "dynamics" | "all") {
        config.analysis_source = "all".to_string();
    }
    if !matches!(config.analysis_strategy.as_str(), "sample" | "full") {
        config.analysis_strategy = "sample".to_string();
    }
    if config.analysis_sample_size == 0 {
        config.analysis_sample_size = 300;
    }
    if config.analysis_batch_size == 0 {
        config.analysis_batch_size = 80;
    }
    config.analysis_sample_size = config.analysis_sample_size.clamp(20, 2000);
    config.analysis_batch_size = config.analysis_batch_size.clamp(20, 200);
    config.analysis_custom_modules = normalize_custom_modules(config.analysis_custom_modules);
    let custom_ids: Vec<String> = config
        .analysis_custom_modules
        .iter()
        .map(|item| item.id.clone())
        .collect();
    config.analysis_chart_keys = normalize_analysis_chart_keys(config.analysis_chart_keys, &custom_ids);
    config
}

const CUSTOM_MODULE_TITLE_LIMIT: usize = 24;
const CUSTOM_MODULE_PROMPT_LIMIT: usize = 500;
const CUSTOM_MODULE_SAVED_LIMIT: usize = 8;

fn is_custom_module_id(value: &str) -> bool {
    let rest = match value.strip_prefix("custom_") {
        Some(rest) => rest,
        None => return false,
    };
    rest.len() == 6 && rest.chars().all(|ch| ch.is_ascii_digit() || ('a'..='f').contains(&ch))
}

fn truncate_chars(value: &str, limit: usize) -> String {
    value.chars().take(limit).collect()
}

/// Drop entries that could not round-trip: a malformed id would orphan its
/// results, and an empty title or prompt has nothing to run.
fn normalize_custom_modules(modules: Vec<CustomModule>) -> Vec<CustomModule> {
    let mut normalized: Vec<CustomModule> = Vec::new();
    for module in modules {
        let id = module.id.trim().to_ascii_lowercase();
        if !is_custom_module_id(&id) || normalized.iter().any(|item| item.id == id) {
            continue;
        }
        let title = truncate_chars(module.title.trim(), CUSTOM_MODULE_TITLE_LIMIT);
        let prompt = truncate_chars(module.prompt.trim(), CUSTOM_MODULE_PROMPT_LIMIT);
        if title.is_empty() || prompt.is_empty() {
            continue;
        }
        normalized.push(CustomModule { id, title, prompt });
        if normalized.len() >= CUSTOM_MODULE_SAVED_LIMIT {
            break;
        }
    }
    normalized
}

fn default_analysis_chart_keys() -> Vec<String> {
    [
        "sentiment_distribution",
        "topic_ranking",
        "time_trend",
        "level_distribution",
        "region_map",
        "word_cloud",
        "deep_analysis",
    ]
    .iter()
    .map(|value| value.to_string())
    .collect()
}

fn normalize_analysis_chart_keys(keys: Vec<String>, custom_ids: &[String]) -> Vec<String> {
    let defaults = default_analysis_chart_keys();
    let mut normalized = Vec::new();
    for key in keys {
        // Custom ids pass only when the module still exists: a deleted module
        // must not keep a selection alive that nothing can render.
        let allowed = defaults.iter().any(|item| item == &key)
            || custom_ids.iter().any(|item| item == &key);
        if allowed && !normalized.iter().any(|item| item == &key) {
            normalized.push(key);
        }
    }
    if normalized.is_empty() {
        defaults
    } else {
        normalized
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Credentials {
    api_key: String,
}

fn credentials_path() -> Result<PathBuf, String> {
    Ok(user_data_dir()?.join("config").join("credentials.json"))
}

#[tauri::command]
fn read_llm_api_key(window: tauri::WebviewWindow) -> Result<String, String> {
    ensure_main_window(&window)?;
    let path = credentials_path()?;
    if !path.exists() {
        return Ok(String::new());
    }
    let raw = fs::read_to_string(&path).map_err(|err| err.to_string())?;
    let creds: Credentials = serde_json::from_str(&raw).map_err(|err| err.to_string())?;
    Ok(creds.api_key)
}

#[tauri::command]
fn write_llm_api_key(window: tauri::WebviewWindow, api_key: String) -> Result<(), String> {
    ensure_main_window(&window)?;
    let path = credentials_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let creds = Credentials {
        api_key: api_key.trim().to_string(),
    };
    let raw = serde_json::to_string(&creds).map_err(|err| err.to_string())?;
    fs::write(&path, raw).map_err(|err| err.to_string())?;
    // Hiding credentials is best effort, as before; saving them must still work.
    let _ = hide_file(&path);
    Ok(())
}

fn background_version(path: &Path) -> Result<u64, String> {
    let metadata = fs::metadata(path).map_err(|err| err.to_string())?;
    let modified = metadata.modified().map_err(|err| err.to_string())?;
    let millis = modified
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|err| err.to_string())?
        .as_millis();
    Ok(millis.min(u128::from(u64::MAX)) as u64)
}

fn background_mime(path: &Path) -> Result<&'static str, String> {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .ok_or_else(|| "背景图片缺少文件扩展名".to_string())?;
    match ext.as_str() {
        "png" => Ok("image/png"),
        "jpg" | "jpeg" => Ok("image/jpeg"),
        "webp" => Ok("image/webp"),
        "bmp" => Ok("image/bmp"),
        _ => Err("只支持 png、jpg、jpeg、webp、bmp 背景图片".to_string()),
    }
}

fn ui_config_path() -> Result<PathBuf, String> {
    Ok(user_data_dir()?.join("config").join("ui.json"))
}

fn user_data_dir() -> Result<PathBuf, String> {
    if cfg!(debug_assertions) {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        if let Some(repo_root) = manifest_dir.parent().and_then(|desktop| desktop.parent()) {
            return Ok(repo_root.join(".install-test").join("user-data"));
        }
    }

    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    let install_dir = exe
        .parent()
        .ok_or_else(|| "无法确定安装目录".to_string())?;
    Ok(install_dir.join("user-data"))
}

fn douyin_webview_profile_dir_from(
    is_debug: bool,
    local_app_data: Option<&Path>,
    user_data: Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    if !is_debug {
        if let Some(base) = local_app_data.filter(|path| !path.as_os_str().is_empty()) {
            return Ok(base
                .join("com.local.bilibilicrawler")
                .join("webview2")
                .join("douyin")
                .join("default"));
        }
    }
    Ok(user_data?
        .join("webview2")
        .join("douyin")
        .join("default"))
}

fn douyin_webview_profile_dir() -> Result<PathBuf, String> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    douyin_webview_profile_dir_from(
        cfg!(debug_assertions),
        local_app_data.as_deref(),
        user_data_dir(),
    )
}

fn bilibili_session_path_from(
    is_debug: bool,
    local_app_data: Option<&Path>,
    user_data: Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    if !is_debug {
        if let Some(base) = local_app_data.filter(|path| !path.as_os_str().is_empty()) {
            return Ok(base
                .join("com.local.bilibilicrawler")
                .join("session")
                .join("bilibili.bin"));
        }
    }
    Ok(user_data?.join("session").join("bilibili.bin"))
}

fn bilibili_session_path() -> Result<PathBuf, String> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    bilibili_session_path_from(
        cfg!(debug_assertions),
        local_app_data.as_deref(),
        user_data_dir(),
    )
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_log::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .setup(|app| {
            // Migrate any pre-v3.3 legacy PyInstaller outputs before starting the backend.
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(Path::to_path_buf));
            let resource_dir = app.path().resource_dir().ok();
            migrate_legacy_install_outputs(exe_dir.as_deref(), resource_dir.as_deref());

            let backend_state = BackendState::initialize(app.handle());
            app.manage(backend_state.douyin_coordinator());
            app.manage(backend_state);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            send_sidecar_request,
            rerender_word_cloud,
            read_ui_config,
            write_ui_config,
            set_background_from_path,
            clear_background,
            read_background_data_url,
            read_llm_api_key,
            write_llm_api_key
        ])
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::CloseRequested { api, .. } => match window.label() {
                "main" => {
                    if let Some(coordinator) = window.try_state::<Arc<DouyinSessionCoordinator>>() {
                        coordinator.shutdown();
                    }
                    if let Some(state) = window.try_state::<BackendState>() {
                        state.shutdown();
                    }
                }
                "douyin-session" => {
                    if let Some(coordinator) = window.try_state::<Arc<DouyinSessionCoordinator>>() {
                        if coordinator.should_hide_on_close() {
                            api.prevent_close();
                            if let Some(webview) = window.app_handle().get_webview_window("douyin-session") {
                                coordinator.handle_window_hidden(&webview);
                            }
                        } else {
                            coordinator.handle_window_closed();
                        }
                    }
                }
                _ => {}
            },
            tauri::WindowEvent::Destroyed if window.label() == "douyin-session" => {
                if let Some(coordinator) = window.try_state::<Arc<DouyinSessionCoordinator>>() {
                    coordinator.handle_window_closed();
                }
            }
            _ => {}
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn hides_unicode_credentials_without_changing_other_attributes() {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("凭据-{}-{unique}.json", std::process::id()));
        fs::write(&path, r#"{"api_key":"test-only"}"#).unwrap();
        let before = fs::metadata(&path).unwrap().file_attributes();
        hide_file(&path).unwrap();
        hide_file(&path).unwrap();
        let after = fs::metadata(&path).unwrap().file_attributes();
        let contents = fs::read_to_string(&path).unwrap();
        fs::remove_file(&path).unwrap();

        assert_ne!(after & FILE_ATTRIBUTE_HIDDEN, 0);
        assert_eq!(after & !FILE_ATTRIBUTE_HIDDEN, before & !FILE_ATTRIBUTE_HIDDEN);
        assert_eq!(contents, r#"{"api_key":"test-only"}"#);
    }

    fn module(id: &str, title: &str, prompt: &str) -> CustomModule {
        CustomModule {
            id: id.to_string(),
            title: title.to_string(),
            prompt: prompt.to_string(),
        }
    }

    #[test]
    fn custom_ids_survive_the_whitelist_round_trip() {
        let ids = vec!["custom_a1b2c3".to_string()];
        let keys = vec!["topic_ranking".to_string(), "custom_a1b2c3".to_string()];
        assert_eq!(normalize_analysis_chart_keys(keys.clone(), &ids), keys);
    }

    #[test]
    fn a_custom_id_without_its_module_is_dropped() {
        // Nothing can render a selection whose module is gone, so it must not
        // survive in the saved configuration.
        let keys = vec!["topic_ranking".to_string(), "custom_a1b2c3".to_string()];
        assert_eq!(
            normalize_analysis_chart_keys(keys, &[]),
            vec!["topic_ranking".to_string()]
        );
    }

    #[test]
    fn an_empty_selection_falls_back_to_built_ins_only() {
        let ids = vec!["custom_a1b2c3".to_string()];
        assert_eq!(
            normalize_analysis_chart_keys(Vec::new(), &ids),
            default_analysis_chart_keys()
        );
    }

    #[test]
    fn malformed_modules_are_dropped_rather_than_repaired() {
        let modules = vec![
            module("custom_A1B2C3", " 标题 ", " 提示 "),
            module("custom_zzzzzz", "标题", "提示"),
            module("custom_a1b2c", "标题", "提示"),
            module("deep_analysis", "标题", "提示"),
            module("custom_b2c3d4", "", "提示"),
            module("custom_c3d4e5", "标题", "  "),
        ];
        let normalized = normalize_custom_modules(modules);
        let ids: Vec<&str> = normalized.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, vec!["custom_a1b2c3"]);
        assert_eq!(normalized[0].title, "标题");
        assert_eq!(normalized[0].prompt, "提示");
    }

    #[test]
    fn an_unknown_enabled_field_is_ignored_rather_than_rejected() {
        // Configurations written before the flag was dropped must still load.
        let module: CustomModule = serde_json::from_str(
            r#"{"id":"custom_a1b2c3","title":"标题","prompt":"提示","enabled":false}"#,
        )
        .expect("legacy entry should deserialize");
        assert_eq!(normalize_custom_modules(vec![module]).len(), 1);
    }

    #[test]
    fn fields_are_truncated_by_characters_not_bytes() {
        let long_title = "标".repeat(60);
        let long_prompt = "提".repeat(900);
        let normalized = normalize_custom_modules(vec![module("custom_a1b2c3", &long_title, &long_prompt)]);
        assert_eq!(normalized[0].title.chars().count(), CUSTOM_MODULE_TITLE_LIMIT);
        assert_eq!(normalized[0].prompt.chars().count(), CUSTOM_MODULE_PROMPT_LIMIT);
    }

    #[test]
    fn duplicate_ids_keep_only_the_first_and_the_count_is_capped() {
        let mut modules = vec![
            module("custom_a1b2c3", "先来的", "提示"),
            module("custom_a1b2c3", "后来的", "提示"),
        ];
        for index in 0..10 {
            modules.push(module(&format!("custom_00000{index}"), "标题", "提示"));
        }
        let normalized = normalize_custom_modules(modules);
        assert_eq!(normalized[0].title, "先来的");
        assert_eq!(normalized.len(), CUSTOM_MODULE_SAVED_LIMIT);
    }

    #[test]
    fn legacy_ui_config_without_word_cloud_theme_defaults_to_auto() {
        let legacy_json = r#"{
            "theme": "dark",
            "background_path": "",
            "background_opacity": 0.22,
            "background_blur": true,
            "background_mode": "cover",
            "background_version": null
        }"#;
        let parsed: UiConfig =
            serde_json::from_str(legacy_json).expect("legacy ui.json must deserialize");
        assert_eq!(parsed.word_cloud_theme, "auto");
        let normalized = normalize_ui_config(parsed);
        assert_eq!(normalized.theme, "dark");
        assert_eq!(normalized.word_cloud_theme, "auto");
    }

    #[test]
    fn word_cloud_theme_valid_values_persist_and_invalid_values_normalize_to_auto() {
        for (input, expected) in [
            ("auto", "auto"),
            ("light", "light"),
            ("dark", "dark"),
            (" LIGHT ", "light"),
            ("Dark", "dark"),
            ("", "auto"),
            ("sepia", "auto"),
            ("rainbow", "auto"),
        ] {
            let mut cfg = default_ui_config();
            cfg.word_cloud_theme = input.to_string();
            let normalized = normalize_ui_config(cfg);
            assert_eq!(
                normalized.word_cloud_theme, expected,
                "unexpected normalization for {input:?}"
            );
        }
    }

    #[test]
    fn douyin_profile_dir_respects_debug_and_release_localappdata_rules() {
        let local_app_data = PathBuf::from(r"C:\Users\Test\AppData\Local");
        let user_data = PathBuf::from(r"E:\repo\.install-test\user-data");

        let debug_dir = douyin_webview_profile_dir_from(
            true,
            Some(&local_app_data),
            Ok(user_data.clone()),
        )
        .unwrap();
        assert_eq!(
            debug_dir,
            user_data.join("webview2").join("douyin").join("default")
        );

        let release_dir = douyin_webview_profile_dir_from(
            false,
            Some(&local_app_data),
            Ok(user_data.clone()),
        )
        .unwrap();
        assert_eq!(
            release_dir,
            local_app_data
                .join("com.local.bilibilicrawler")
                .join("webview2")
                .join("douyin")
                .join("default")
        );

        let release_fallback = douyin_webview_profile_dir_from(
            false,
            Some(Path::new("")),
            Ok(user_data.clone()),
        )
        .unwrap();
        assert_eq!(
            release_fallback,
            user_data.join("webview2").join("douyin").join("default")
        );

        assert_eq!(
            bilibili_session_path_from(true, Some(&local_app_data), Ok(user_data.clone())).unwrap(),
            user_data.join("session").join("bilibili.bin")
        );
        assert_eq!(
            bilibili_session_path_from(false, Some(&local_app_data), Ok(user_data)).unwrap(),
            local_app_data
                .join("com.local.bilibilicrawler")
                .join("session")
                .join("bilibili.bin")
        );
    }
}
