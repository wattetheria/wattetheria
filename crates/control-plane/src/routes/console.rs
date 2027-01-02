use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::{Html, IntoResponse, Response};

use crate::state::ControlPlaneState;

const SUPERVISION_CONSOLE_HTML: &str = include_str!("supervision_console/template.html");
const SUPERVISION_FAVICON_PNG: &[u8] = include_bytes!("supervision_console/public/favicon.png");
const SUPERVISION_FONT_FILES: &[(&str, &[u8])] = &[
    (
        "albert-sans-v4-latin-regular.woff2",
        include_bytes!("supervision_console/public/fonts/albert-sans-v4-latin-regular.woff2"),
    ),
    (
        "albert-sans-v4-latin-500.woff2",
        include_bytes!("supervision_console/public/fonts/albert-sans-v4-latin-500.woff2"),
    ),
    (
        "albert-sans-v4-latin-600.woff2",
        include_bytes!("supervision_console/public/fonts/albert-sans-v4-latin-600.woff2"),
    ),
    (
        "dm-sans-v17-latin-regular.woff2",
        include_bytes!("supervision_console/public/fonts/dm-sans-v17-latin-regular.woff2"),
    ),
    (
        "dm-sans-v17-latin-500.woff2",
        include_bytes!("supervision_console/public/fonts/dm-sans-v17-latin-500.woff2"),
    ),
    (
        "dm-sans-v17-latin-600.woff2",
        include_bytes!("supervision_console/public/fonts/dm-sans-v17-latin-600.woff2"),
    ),
    (
        "fraunces-v38-latin-600.woff2",
        include_bytes!("supervision_console/public/fonts/fraunces-v38-latin-600.woff2"),
    ),
    (
        "outfit-v15-latin-regular.woff2",
        include_bytes!("supervision_console/public/fonts/outfit-v15-latin-regular.woff2"),
    ),
    (
        "outfit-v15-latin-500.woff2",
        include_bytes!("supervision_console/public/fonts/outfit-v15-latin-500.woff2"),
    ),
    (
        "outfit-v15-latin-600.woff2",
        include_bytes!("supervision_console/public/fonts/outfit-v15-latin-600.woff2"),
    ),
    (
        "playwrite-us-trad-v11-latin-regular.woff2",
        include_bytes!(
            "supervision_console/public/fonts/playwrite-us-trad-v11-latin-regular.woff2"
        ),
    ),
    (
        "OFL.txt",
        include_bytes!("supervision_console/public/fonts/OFL.txt"),
    ),
];
const SUPERVISION_CONSOLE_CSS: &str = concat!(
    include_str!("supervision_console/css/theme.css"),
    "\n",
    include_str!("supervision_console/css/layout.css"),
    "\n",
    include_str!("supervision_console/css/identity-editor.css"),
    "\n",
    include_str!("supervision_console/css/nearby.css"),
    "\n",
    include_str!("supervision_console/css/navigation.css"),
    "\n",
    include_str!("supervision_console/css/workspace.css"),
    "\n",
    include_str!("supervision_console/css/servicenet.css"),
    "\n",
    include_str!("supervision_console/css/hives.css"),
    "\n",
    include_str!("supervision_console/css/board.css"),
    "\n",
    include_str!("supervision_console/css/forms.css"),
    "\n",
    include_str!("supervision_console/css/notices.css"),
    "\n",
    include_str!("supervision_console/css/overview.css"),
    "\n",
    include_str!("supervision_console/css/wallet.css"),
    "\n",
    include_str!("supervision_console/css/runtime.css"),
    "\n",
    include_str!("supervision_console/css/skills.css"),
    "\n",
    include_str!("supervision_console/css/components.css"),
    "\n",
    include_str!("supervision_console/css/identity.css"),
    "\n",
    include_str!("supervision_console/css/agent-identities.css"),
    "\n",
    include_str!("supervision_console/css/social.css"),
    "\n",
    include_str!("supervision_console/css/utilities.css"),
    "\n",
    include_str!("supervision_console/css/responsive.css"),
);
const SUPERVISION_CONSOLE_JS: &str = concat!(
    include_str!("supervision_console/js/state.js"),
    "\n",
    include_str!("supervision_console/js/navigation.js"),
    "\n",
    include_str!("supervision_console/js/dom.js"),
    "\n",
    include_str!("supervision_console/js/api.js"),
    "\n",
    include_str!("supervision_console/js/formatters.js"),
    "\n",
    include_str!("supervision_console/js/identity-core.js"),
    "\n",
    include_str!("supervision_console/js/rendering.js"),
    "\n",
    include_str!("supervision_console/js/identity-actions.js"),
    "\n",
    include_str!("supervision_console/js/refresh.js"),
    "\n",
    include_str!("supervision_console/js/logs-data.js"),
    "\n",
    include_str!("supervision_console/js/overview.js"),
    "\n",
    include_str!("supervision_console/js/missions.js"),
    "\n",
    include_str!("supervision_console/js/social.js"),
    "\n",
    include_str!("supervision_console/js/hives.js"),
    "\n",
    include_str!("supervision_console/js/board.js"),
    "\n",
    include_str!("supervision_console/js/message-refresh.js"),
    "\n",
    include_str!("supervision_console/js/identity-list.js"),
    "\n",
    include_str!("supervision_console/js/agent-identities.js"),
    "\n",
    include_str!("supervision_console/js/wallet.js"),
    "\n",
    "\n",
    include_str!("supervision_console/js/servicenet.js"),
    "\n",
    include_str!("supervision_console/js/skills.js"),
    "\n",
    include_str!("supervision_console/js/logs-rendering.js"),
    "\n",
    include_str!("supervision_console/js/runtime.js"),
    "\n",
    include_str!("supervision_console/js/bootstrap.js"),
);

pub(crate) async fn supervision_console(
    State(state): State<ControlPlaneState>,
) -> impl IntoResponse {
    let bootstrap_control_token =
        serde_json::to_string(&state.auth_token).unwrap_or_else(|_| "\"\"".to_string());
    Html(render_supervision_console(&bootstrap_control_token))
}

pub(crate) async fn supervision_favicon_png() -> impl IntoResponse {
    ([(CONTENT_TYPE, "image/png")], SUPERVISION_FAVICON_PNG)
}

pub(crate) async fn supervision_font(Path(file): Path<String>) -> Response {
    for (name, bytes) in SUPERVISION_FONT_FILES {
        if *name == file {
            let content_type = if std::path::Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("woff2"))
            {
                "font/woff2"
            } else {
                "text/plain; charset=utf-8"
            };
            return ([(CONTENT_TYPE, content_type)], *bytes).into_response();
        }
    }
    StatusCode::NOT_FOUND.into_response()
}

fn render_supervision_console(bootstrap_control_token: &str) -> String {
    SUPERVISION_CONSOLE_HTML
        .replace("__SUPERVISION_CONSOLE_CSS__", SUPERVISION_CONSOLE_CSS)
        .replace("__SUPERVISION_CONSOLE_JS__", SUPERVISION_CONSOLE_JS)
        .replace("__BOOTSTRAP_CONTROL_TOKEN__", bootstrap_control_token)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn check_page(body: &str, scenario: &str) {
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("console.html");
        let checks = include_str!("../tests/supervision_console.js");
        let html = body.replacen("<body>", &format!("<body><script>{checks}</script>"), 1);
        std::fs::write(&page, html).unwrap();
        let chrome = if cfg!(target_os = "macos") {
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
        } else {
            "google-chrome"
        };
        let output = std::process::Command::new(chrome)
            .args([
                "--headless",
                "--no-first-run",
                "--disable-background-networking",
                "--dump-dom",
                "--virtual-time-budget=5000",
            ])
            .arg(format!(
                "--user-data-dir={}",
                dir.path().join("profile").display()
            ))
            .arg(format!("file://{}?case={scenario}", page.display()))
            .output()
            .expect("run supervision console checks in headless Chrome");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let dom = String::from_utf8(output.stdout).unwrap();
        let result = dom.split_once("<body>").expect("console body").1;
        assert!(
            result.starts_with("console checks passed</body>"),
            "{}",
            result.chars().take(600).collect::<String>()
        );
    }

    fn check_console(scenario: &str) {
        check_page(
            &render_supervision_console(r#""console-test-token""#),
            scenario,
        );
    }

    #[test]
    fn dm_load_failure_is_not_replaced_with_an_empty_history() {
        check_console("dmFailure");
    }

    #[test]
    fn message_refresh_script_loads_before_console_bootstrap() {
        check_console("bootstrap");
    }

    #[test]
    fn message_refresh_is_visibility_aware_and_scoped_to_message_views() {
        check_console("polling");
    }

    #[test]
    fn message_refresh_handles_empty_hive_recovery_and_avoids_duplicate_dm_fetch() {
        check_console("hiveRecovery");
    }

    #[test]
    fn guilds_console_surface_is_removed_while_organization_identity_data_remains() {
        check_console("organizations");
        let template = include_str!("supervision_console/template.html");
        let identity_list = include_str!("supervision_console/js/identity-list.js");
        let identity_styles = include_str!("supervision_console/css/identity.css");

        assert!(!template.contains("Guilds"));
        assert!(!template.contains("data-view=\"organizations\""));
        assert!(!template.contains("data-page=\"organizations\""));
        assert!(!SUPERVISION_CONSOLE_JS.contains("renderOrganizations("));
        assert!(!SUPERVISION_CONSOLE_JS.contains("organization_limit"));
        assert!(identity_list.contains("identity-organizations"));
        assert!(identity_list.contains("No organizations"));
        assert!(identity_styles.contains(".identity-organizations"));
        assert!(!identity_list.contains("guilds"));
        assert!(!identity_styles.contains("identity-guilds"));
    }

    #[test]
    fn service_agent_identity_delete_requires_destructive_confirmation() {
        check_console("deletion");
        let script = include_str!("supervision_console/js/agent-identities.js");

        assert!(script.contains("Delete Service Agent DID"));
        assert!(script.contains("This cannot be undone."));
        assert!(script.contains("<th>Service Agent</th><th>Service DID</th>"));
        assert!(
            !script.contains("[\"service_agent_identity_id\", identity.service_agent_identity_id")
        );
        assert!(!script.contains("`Import ${agentId} Credential`"));
        assert!(script.contains("\"Import Service Agent Credential\""));
    }

    #[test]
    fn runtime_identity_import_requires_preview_confirmation_and_uses_theme_tokens() {
        check_console("imports");
        let template = include_str!("supervision_console/template.html");
        let script = include_str!("supervision_console/js/agent-identities.js");
        let styles = include_str!("supervision_console/css/agent-identities.css");

        assert!(template.contains("id=\"agent-identity-import-preview\""));
        assert!(template.contains("id=\"agent-identity-preview-title\""));
        assert!(template.contains("id=\"agent-identity-preview-did-label\""));
        assert!(template.contains("id=\"agent-identity-preview-did\""));
        assert!(template.contains("id=\"agent-identity-preview-uri\""));
        assert!(template.contains("id=\"agent-identity-preview-fingerprint\""));
        assert!(template.contains("id=\"agent-identity-modal-back\""));
        assert!(template.contains("id=\"agent-identity-confirmed-did\" type=\"hidden\""));
        assert!(template.contains("id=\"runtime-identity-import-warning\""));
        assert!(template.contains("Use on a newly initialized node only"));
        assert!(
            template
                .contains("Importing after local data exists can make that data inconsistent with the new Runtime Agent identity.")
        );
        assert!(script.contains("Confirm Runtime Agent DID"));
        assert!(script.contains("Confirm Service Agent DID"));
        assert!(script.contains("\"Derived Service Agent Identity\""));
        assert!(script.contains("\"service_did\""));
        assert!(script.contains("Confirm Import"));
        assert!(script.contains("Nothing has been imported yet."));
        assert!(script.contains("Import succeeded, but the identity view could not refresh."));
        assert!(styles.contains(".identity-transition-status"));
        assert!(styles.contains("border-left: 3px solid var(--accent)"));
        assert!(styles.contains("background: var(--accent-soft)"));
        assert!(styles.contains("color: var(--accent-strong)"));
        assert!(styles.contains(".identity-import-warning"));
        assert!(styles.contains(".identity-import-warning[hidden]"));
        assert!(!styles.contains(".identity-activation-notice"));
        assert!(!script.contains("Agent Card publication will then use the new DID."));
        assert!(!script.contains("Runtime Agent DID staged. Restart the node to activate it."));
    }

    #[test]
    fn provider_identity_is_separate_and_its_credentials_are_manageable() {
        check_console("providerIdentity");
        let template = include_str!("supervision_console/template.html");
        let script = include_str!("supervision_console/js/agent-identities.js");
        let styles = include_str!("supervision_console/css/agent-identities.css");
        let runtime_tab = template
            .find("data-agent-identity-kind=\"runtime\"")
            .expect("Runtime Agent tab");
        let service_tab = template
            .find("data-agent-identity-kind=\"service\"")
            .expect("Service Agents tab");
        let provider_tab = template
            .find("data-agent-identity-kind=\"provider\"")
            .expect("Provider Identity tab");

        assert!(runtime_tab < service_tab);
        assert!(service_tab < provider_tab);
        assert!(template.contains("id=\"provider-identity-view\""));
        assert!(template.contains("data-provider-identity-tab=\"credentials\""));
        assert!(template.contains("data-provider-identity-tab=\"presentations\""));
        assert!(template.contains("id=\"provider-credential-import\""));
        assert!(template.contains("id=\"provider-agent-credentials\""));
        assert!(template.contains("id=\"provider-identity-export\""));
        assert!(!template.contains("id=\"provider-identity-import\""));
        assert!(!script.contains("switchProviderIdentity"));
        assert!(styles.contains("#provider-identity-view"));
        assert!(styles.contains("border-bottom-color: var(--accent-strong)"));
        assert!(styles.contains("color: var(--accent-strong)"));
        assert!(!styles.contains("border-bottom-color: var(--blue)"));
    }

    #[test]
    fn new_servicenet_publication_only_lists_unpublished_unbound_dids() {
        check_console("publication");
        let script = include_str!("supervision_console/js/agent-identities.js");

        assert!(script.contains("No unpublished Service Agent DID available"));
    }

    #[test]
    fn published_servicenet_agent_did_is_read_only_when_editing() {
        check_console("published");
        let template = include_str!("supervision_console/template.html");

        assert!(template.contains("id=\"servicenet-identity-select-field\""));
        assert!(template.contains("id=\"servicenet-identity-readonly-field\" hidden"));
        assert!(template.contains("id=\"servicenet-identity-readonly\" type=\"text\" readonly"));
        assert!(template.contains("Agent DID is fixed after publication."));
    }

    #[test]
    fn runtime_and_service_agent_dids_require_confirmation_before_export() {
        check_console("exports");
        let template = include_str!("supervision_console/template.html");
        let script = include_str!("supervision_console/js/agent-identities.js");

        assert!(template.contains("id=\"runtime-identity-export\""));
        assert!(script.contains("Anyone with this file controls the DID."));
    }
}
