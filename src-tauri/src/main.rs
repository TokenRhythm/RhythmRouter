#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use rhythm_router::adapter::AgentRegistry;
use rhythm_router::build_app;
use rhythm_router::gateway::AppState;
use rhythm_router::store::Store;
use serde::Serialize;
use std::path::{Path, PathBuf};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Manager, WindowEvent,
};
use tauri_plugin_updater::UpdaterExt;
use tracing_subscriber::EnvFilter;

const GATEWAY_ADDR: &str = "127.0.0.1:3425";
const GATEWAY_URL: &str = "http://127.0.0.1:3425";

fn is_writable_dir(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(".rhythm-write-probe");
    match std::fs::write(&probe, b"ok") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn resolve_data_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("RHYTHM_DATA_DIR") {
        if !env_dir.trim().is_empty() {
            return PathBuf::from(env_dir);
        }
    }
    let mut candidates = Vec::new();
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".rhythm-router"));
    }
    if let Some(local) = dirs::data_local_dir() {
        candidates.push(local.join("rhythm-router"));
    }
    for cand in &candidates {
        if is_writable_dir(cand) {
            return cand.clone();
        }
    }
    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from(".rhythm-router"))
}

fn open_in_browser(url: &str) {
    let _ = rhythm_router::open_external_url(url);
}

fn spawn_embedded_gateway() {
    std::thread::spawn(|| {
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                tracing::error!("Failed to create Tokio runtime: {e}");
                return;
            }
        };

        rt.block_on(async {
            // If an existing gateway is already listening, reuse it cleanly.
            if tokio::time::timeout(
                std::time::Duration::from_millis(250),
                tokio::net::TcpStream::connect(GATEWAY_ADDR),
            )
            .await
            .is_ok_and(|r| r.is_ok())
            {
                tracing::info!("Detected existing RhythmRouter gateway on {GATEWAY_URL}");
                return;
            }

            let data_dir = resolve_data_dir();
            tracing::info!("RhythmRouter Desktop data dir: {}", data_dir.display());
            let store = match Store::open(&data_dir.join("rhythm.redb")) {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!("Failed to open rhythm.redb: {e}");
                    return;
                }
            };
            let registry = AgentRegistry::system_default();
            let state = AppState::with_models_dir(
                store,
                registry,
                data_dir.join("models"),
                GATEWAY_URL.to_string(),
            );
            if let Ok(true) = state.onnx.manager().auto_stage_local_bundle() {
                let _ = state.onnx.reload();
            }
            rhythm_router::api::spawn_effort_maintenance(state.clone());
            let engine = state.onnx.active_engine_name();
            let app = build_app(state);

            match tokio::net::TcpListener::bind(GATEWAY_ADDR).await {
                Ok(listener) => {
                    tracing::info!(
                        "Embedded RhythmRouter gateway listening on {GATEWAY_URL} (engine: {engine})"
                    );
                    if let Err(e) = axum::serve(listener, app).await {
                        tracing::error!("Gateway server error: {e}");
                    }
                }
                Err(e) => {
                    tracing::error!("Failed to bind {GATEWAY_ADDR}: {e}");
                }
            }
        });
    });
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInfo {
    available: bool,
    current_version: String,
    version: Option<String>,
    notes: Option<String>,
    date: Option<String>,
}

#[tauri::command]
fn app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Result<UpdateInfo, String> {
    let current_version = app.package_info().version.to_string();
    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?;
    Ok(match update {
        Some(u) => UpdateInfo {
            available: true,
            current_version,
            version: Some(u.version.clone()),
            notes: u.body.clone(),
            date: u.date.as_ref().map(|d| d.to_string()),
        },
        None => UpdateInfo {
            available: false,
            current_version,
            version: None,
            notes: None,
            date: None,
        },
    })
}

#[tauri::command]
async fn install_update(app: tauri::AppHandle) -> Result<(), String> {
    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?;
    if let Some(update) = update {
        update
            .download_and_install(|_, _| {}, || {})
            .await
            .map_err(|e| e.to_string())?;
        app.restart();
    }
    Ok(())
}

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    spawn_embedded_gateway();

    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            app_version,
            check_update,
            install_update
        ])
        .setup(|app| {
            let show_item =
                MenuItem::with_id(app, "show", "打开 RhythmRouter 控制台", true, None::<&str>)?;
            let browser_item = MenuItem::with_id(
                app,
                "open_browser",
                "在浏览器中打开 (127.0.0.1:3425)",
                true,
                None::<&str>,
            )?;
            let sep = PredefinedMenuItem::separator(app)?;
            let quit_item =
                MenuItem::with_id(app, "quit", "退出 RhythmRouter", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_item, &browser_item, &sep, &quit_item])?;

            let mut tray_builder = TrayIconBuilder::with_id("main-tray")
                .menu(&menu)
                .tooltip("RhythmRouter · 本地多 Agent 模型网关 (127.0.0.1:3425)")
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main_window(app),
                    "open_browser" => open_in_browser(&format!("{GATEWAY_URL}/")),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });

            if let Some(icon) = app.default_window_icon() {
                tray_builder = tray_builder.icon(icon.clone());
            }
            let _ = tray_builder.build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Keep the local LLM gateway alive in the system tray when closing the window
                let _ = window.hide();
                api.prevent_close();
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running RhythmRouter desktop application");
}
