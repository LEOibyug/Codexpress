use codexpress_gateway::compaction::ModelCompactionRule;
use codexpress_gateway::config;
use serde_json::Value;
use std::fs;

fn rule(model: &str, limit: i64, window: Option<i64>) -> ModelCompactionRule {
    ModelCompactionRule {
        model: model.into(),
        auto_compact_token_limit: Some(limit),
        context_window: window,
    }
}

fn active_catalog(home: &std::path::Path) -> Value {
    let doc = fs::read_to_string(home.join("config.toml"))
        .unwrap()
        .parse::<toml_edit::DocumentMut>()
        .unwrap();
    serde_json::from_slice(&fs::read(doc["model_catalog_json"].as_str().unwrap()).unwrap()).unwrap()
}

#[test]
fn discovered_models_keep_upstream_capabilities_with_explicit_context_limits() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(state.join("model-catalogs")).unwrap();
    fs::write(home.join("config.toml"), "model = \"gpt-6.1-sol\"\n").unwrap();
    let additions = serde_json::json!({"models":[
        {"slug":"fixture-new-terra","display_name":"GPT-6.1 Terra","context_window":400000,"max_context_window":1050000,
         "supported_reasoning_levels":[{"effort":"max","description":"Maximum"}],"model_messages":{"instructions_template":"upstream instructions"},"supports_parallel_tool_calls":true},
        {"slug":"gpt-6.1-sol","model_messages":{"instructions_template":"must not overwrite existing configuration"}}
    ]});
    fs::write(
        state.join("model-catalogs/official-latest.json"),
        additions.to_string(),
    )
    .unwrap();
    config::attach_with_rules(
        &home,
        &state,
        17863,
        "fixture-key",
        &[rule("fixture-new-terra", 600000, Some(1000000))],
    )
    .unwrap();
    let catalog = active_catalog(&home);
    let models = catalog["models"].as_array().unwrap();
    let terra = models
        .iter()
        .find(|m| m["slug"] == "fixture-new-terra")
        .unwrap();
    assert_eq!(terra["context_window"], 1000000);
    assert_eq!(terra["max_context_window"], 1000000);
    assert_eq!(terra["default_context_window"], 400000);
    assert_eq!(terra["auto_compact_token_limit"], 600000);
    assert_eq!(
        terra["supported_reasoning_levels"],
        additions["models"][0]["supported_reasoning_levels"]
    );
    assert_eq!(terra["supports_parallel_tool_calls"], true);
    assert_eq!(terra["base_instructions"], "upstream instructions");
    let sol = models.iter().find(|m| m["slug"] == "gpt-6.1-sol").unwrap();
    assert_ne!(
        sol["base_instructions"],
        "must not overwrite existing configuration"
    );
}

#[test]
fn catalog_legacy_instructions_preserve_existing_values_and_empty_modern_instructions() {
    let original = toml_edit::DocumentMut::new();
    let catalog = serde_json::json!({"models":[
        {"slug":"configured","context_window":1000000,"base_instructions":"legacy unchanged","model_messages":{"instructions_template":"modern unchanged"}},
        {"slug":"empty","model_messages":{"instructions_template":""}},
        {"slug":"fallback","base_instructions":null}
    ]});
    let rendered = codexpress_gateway::compaction::catalog_from_value(
        catalog,
        &original,
        &[rule("configured", 512000, Some(1000000))],
    )
    .unwrap();
    assert_eq!(
        rendered["models"][0]["base_instructions"],
        "legacy unchanged"
    );
    assert_eq!(
        rendered["models"][0]["model_messages"]["instructions_template"],
        "modern unchanged"
    );
    assert_eq!(rendered["models"][0]["auto_compact_token_limit"], 512000);
    assert_eq!(rendered["models"][1]["base_instructions"], "");
    assert!(!rendered["models"][2]["base_instructions"]
        .as_str()
        .unwrap()
        .is_empty());
}

#[test]
fn per_model_limits_apply_update_disable_and_restore_without_losing_other_settings() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let original = "model = \"gpt-6.1-sol\"\nmodel_auto_compact_token_limit = 160000\nmodel_context_window = 250000\n[mcp_servers.keep]\ncommand = \"keep-tool\"\n";
    fs::write(home.join("config.toml"), original).unwrap();
    let rules = [
        rule("gpt-6.1-sol", 180000, Some(300000)),
        rule("custom-model", 45000, Some(64000)),
    ];
    let preview =
        config::preview_with_rules(&home, &state, 17863, "private-local-key", &rules).unwrap();
    assert_eq!(
        fs::read_to_string(home.join("config.toml")).unwrap(),
        original
    );
    assert!(!preview["after"]
        .as_str()
        .unwrap()
        .contains("private-local-key"));
    assert_eq!(preview["model_limits"].as_array().unwrap().len(), 2);
    config::attach_with_rules(&home, &state, 17863, "private-local-key", &rules).unwrap();
    let catalog = active_catalog(&home);
    let models = catalog["models"].as_array().unwrap();
    let configured = models.iter().find(|m| m["slug"] == "gpt-6.1-sol").unwrap();
    assert_eq!(configured["auto_compact_token_limit"], 180000);
    assert_eq!(configured["context_window"], 300000);
    assert!(models
        .iter()
        .all(|model| model["base_instructions"].is_string()));
    let untouched = models.iter().find(|m| m["slug"] == "gpt-6-astra").unwrap();
    assert_eq!(untouched["auto_compact_token_limit"], 160000);
    assert_eq!(untouched["context_window"], 250000);
    let active = fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(!active.contains("model_auto_compact_token_limit"));
    fs::write(
        home.join("config.toml"),
        format!("{active}\n[mcp_servers.new]\ncommand = \"new-tool\"\n"),
    )
    .unwrap();
    config::attach_with_rules(
        &home,
        &state,
        17863,
        "private-local-key",
        &[rule("custom-model", 40000, Some(64000))],
    )
    .unwrap();
    let updated = active_catalog(&home);
    assert_eq!(
        updated["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["slug"] == "gpt-6.1-sol")
            .unwrap()["auto_compact_token_limit"],
        160000
    );
    let blank: ModelCompactionRule = serde_json::from_value(serde_json::json!({"model":"gpt-6.1-sol"})).unwrap();
    config::attach_with_rules(&home, &state, 17863, "private-local-key", &[blank]).unwrap();
    let disabled = fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(disabled.contains("model_auto_compact_token_limit = 160000"));
    assert!(!disabled.contains("model_catalog_json"));
    config::attach_with_rules(&home, &state, 17863, "private-local-key", &rules).unwrap();
    config::restore(&home, &state).unwrap();
    let restored = fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(restored.contains("model_auto_compact_token_limit = 160000"));
    assert!(restored.contains("model_context_window = 250000"));
    assert!(restored.contains("new-tool"));
    assert!(restored.contains("keep-tool"));
    assert!(!restored.contains("model_catalog_json"));
}

#[test]
fn custom_catalog_preserves_model_capabilities_and_conflicts_are_protected() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let custom = serde_json::json!({"models":[{"slug":"custom","context_window":100000,"unknown_capability":{"keep":true},"model_messages":{"instructions_template":"preserve me"}}]});
    fs::write(home.join("own.json"), custom.to_string()).unwrap();
    let original = "model_catalog_json = \"own.json\"\n";
    fs::write(home.join("config.toml"), original).unwrap();
    config::attach(&home, &state, 17863, "key").unwrap();
    // Compaction starts owning these fields only when rules are first applied.
    let connected = fs::read_to_string(home.join("config.toml")).unwrap();
    fs::write(
        home.join("config.toml"),
        format!("model_auto_compact_token_limit = 30000\n{connected}"),
    )
    .unwrap();
    let rules = [rule("custom", 80000, None), rule("custom-v2", 70000, None)];
    config::attach_with_rules(&home, &state, 17863, "key", &rules).unwrap();
    let catalog = active_catalog(&home);
    assert_eq!(catalog["models"][0]["unknown_capability"]["keep"], true);
    assert_eq!(
        catalog["models"][0]["model_messages"]["instructions_template"],
        "preserve me"
    );
    // Codex 0.144.x still requires this string even when modern metadata is
    // supplied. Both instruction representations must retain the same source.
    assert_eq!(catalog["models"][0]["base_instructions"], "preserve me");
    assert_eq!(catalog["models"][1]["base_instructions"], "preserve me");
    assert_eq!(catalog["models"][1]["unknown_capability"]["keep"], true);
    let active = fs::read_to_string(home.join("config.toml")).unwrap();
    fs::write(
        home.join("config.toml"),
        format!("model_auto_compact_token_limit = 1\n{active}"),
    )
    .unwrap();
    assert!(config::attach_with_rules(&home, &state, 17863, "key", &rules).is_err());
    assert!(config::restore(&home, &state).is_err());
    fs::write(home.join("config.toml"), active).unwrap();
    config::restore(&home, &state).unwrap();
    let restored = fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(restored.contains("model_auto_compact_token_limit = 30000"));
    assert!(restored.contains(original.trim()));
    assert!(!restored.contains("model_providers.codexpress"));
    assert_eq!(
        serde_json::from_str::<Value>(&fs::read_to_string(home.join("own.json")).unwrap()).unwrap(),
        custom
    );
}

#[test]
fn invalid_rules_never_change_config_or_create_attachment() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("app");
    let home = root.path().join("codex");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let original = "model = \"keep\"\n";
    fs::write(home.join("config.toml"), original).unwrap();
    for rules in [
        vec![rule("same", 1, None), rule("same", 2, None)],
        vec![rule("too-large", 250000, Some(100000))],
        vec![rule("bad", 0, None)],
    ] {
        assert!(config::attach_with_rules(&home, &state, 17863, "key", &rules).is_err());
        assert_eq!(
            fs::read_to_string(home.join("config.toml")).unwrap(),
            original
        );
        assert!(!state.join("config-attachment.json").exists());
    }
}

#[test]
fn attachment_preserves_history_auth_and_unrelated_live_edits() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let original="# my setup\nmodel = \"keep-model\"\nmodel_provider = \"old\" # chosen\n\n[mcp_servers.custom]\ncommand = \"a tool\"\nargs = [\"--keep\"]\n\n[unknown.nested]\nx = 27\n";
    fs::write(home.join("config.toml"), original).unwrap();
    fs::write(home.join("auth.json"), "untouched").unwrap();
    fs::create_dir_all(home.join("sessions")).unwrap();
    fs::write(home.join("sessions/old.jsonl"), "history").unwrap();
    let preview = config::preview(&home, &state, 17863, "LOCAL-TEST-KEY").unwrap();
    assert!(!preview["after"]
        .as_str()
        .unwrap()
        .contains("LOCAL-TEST-KEY"));
    config::attach(&home, &state, 17863, "LOCAL-TEST-KEY").unwrap();
    let active = fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(active.contains("command = \"a tool\""));
    assert!(active.contains("# chosen"));
    fs::write(
        home.join("config.toml"),
        format!("{active}\n[mcp_servers.new]\ncommand = \"new-tool\"\n"),
    )
    .unwrap();
    config::restore(&home, &state).unwrap();
    let restored = fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(restored.contains("model_provider = \"old\" # chosen"));
    assert!(restored.contains("command = \"new-tool\""));
    assert!(restored.contains("[unknown.nested]"));
    assert!(!restored.contains("[model_providers.codexpress]"));
    assert_eq!(
        fs::read_to_string(home.join("auth.json")).unwrap(),
        "untouched"
    );
    assert_eq!(
        fs::read_to_string(home.join("sessions/old.jsonl")).unwrap(),
        "history"
    );
}

#[test]
fn restore_refuses_external_edits_to_managed_connection() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    fs::create_dir_all(&state).unwrap();
    config::attach(&home, &state, 17863, "test").unwrap();
    let changed = fs::read_to_string(home.join("config.toml"))
        .unwrap()
        .replace("17863", "19999");
    fs::write(home.join("config.toml"), &changed).unwrap();
    assert!(config::restore(&home, &state).is_err());
    assert_eq!(
        fs::read_to_string(home.join("config.toml")).unwrap(),
        changed
    );
}

#[test]
fn official_gateway_roundtrip_preserves_compaction_tools_auth_and_history() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let original = "# keep comments\nmodel = \"gpt-6.1-sol\"\nmodel_provider = \"custom\" # selected\nopenai_base_url = \"https://custom.example/v1\"\nchatgpt_base_url = \"https://custom.example/backend\"\nforced_login_method = \"api\"\n[mcp_servers.keep]\ncommand = \"keep-tool\"\n";
    fs::write(home.join("config.toml"), original).unwrap();
    fs::write(home.join("auth.json"), "private-native-auth-sentinel").unwrap();
    fs::write(home.join("history.jsonl"), "history-sentinel").unwrap();
    let rules = [rule("gpt-6.1-sol", 180000, Some(300000))];
    config::attach_with_rules(&home, &state, 17863, "local-private-key", &rules).unwrap();
    assert_eq!(config::connection_mode(&state).unwrap(), "gateway");
    let catalog = active_catalog(&home);
    let before = fs::read_to_string(home.join("config.toml")).unwrap();
    let preview = config::official_preview(&home, &state).unwrap();
    assert!(!preview.to_string().contains("local-private-key"));
    assert_eq!(
        fs::read_to_string(home.join("config.toml")).unwrap(),
        before
    );
    config::use_official(&home, &state).unwrap();
    let official = fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(official.contains("model_provider = \"openai\" # selected"));
    assert!(official.contains("forced_login_method = \"chatgpt\""));
    assert!(official.contains("openai_base_url = \"https://chatgpt.com/backend-api/codex\""));
    assert!(official.contains("chatgpt_base_url = \"https://chatgpt.com/backend-api/\""));
    assert_eq!(active_catalog(&home), catalog);
    assert_eq!(config::connection_mode(&state).unwrap(), "official");
    // A second click is idempotent and does not replace the original snapshot.
    config::use_official(&home, &state).unwrap();
    fs::write(
        home.join("config.toml"),
        format!("{official}\n[mcp_servers.new]\ncommand = \"new-tool\"\n"),
    )
    .unwrap();
    config::attach_with_rules(&home, &state, 17863, "local-private-key", &rules).unwrap();
    let gateway = fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(gateway.contains("forced_login_method = \"api\""));
    assert!(gateway.contains("openai_base_url = \"https://custom.example/v1\""));
    assert!(gateway.contains("model_provider = \"codexpress\""));
    config::use_official(&home, &state).unwrap();
    config::restore(&home, &state).unwrap();
    let restored = fs::read_to_string(home.join("config.toml")).unwrap();
    for field in [
        "model_provider = \"custom\" # selected",
        "forced_login_method = \"api\"",
        "https://custom.example/backend",
        "keep-tool",
        "new-tool",
    ] {
        assert!(restored.contains(field));
    }
    assert!(!restored.contains("model_catalog_json"));
    assert!(!restored.contains("model_providers.codexpress"));
    assert_eq!(
        fs::read_to_string(home.join("auth.json")).unwrap(),
        "private-native-auth-sentinel"
    );
    assert_eq!(
        fs::read_to_string(home.join("history.jsonl")).unwrap(),
        "history-sentinel"
    );
    assert_eq!(config::connection_mode(&state).unwrap(), "unmanaged");
}

#[test]
fn direct_official_without_gateway_preserves_unowned_provider_and_restores() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let original = "model_provider = \"other\"\n[model_providers.codexpress]\nname = \"unowned\"\nbase_url = \"https://unowned.example/v1\"\n";
    fs::write(home.join("config.toml"), original).unwrap();
    config::use_official(&home, &state).unwrap();
    assert!(config::attach(&home, &state, 17863, "local").is_err());
    config::restore(&home, &state).unwrap();
    assert_eq!(
        fs::read_to_string(home.join("config.toml")).unwrap(),
        original
    );
    fs::remove_file(home.join("config.toml")).unwrap();
    config::use_official(&home, &state).unwrap();
    config::attach(&home, &state, 17863, "local").unwrap();
    config::use_official(&home, &state).unwrap();
    config::restore(&home, &state).unwrap();
    assert!(!home.join("config.toml").exists());
}

#[test]
fn model_only_updates_preserve_both_connections_and_original_restore_point() {
    for official in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("codex");
        let state = root.path().join("app");
        fs::create_dir_all(&home).unwrap();
        let original = "model_provider = \"custom\"\nmodel_context_window = 200000\nmodel_auto_compact_token_limit = 90000\n[mcp_servers.keep]\ncommand = \"keep-tool\"\n";
        fs::write(home.join("config.toml"), original).unwrap();
        fs::write(home.join("auth.json"), "private-auth").unwrap();
        fs::write(home.join("history.jsonl"), "history-sentinel").unwrap();
        if official {
            config::use_official(&home, &state).unwrap();
        } else {
            config::attach(&home, &state, 17863, "private-local").unwrap();
        }
        let mode = config::connection_mode(&state).unwrap();
        // A user edit made after connection setup becomes the pre-model baseline.
        let current = fs::read_to_string(home.join("config.toml")).unwrap().replace("200000", "240000");
        fs::write(home.join("config.toml"), current).unwrap();
        let connection = fs::read_to_string(home.join("config.toml")).unwrap();
        let backups = codexpress_gateway::backups::list(&home, &state).unwrap();
        let mut without_models = connection.parse::<toml_edit::DocumentMut>().unwrap();
        for key in codexpress_gateway::compaction::MANAGED_KEYS {
            without_models.remove(key);
        }
        for limit in [60000, 70000] {
            let result = config::apply_model_settings(&home, &state, &[rule("gpt-6.1-sol", limit, Some(100000))], &Default::default()).unwrap();
            assert_eq!(result["applied"], true);
            assert_eq!(result["connection_mode"], mode);
            let catalog = active_catalog(&home);
            let model = catalog["models"].as_array().unwrap().iter().find(|model| model["slug"] == "gpt-6.1-sol").unwrap();
            assert_eq!(model["auto_compact_token_limit"], limit);
            assert_eq!(model["context_window"], 100000);
            let unchanged = config::apply_model_settings(&home, &state, &[rule("gpt-6.1-sol", limit, Some(100000))], &Default::default()).unwrap();
            assert_eq!(unchanged["changed"], false);
            let mut doc = fs::read_to_string(home.join("config.toml")).unwrap().parse::<toml_edit::DocumentMut>().unwrap();
            for key in codexpress_gateway::compaction::MANAGED_KEYS {
                doc.remove(key);
            }
            assert_eq!(doc.to_string(), without_models.to_string());
            assert_eq!(config::connection_mode(&state).unwrap(), mode);
            assert_eq!(fs::read_to_string(home.join("auth.json")).unwrap(), "private-auth");
            assert_eq!(fs::read_to_string(home.join("history.jsonl")).unwrap(), "history-sentinel");
        }
        // Availability alone still needs a catalog, and removing it restores root defaults.
        let excluded = std::collections::HashSet::from(["gpt-6.1-sol".to_owned()]);
        config::apply_model_settings(&home, &state, &[], &excluded).unwrap();
        assert!(!active_catalog(&home)["models"].as_array().unwrap().iter().any(|model| model["slug"] == "gpt-6.1-sol"));
        config::apply_model_settings(&home, &state, &[], &Default::default()).unwrap();
        let reverted = fs::read_to_string(home.join("config.toml")).unwrap().parse::<toml_edit::DocumentMut>().unwrap();
        assert_eq!(reverted["model_context_window"].as_integer(), Some(240000));
        assert_eq!(reverted["model_auto_compact_token_limit"].as_integer(), Some(90000));
        assert!(reverted.get("model_catalog_json").is_none());
        assert_eq!(codexpress_gateway::backups::list(&home, &state).unwrap(), backups, "Model-only sync must not capture auth backups");
        config::apply_model_settings(&home, &state, &[rule("gpt-6.1-sol", 50000, Some(100000))], &Default::default()).unwrap();
        config::restore(&home, &state).unwrap();
        let restored = fs::read_to_string(home.join("config.toml")).unwrap().parse::<toml_edit::DocumentMut>().unwrap();
        assert_eq!(restored["model_provider"].as_str(), Some("custom"));
        assert_eq!(restored["model_context_window"].as_integer(), Some(240000));
        assert_eq!(restored["model_auto_compact_token_limit"].as_integer(), Some(90000));
        assert_eq!(restored["mcp_servers"]["keep"]["command"].as_str(), Some("keep-tool"));
        assert!(restored.get("model_catalog_json").is_none());
    }
}

#[test]
fn model_only_sync_never_adopts_unmanaged_or_missing_codex_homes() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    let result = config::apply_model_settings(&home, &state, &[rule("gpt-6.1-sol", 60000, None)], &Default::default()).unwrap();
    assert_eq!(result["reason"], "unmanaged");
    assert!(!home.exists());
    config::use_official(&home, &state).unwrap();
    fs::remove_file(home.join("config.toml")).unwrap();
    let result = config::apply_model_settings(&home, &state, &[], &Default::default()).unwrap();
    assert_eq!(result["reason"], "missing");
    assert!(!home.join("config.toml").exists());
}

#[test]
fn native_switch_conflicts_and_profile_overrides_never_modify_files() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    for original in [
        "profile = \"work\"\n[profiles.work]\nmodel_provider = \"custom\"\n",
        "profile = \"../outside\"\n",
    ] {
        fs::write(home.join("config.toml"), original).unwrap();
        assert!(config::use_official(&home, &state).is_err());
        assert_eq!(
            fs::read_to_string(home.join("config.toml")).unwrap(),
            original
        );
        assert!(!state.join("config-attachment.json").exists());
    }
    let original = "profile = \"work\"\n";
    fs::write(home.join("config.toml"), original).unwrap();
    fs::write(
        home.join("work.config.toml"),
        "forced_login_method = \"api\"\n",
    )
    .unwrap();
    assert!(config::use_official(&home, &state).is_err());
    fs::remove_file(home.join("work.config.toml")).unwrap();
    config::use_official(&home, &state).unwrap();
    let changed = fs::read_to_string(home.join("config.toml"))
        .unwrap()
        .replace("\"chatgpt\"", "\"api\"");
    fs::write(home.join("config.toml"), &changed).unwrap();
    assert!(config::use_official(&home, &state).is_err());
    assert!(config::attach(&home, &state, 17863, "key").is_err());
    assert!(config::apply_model_settings(&home, &state, &[rule("gpt-6.1-sol", 60000, None)], &Default::default()).is_err());
    assert!(config::restore(&home, &state).is_err());
    assert_eq!(
        fs::read_to_string(home.join("config.toml")).unwrap(),
        changed
    );
}

#[test]
fn pool_aliases_resume_provider_ids_and_restore_original_tables_without_history_edits() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let original = "model_provider = \"custom\"\n[model_providers.custom]\nname = \"Original\"\nbase_url = \"https://custom.invalid/v1\"\nwire_api = \"responses\"\nrequires_openai_auth = true\n[model_providers.second]\nname = \"Second\"\nbase_url = \"https://second.invalid/v1\"\nwire_api = \"responses\"\n[mcp_servers.keep]\ncommand = \"tool\"\n";
    fs::write(home.join("config.toml"), original).unwrap();
    fs::write(home.join("history.jsonl"), "unchanged-conversation").unwrap();
    let origins: Vec<config::ProviderOrigin> = serde_json::from_value(serde_json::json!([
        {"provider_id":"custom","source_id":"api-one","source_identity":"identity-one","base_url":"https://custom.invalid/v1"},
        {"provider_id":"second","source_id":"api-two","source_identity":"identity-two","base_url":"https://second.invalid/v1"}
    ])).unwrap();
    let unconfirmed = config::preview(&home, &state, 17863, "private-local").unwrap();
    assert_eq!(
        unconfirmed["compatibility_provider_ids"],
        serde_json::json!([])
    );
    assert!(unconfirmed["after"]
        .as_str()
        .unwrap()
        .contains("https://custom.invalid/v1"));
    let preview =
        config::preview_with_origins(&home, &state, 17863, "private-local", &[], &origins, &Default::default()).unwrap();
    assert_eq!(
        preview["compatibility_provider_ids"],
        serde_json::json!(["custom", "second"])
    );
    assert!(!preview.to_string().contains("private-local"));
    config::attach_with_origins(&home, &state, 17863, "private-local", &[], &origins, &Default::default()).unwrap();
    let active = fs::read_to_string(home.join("config.toml")).unwrap();
    let doc = active.parse::<toml_edit::DocumentMut>().unwrap();
    for id in ["custom", "second", "codexpress"] {
        assert_eq!(
            doc["model_providers"][id]["base_url"].as_str(),
            Some("http://127.0.0.1:17863/v1")
        );
        assert_eq!(
            doc["model_providers"][id]["requires_openai_auth"].as_bool(),
            Some(false)
        );
        let credential = doc["model_providers"][id]["experimental_bearer_token"]
            .as_str()
            .unwrap();
        if id == "codexpress" {
            assert_eq!(credential, "private-local");
        } else {
            assert_ne!(credential, "private-local");
            let origin = config::confirmed_origin(&state, credential)
                .unwrap()
                .unwrap();
            assert_eq!(origin.provider_id, id);
        }
    }
    // Idempotent application and official roundtrips keep the real originals.
    config::attach_with_origins(&home, &state, 17863, "private-local", &[], &origins, &Default::default()).unwrap();
    config::use_official(&home, &state).unwrap();
    config::attach_with_origins(&home, &state, 17863, "private-local", &[], &origins, &Default::default()).unwrap();
    let active = fs::read_to_string(home.join("config.toml")).unwrap();
    fs::write(home.join("config.toml"), format!("{active}\n[model_providers.new]\nname = \"Added later\"\nbase_url = \"https://new.invalid/v1\"\nwire_api = \"responses\"\n")).unwrap();
    config::restore(&home, &state).unwrap();
    let restored = fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(restored.contains("https://custom.invalid/v1"));
    assert!(restored.contains("https://second.invalid/v1"));
    assert!(restored.contains("https://new.invalid/v1"));
    assert!(restored.contains("command = \"tool\""));
    assert!(!restored.contains("private-local"));
    assert_eq!(
        fs::read_to_string(home.join("history.jsonl")).unwrap(),
        "unchanged-conversation"
    );
    config::attach_with_origins(&home, &state, 17863, "private-local", &[], &origins, &Default::default()).unwrap();
    let active = fs::read_to_string(home.join("config.toml")).unwrap();
    let changed = active.replacen("name = \"Codexpress\"", "name = \"External edit\"", 1);
    fs::write(home.join("config.toml"), &changed).unwrap();
    assert!(config::restore(&home, &state).is_err());
    assert_eq!(
        fs::read_to_string(home.join("config.toml")).unwrap(),
        changed
    );
}

#[test]
fn original_gateway_snapshot_format_remains_compatible() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    fs::create_dir_all(&state).unwrap();
    config::attach(&home, &state, 17863, "key").unwrap();
    let file = state.join("config-attachment.json");
    let mut snapshot: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for key in [
        "applied_provider",
        "owns_table",
        "official_before",
        "applied_official",
    ] {
        snapshot.as_object_mut().unwrap().remove(key);
    }
    assert!(snapshot["applied_table"].is_string());
    fs::write(&file, snapshot.to_string()).unwrap();
    config::use_official(&home, &state).unwrap();
    config::restore(&home, &state).unwrap();
    assert!(!home.join("config.toml").exists());
}

#[test]
fn legacy_managed_catalogs_recover_original_defaults_across_previews_and_repeated_apply() {
    fs::create_dir_all(".runtime").unwrap();
    let root = tempfile::tempdir_in(".runtime").unwrap();
    let home = root.path().join("codex");
    let state = root.path().join("app");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(state.join("model-catalogs")).unwrap();
    let legacy_path = fs::canonicalize(state.join("model-catalogs")).unwrap().join("legacy.json");
    let legacy = serde_json::json!({"models":[{"slug":"gpt-6.2-sol","context_window":900000,
        "max_context_window":900000,"auto_compact_token_limit":800000,"base_instructions":"keep custom instructions",
        "custom_capability":{"keep":true}}]});
    fs::write(&legacy_path, legacy.to_string()).unwrap();
    fs::write(home.join("config.toml"), format!("model='gpt-6.2-sol'\nmodel_catalog_json={:?}\n", legacy_path.to_str().unwrap())).unwrap();
    config::attach(&home, &state, 17863, "fixture-key").unwrap();
    for (window, limit, effective_window, effective_limit) in [
        (900000, 800000, 872000, 784800),
        (200000, 150000, 200000, 150000),
        (800000, 600000, 800000, 600000),
        (900000, 800000, 872000, 784800),
    ] {
        let rules = [rule("gpt-6.2-sol", limit, Some(window))];
        let preview = config::preview_with_rules(&home, &state, 17863, "fixture-key", &rules).unwrap();
        assert_eq!(preview["model_limits"][0]["default_context_window"], 500000);
        assert_eq!(preview["model_limits"][0]["context_window"], effective_window);
        config::apply_model_settings(&home, &state, &rules, &Default::default()).unwrap();
        let catalog = active_catalog(&home);
        let model = &catalog["models"][0];
        assert_eq!(model["default_context_window"], 500000);
        assert_eq!(model["default_auto_compact_token_limit"], Value::Null);
        assert_eq!(model["context_window"], effective_window);
        assert_eq!(model["max_context_window"], effective_window);
        assert_eq!(model["auto_compact_token_limit"], effective_limit);
        assert_eq!(model["base_instructions"], "keep custom instructions");
        assert_eq!(model["custom_capability"], serde_json::json!({"keep":true}));
        assert_eq!(config::apply_model_settings(&home, &state, &rules, &Default::default()).unwrap()["changed"], false);
    }
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(&legacy_path).unwrap()).unwrap(), legacy);
}
