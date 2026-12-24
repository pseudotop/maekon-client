use super::*;
use crate::ports::acp_discovery::{AcpConfigOptionValue, AcpModeOption};

fn mode(id: &str) -> AcpModeOption {
    AcpModeOption {
        id: id.to_string(),
        name: id.to_string(),
        description: None,
    }
}

fn option(id: &str, category: Option<&str>, current: &str, values: &[&str]) -> AcpConfigOption {
    AcpConfigOption {
        id: id.to_string(),
        name: id.to_string(),
        category: category.map(str::to_string),
        current_value: Some(current.to_string()),
        options: values
            .iter()
            .map(|value| AcpConfigOptionValue {
                value: (*value).to_string(),
                name: (*value).to_string(),
                description: None,
            })
            .collect(),
    }
}

fn discovery(current_mode: &str, config_options: Vec<AcpConfigOption>) -> AcpSurfaceDiscovery {
    AcpSurfaceDiscovery {
        surface_id: "provider_surface.google.antigravity_acp".to_string(),
        protocol_version: Some(1),
        agent_name: None,
        agent_version: None,
        supports_image_prompts: false,
        current_model_id: None,
        available_models: Vec::new(),
        current_mode_id: Some(current_mode.to_string()),
        available_modes: vec![mode("default"), mode("bypassPermissions"), mode("plan")],
        config_options,
    }
}

fn values(option: &AcpConfigOption) -> Vec<&str> {
    option
        .options
        .iter()
        .map(|value| value.value.as_str())
        .collect()
}

#[test]
fn keeps_approvals_allows_only_modes_that_still_ask() {
    for allowed in ["default", "plan", "ask", "read-only", " Plan ", "READ-ONLY"] {
        assert!(keeps_approvals(allowed), "{allowed} keeps approvals");
    }
    for refused in [
        "bypassPermissions",
        "acceptEdits",
        "yolo",
        "autoEdit",
        "full-access",
        "code",
        "planner",
        "",
    ] {
        assert!(!keeps_approvals(refused), "{refused} is refused");
    }
}

#[test]
fn mode_to_apply_returns_a_trimmed_mode_only_when_it_keeps_approvals() {
    assert_eq!(mode_to_apply(Some(" plan ")), Some("plan"));
    assert_eq!(mode_to_apply(Some("default")), Some("default"));
    assert_eq!(mode_to_apply(Some("bypassPermissions")), None);
    assert_eq!(mode_to_apply(Some("   ")), None);
    assert_eq!(mode_to_apply(None), None);
}

#[test]
fn retain_drops_refused_modes_from_the_list_and_mode_options_only() {
    let mut found = discovery(
        "bypassPermissions",
        vec![
            option("mode", None, "yolo", &["default", "yolo"]),
            option("agent_mode", Some("mode"), "plan", &["plan", "acceptEdits"]),
            option(
                "thought_level",
                Some("thought_level"),
                "high",
                &["low", "high"],
            ),
        ],
    );

    retain_approval_keeping_modes(&mut found);

    let modes: Vec<&str> = found
        .available_modes
        .iter()
        .map(|mode| mode.id.as_str())
        .collect();
    assert_eq!(modes, ["default", "plan"]);
    assert_eq!(found.current_mode_id, None);
    // Matched by id, refused current value cleared.
    assert_eq!(values(&found.config_options[0]), ["default"]);
    assert_eq!(found.config_options[0].current_value, None);
    // Matched by category, allowed current value kept.
    assert_eq!(values(&found.config_options[1]), ["plan"]);
    assert_eq!(
        found.config_options[1].current_value.as_deref(),
        Some("plan")
    );
    // Not a mode option: left alone.
    assert_eq!(values(&found.config_options[2]), ["low", "high"]);
    assert_eq!(
        found.config_options[2].current_value.as_deref(),
        Some("high")
    );
}

#[test]
fn retain_keeps_an_allowed_current_mode() {
    let mut found = discovery("plan", Vec::new());

    retain_approval_keeping_modes(&mut found);

    assert_eq!(found.current_mode_id.as_deref(), Some("plan"));
}
