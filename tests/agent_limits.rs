//! Every agent's model list must carry the real limits of each model. Uses `prepare_bind_*`, which
//! renders the config files without writing them.
use rhythm_router::{adapter::AgentRegistry, models::Plan};
use serde_json::{json, Value};

fn plan(id: &str, limits: Value) -> Plan {
    serde_json::from_value(json!({
        "id": id, "name": id, "vendor": "V", "protocol": "openai_chat",
        "base_url": "http://127.0.0.1:9/v1", "api_key": "k", "model_id": id, "kind": "token_plan",
        "weight": 0.3, "cache_ttl_sec": 300, "enabled": true, "sort_order": 0, "limits": limits
    }))
    .unwrap()
}

fn render(agent: &str, plans: &[Plan], auto: bool) -> Vec<String> {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-tmp");
    std::fs::create_dir_all(&base).unwrap();
    let home = tempfile::tempdir_in(base).unwrap();
    AgentRegistry::default_with_home(home.path().to_path_buf())
        .get(agent)
        .unwrap()
        .prepare_bind_with_plans("http://127.0.0.1:3425", plans, auto)
        .unwrap()
        .files
        .into_iter()
        .map(|f| f.content)
        .collect()
}

/// Collects every object in the rendered JSON files for which `key` equals `id`.
fn entry(files: &[String], key: &str, id: &str) -> Value {
    fn walk(v: &Value, key: &str, id: &str) -> Option<Value> {
        match v {
            Value::Object(o) if o.get(key).and_then(Value::as_str) == Some(id) => Some(v.clone()),
            Value::Object(o) => o.iter().find_map(|(k, x)| {
                (k == id && key.is_empty())
                    .then(|| x.clone())
                    .or_else(|| walk(x, key, id))
            }),
            Value::Array(a) => a.iter().find_map(|x| walk(x, key, id)),
            _ => None,
        }
    }
    files
        .iter()
        .filter_map(|f| serde_json::from_str::<Value>(f).ok())
        .find_map(|v| walk(&v, key, id))
        .unwrap_or_else(|| panic!("{id} not found in {files:#?}"))
}

fn plans() -> Vec<Plan> {
    vec![
        // Vendor publishes the whole window as max output.
        plan(
            "neo",
            json!({ "context_window": 1048576, "max_output_tokens": 1048576 }),
        ),
        plan(
            "small",
            json!({ "context_window": 256000, "max_output_tokens": 128000 }),
        ),
        plan("unknown", json!({})),
    ]
}

#[test]
fn dsh_gets_real_limits_and_keeps_room_for_the_conversation() {
    let files = render("dsh", &plans(), true);
    let yml = files.iter().find(|f| f.contains("llm-pi-ai")).unwrap();
    let doc: serde_yaml::Value = serde_yaml::from_str(yml).unwrap();
    let models = &doc[0]["config"]["providers"]["rhythm"]["models"];
    let got: Vec<(String, u64, u64)> = models
        .as_sequence()
        .unwrap()
        .iter()
        .map(|m| {
            (
                m["id"].as_str().unwrap().to_string(),
                m["contextWindow"].as_u64().unwrap(),
                m["maxTokens"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            // Auto may land on any model, so it gets the smallest limits.
            ("rhythm/auto".to_string(), 256_000, 64_000),
            ("rhythm/neo".to_string(), 1_048_576, 131_072),
            ("rhythm/small".to_string(), 256_000, 64_000),
            ("rhythm/unknown".to_string(), 1_000_000, 131_072),
        ]
    );
}

#[test]
fn opencode_gets_real_limits() {
    let files = render("opencode", &plans(), true);
    let limit = |id: &str| entry(&files, "", id)["limit"].clone();
    assert_eq!(
        limit("rhythm/neo"),
        json!({ "context": 1048576, "output": 131072 })
    );
    assert_eq!(
        limit("rhythm/small"),
        json!({ "context": 256000, "output": 64000 })
    );
    assert_eq!(
        limit("rhythm/unknown"),
        json!({ "context": 1000000, "output": 131072 })
    );
    assert_eq!(
        limit("rhythm/auto"),
        json!({ "context": 256000, "output": 64000 })
    );
}

#[test]
fn zcode_gets_real_limits() {
    let files = render("zcode", &plans(), true);
    let limit = |id: &str| {
        let e = entry(&files, "modelId", id);
        (
            e["config"]["properties"]["contextWindow"].as_u64().unwrap(),
            e["config"]["optionSpecs"]["maxOutputTokens"]["max"]
                .as_u64()
                .unwrap(),
        )
    };
    assert_eq!(limit("rhythm/neo"), (1_048_576, 128_000));
    assert_eq!(limit("rhythm/small"), (256_000, 64_000));
    assert_eq!(limit("rhythm/unknown"), (1_000_000, 128_000));
    assert_eq!(limit("rhythm/auto"), (256_000, 64_000));
}

#[test]
fn codex_gets_real_context_and_compacts_at_90_percent() {
    let files = render("codex", &plans(), true);
    for (id, ctx) in [
        ("rhythm/neo", 1_048_576u64),
        ("rhythm/small", 256_000),
        ("rhythm/unknown", 262_144),
        ("rhythm/auto", 256_000),
    ] {
        let e = entry(&files, "slug", id);
        assert_eq!(e["context_window"], ctx, "{id}");
        assert_eq!(e["max_context_window"], ctx, "{id}");
        assert_eq!(e["auto_compact_token_limit"], ctx * 9 / 10, "{id}");
    }
}

#[test]
fn workbuddy_defaults_to_the_full_window() {
    let files = render("workbuddy", &plans(), true);
    let check = |id: &str, ctx: u64, out: u64, lengths: Value| {
        let e = entry(&files, "id", id);
        assert_eq!(e["maxInputTokens"], ctx, "{id}");
        assert_eq!(e["maxOutputTokens"], out, "{id}");
        assert_eq!(e["contextWindow"]["defaultLength"], ctx, "{id}");
        assert_eq!(e["contextWindow"]["supportedLengths"], lengths, "{id}");
    };
    check("rhythm/neo", 1_048_576, 65_536, json!([200000, 1048576]));
    check("rhythm/small", 256_000, 64_000, json!([200000, 256000]));
    check("rhythm/unknown", 200_000, 65_536, json!([200000]));
    check("rhythm/auto", 200_000, 64_000, json!([200000]));
}

#[test]
fn claude_desktop_only_offers_1m_to_models_that_have_it() {
    let files = render("claude-desktop", &plans(), true);
    let one_m = |label: &str| entry(&files, "labelOverride", label)["supports1m"].clone();
    assert_eq!(one_m("Rhythm · neo"), true);
    assert_eq!(one_m("Rhythm · small"), false);
    assert_eq!(one_m("Rhythm · unknown"), true);
    assert_eq!(one_m("RhythmRouter Auto"), false);
}

#[test]
fn antigravity_gets_gateway_models_with_real_limits() {
    let files = render("antigravity", &plans(), true);
    let doc: Value = serde_json::from_str(files.first().expect("config.json")).unwrap();
    assert_eq!(doc["gateway"]["enabled"], true);
    assert_eq!(doc["gateway"]["url"], "http://127.0.0.1:3425/a/antigravity");
    assert_eq!(doc["gateway"]["wireProtocol"], "openai");
    assert_eq!(doc["models"]["defaultModelId"], "rhythm/auto@medium");
    // Plans without declared levels still get the default effort set, one entry per level.
    for (base, ctx, out) in [
        ("rhythm/neo", 1_048_576u64, 131_072u64),
        ("rhythm/small", 256_000, 64_000),
        ("rhythm/unknown", 1_000_000, 131_072),
        ("rhythm/auto", 256_000, 64_000),
    ] {
        for (level, label) in [
            ("low", "Low"),
            ("medium", "Medium"),
            ("high", "High"),
            ("max", "Max"),
        ] {
            let id = format!("{base}@{level}");
            let e = entry(&files, "modelId", &id);
            assert_eq!(e["maxTokens"], ctx, "{id}");
            assert_eq!(e["maxOutputTokens"], out, "{id}");
            // Antigravity rejects models whose context is under twice their output limit.
            assert!(ctx >= out * 2, "{id}");
            assert_eq!(e["supportsThinking"], true, "{id}");
            assert!(
                e["displayName"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("({label})")),
                "{id}: {}",
                e["displayName"]
            );
        }
    }
}
