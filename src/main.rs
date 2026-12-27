use anyhow::Result;
use clap::{Parser, Subcommand};
use rhythm_router::adapter::AgentRegistry;
use rhythm_router::build_app;
use rhythm_router::gateway::AppState;
use rhythm_router::models::{AgentBinding, RoutingMode};
use rhythm_router::store::Store;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "rhythm",
    version,
    about = "RhythmRouter — unified local multi-agent LLM gateway & semantic router"
)]
struct Cli {
    /// Custom data directory (defaults to ~/.rhythm-router)
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start the local gateway & control plane daemon
    Serve {
        #[arg(long, default_value = "127.0.0.1:3425")]
        addr: String,
        /// Do not automatically open the Web Console in the browser on startup
        #[arg(long, default_value_t = false)]
        no_open: bool,
    },
    /// Show detected agents and binding status
    Agents {
        #[arg(long, default_value = "http://127.0.0.1:3425")]
        gateway: String,
    },
    /// Bind an agent (claude-code | dsh | workbuddy | all) to the local gateway
    Bind {
        target: String,
        #[arg(long, default_value = "http://127.0.0.1:3425")]
        gateway: String,
    },
    /// Restore original config for an agent (claude-code | dsh | workbuddy | all)
    Unbind { target: String },
    /// Switch global routing mode (pinned | failover | smart)
    Switch {
        mode: String,
        #[arg(long)]
        plan: Option<String>,
        #[arg(long)]
        shadow: Option<bool>,
    },
    /// Show current gateway status, mode, and configured plans
    Status,
    /// Inspect or download local open-source ONNX routing models (`status` | `download`)
    Models {
        #[arg(default_value = "status")]
        action: String,
        /// Optional HuggingFace mirror base URL (e.g. https://hf-mirror.com)
        #[arg(long)]
        mirror: Option<String>,
    },
}

fn is_writable_dir(dir: &std::path::Path) -> bool {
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

fn resolve_data_dir(custom: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = custom {
        return dir;
    }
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
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join(".rhythm-router"));
    }

    for cand in &candidates {
        if is_writable_dir(cand) {
            return cand.clone();
        }
        tracing::warn!(
            "Data directory {} is not writable, trying next fallback...",
            cand.display()
        );
    }

    candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from(".rhythm-router"))
}

fn open_in_browser(url: &str) {
    let _ = rhythm_router::open_external_url(url);
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Commands::Serve {
        addr: "127.0.0.1:3425".to_string(),
        no_open: false,
    });

    // If launched in Serve mode (e.g. double-clicking RhythmRouter.exe) and an instance is already
    // listening on `addr`, open the existing Web Console cleanly instead of failing on the DB lock.
    if let Commands::Serve { ref addr, no_open } = command {
        if tokio::time::timeout(
            std::time::Duration::from_millis(300),
            tokio::net::TcpStream::connect(addr),
        )
        .await
        .is_ok_and(|r| r.is_ok())
        {
            let url = format!("http://{addr}/");
            tracing::info!("RhythmRouter is already running on {url}");
            if !no_open {
                open_in_browser(&url);
            }
            return Ok(());
        }
    }

    let data_dir = resolve_data_dir(cli.data_dir);
    tracing::info!("Using data directory: {}", data_dir.display());
    let store = Store::open(&data_dir.join("rhythm.redb"))?;
    let registry = AgentRegistry::system_default();

    match command {
        Commands::Serve { addr, no_open } => {
            let gateway_base = format!("http://{addr}");
            let state = AppState::with_models_dir(
                store,
                registry,
                data_dir.join("models"),
                gateway_base.clone(),
            );
            if let Ok(true) = state.onnx.manager().auto_stage_local_bundle() {
                let _ = state.onnx.reload();
            }
            rhythm_router::api::spawn_effort_maintenance(state.clone());
            let engine = state.onnx.active_engine_name();
            let app = build_app(state);
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            tracing::info!("RhythmRouter listening on {gateway_base} (Web Console: {gateway_base}/ | semantic engine: {engine})");
            if !no_open {
                let open_url = format!("{gateway_base}/");
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                    open_in_browser(&open_url);
                });
            }
            axum::serve(listener, app).await?;
        }
        Commands::Agents { gateway } => {
            for adapter in registry.all() {
                let d = adapter.detect();
                let drift = adapter.check_drift(&gateway);
                println!(
                    "{:<12} installed={:<5} wired={:<5} drift={:?} path={}",
                    adapter.id(),
                    d.installed,
                    d.wired,
                    drift,
                    d.config_path
                );
            }
        }
        Commands::Bind { target, gateway } => {
            let targets: Vec<_> = if target == "all" {
                registry.all().to_vec()
            } else {
                vec![registry
                    .get(&target)
                    .ok_or_else(|| anyhow::anyhow!("unknown agent: {target}"))?]
            };
            let plans = store.list_plans().unwrap_or_default();
            let cfg = store.get_routing_config().unwrap_or_default();
            for adapter in targets {
                let existing = store.get_agent_binding(adapter.id())?;
                let include_auto = match existing.as_ref() {
                    Some(b) => b.effective_smart_routing(&cfg),
                    None => cfg.active_mode == RoutingMode::Smart,
                };
                let stash = adapter.bind_with_plans(&gateway, &plans, include_auto)?;
                store.upsert_agent_binding(&AgentBinding {
                    agent_id: adapter.id().into(),
                    bound: true,
                    stash_json: existing
                        .as_ref()
                        .and_then(|b| b.stash_json.clone())
                        .or(Some(stash)),
                    follow_global: existing.as_ref().is_none_or(|b| b.follow_global),
                    override_plan_id: existing.as_ref().and_then(|b| b.override_plan_id.clone()),
                    smart_routing: existing.and_then(|b| b.smart_routing),
                    updated_at: chrono::Utc::now().timestamp(),
                })?;
                println!(
                    "Bound {} -> {}",
                    adapter.id(),
                    adapter.config_path().display()
                );
            }
        }
        Commands::Unbind { target } => {
            let targets: Vec<_> = if target == "all" {
                registry.all().to_vec()
            } else {
                vec![registry
                    .get(&target)
                    .ok_or_else(|| anyhow::anyhow!("unknown agent: {target}"))?]
            };
            for adapter in targets {
                let stash = store
                    .get_agent_binding(adapter.id())?
                    .and_then(|b| b.stash_json);
                adapter.unbind(stash.as_deref())?;
                store.clear_agent_stash(adapter.id())?;
                println!(
                    "Restored {} ({})",
                    adapter.id(),
                    adapter.config_path().display()
                );
            }
        }
        Commands::Switch { mode, plan, shadow } => {
            let mut cfg = store.get_routing_config()?;
            cfg.active_mode = RoutingMode::from_str_lossy(&mode);
            if let Some(p) = plan {
                cfg.pinned_plan_id = Some(p);
            }
            if let Some(s) = shadow {
                cfg.shadow_mode = s;
            }
            store.save_routing_config(&cfg)?;
            println!(
                "Switched global mode -> {:?} (pinned={:?}, shadow={})",
                cfg.active_mode, cfg.pinned_plan_id, cfg.shadow_mode
            );
        }
        Commands::Status => {
            let cfg = store.get_routing_config()?;
            let plans = store.list_plans()?;
            println!("Mode: {:?} (shadow={})", cfg.active_mode, cfg.shadow_mode);
            println!("Pinned Plan: {:?}", cfg.pinned_plan_id);
            println!("Configured Plans ({}):", plans.len());
            for p in plans {
                println!(
                    "  - {} [{}] model={} proto={:?} weight={} enabled={}",
                    p.id, p.name, p.model_id, p.protocol, p.weight, p.enabled
                );
            }
        }
        Commands::Models { action, mirror } => {
            let models_dir = data_dir.join("models");
            let manager = rhythm_router::semantic::model_manager::ModelManager::new(models_dir);
            match action.as_str() {
                "download" => {
                    let http = reqwest::Client::builder()
                        .connect_timeout(std::time::Duration::from_secs(20))
                        .build()?;
                    println!(
                        "Downloading ONNX Runtime + open-source models into {} ...",
                        manager.models_dir().display()
                    );
                    manager.download_all(&http, mirror.as_deref()).await?;
                    println!("All ONNX assets downloaded successfully.");
                }
                _ => {
                    let clf = rhythm_router::semantic::onnx::OnnxDualHeadClassifier::new(manager);
                    let ov = clf.overview();
                    println!("Models Dir: {}", ov.models_dir);
                    println!("Active Engine: {}", ov.active_engine);
                    println!("All Ready: {}", ov.all_ready);
                    for a in ov.assets {
                        println!(
                            "  - [{}] {} ({}) {:.1} MB -> {}",
                            if a.ready { "READY" } else { "MISSING" },
                            a.label,
                            a.license,
                            a.size_bytes as f64 / (1024.0 * 1024.0),
                            a.path
                        );
                    }
                }
            }
        }
    }

    Ok(())
}
