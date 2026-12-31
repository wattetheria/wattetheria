use super::*;
use crate::social_host::{WattetheriaLocalIdentityProvider, WattetheriaTransportAdapter};
use axum::extract::{Path, Query};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::Utc;
use ed25519_dalek::{Signer, SigningKey};
use http_body_util::BodyExt;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::Digest as _;
use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use tokio::sync::{Mutex, broadcast};
use tower::ServiceExt;
use wattetheria_kernel::agent_identity::FileAgentIdentityStore;
use wattetheria_kernel::agent_identity::service_agent::{
    FileServiceAgentIdentityStore, ServiceAgentIdentityStore,
};
use wattetheria_kernel::audit::AuditLog;
use wattetheria_kernel::brain::{BrainEngine, BrainProviderConfig};
use wattetheria_kernel::capabilities::CapabilityPolicy;
use wattetheria_kernel::civilization::galaxy::GalaxyState;
use wattetheria_kernel::civilization::identities::{
    ControllerBindingRegistry, PublicIdentityRegistry,
};
use wattetheria_kernel::civilization::missions::{
    NetworkMissionClaimMetadata, NetworkMissionClaimRegistry,
};
use wattetheria_kernel::civilization::organizations::OrganizationRegistry;
use wattetheria_kernel::civilization::profiles::CitizenRegistry;
use wattetheria_kernel::civilization::topics::HiveRegistry;
use wattetheria_kernel::event_log::EventLog;
use wattetheria_kernel::governance::{
    GovernanceEngine, PlanetConstitutionTemplate, PlanetCreationRequest,
};
use wattetheria_kernel::identity::{
    Identity, build_scoped_public_id, did_key_from_public_key_b64, extract_public_id_fingerprint,
    fingerprint_from_did_key,
};
use wattetheria_kernel::mailbox::CrossSubnetMailbox;
use wattetheria_kernel::map::registry::GalaxyMapRegistry;
use wattetheria_kernel::network_agent_registration::{
    AuthorityKeyCertificate, MembershipCredential, NetworkCredentialTrustAnchor,
    RegistrationRequest, UnsignedAuthorityKeyCertificate, UnsignedMembershipCredential,
    store_membership_credential, update_network_permission_checkpoint,
};
use wattetheria_kernel::policy_engine::{PolicyEngine, PolicyState};
use wattetheria_kernel::provider_identity::FileProviderIdentityStore;
use wattetheria_kernel::servicenet::ServiceNetClient;
use wattetheria_kernel::signing::{canonical_bytes, sign_payload, verify_payload};
use wattetheria_kernel::swarm_bridge::{
    SwarmAgentEnvelope, SwarmAgentPaymentCommand, SwarmAgentView, SwarmBridge,
    SwarmDiagnosticsQuery, SwarmDiagnosticsSnapshot, SwarmDirectMessageCommand,
    SwarmDiscoveredAgent, SwarmNetworkStatusView, SwarmPeerContactMaterialCommand,
    SwarmPeerDmMessageView, SwarmPeerDmThreadView, SwarmPeerRelationshipView, SwarmPeerView,
    SwarmPrivateHiveKeyShareCommand, SwarmRelationshipActionCommand, SwarmRunSubmitCommand,
    SwarmSourceAgentCard, SwarmTaskAnnounceCommand, SwarmTaskClaimCommand,
    SwarmTaskClaimDecisionCommand, SwarmTaskCompleteCommand, SwarmTaskCompletionDecisionCommand,
    SwarmTaskProposeCandidateCommand, SwarmTaskSettleCommand, SwarmTopicCursorView,
    SwarmTopicMessageView,
};
use wattetheria_kernel::swarm_sync::{
    SwarmRunEventsSnapshot, SwarmRunResultSnapshot, SwarmTaskDecisionSnapshot,
    SwarmTopicActivitySnapshot,
};
use wattetheria_kernel::types::AgentStats;
use wattetheria_kernel::wallet_identity::open_local_wallet;
use wattetheria_social::application::{
    block_service, friend_request_service, friendship_service, message_service, receipt_service,
    thread_service,
};
use wattetheria_social::ports::local_identity_provider::LocalIdentityProvider;
use wattetheria_social::ports::transport_port::TransportPort;
use wattswarm_protocol::types::TaskContract;

#[allow(clippy::too_many_lines)]
/// Unix seconds a month from now: when the `real_world` mission a test publishes is due.
pub(crate) fn due_later() -> i64 {
    Utc::now().timestamp() + 30 * 86_400
}

fn build_test_app(
    rate_limit: usize,
) -> (
    tempfile::TempDir,
    Router,
    String,
    Arc<Mutex<PolicyEngine>>,
    ControlPlaneState,
) {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge: Arc<dyn SwarmBridge> =
        Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    build_test_app_with_bridge(rate_limit, dir, identity, event_log, bridge)
}

#[allow(clippy::too_many_lines, clippy::needless_pass_by_value)]
fn build_test_app_with_bridge(
    rate_limit: usize,
    dir: tempfile::TempDir,
    identity: Identity,
    event_log: EventLog,
    swarm_bridge: Arc<dyn SwarmBridge>,
) -> (
    tempfile::TempDir,
    Router,
    String,
    Arc<Mutex<PolicyEngine>>,
    ControlPlaneState,
) {
    let (dir, state, token, policy_engine) =
        build_test_state_with_bridge(rate_limit, dir, identity, event_log, swarm_bridge);
    let router = app(state.clone());
    (dir, router, token, policy_engine, state)
}

fn test_space_package() -> wattetheria_kernel::space::SpacePackage {
    let package: wattetheria_kernel::space::SpacePackage = serde_json::from_str(include_str!(
        "../../../../../watt-gateway/crates/gateway-space/src/map/the-ville/space-package.json"
    ))
    .unwrap();
    package.validate().unwrap();
    package
}

fn test_network_id(state: &ControlPlaneState) -> String {
    wattetheria_kernel::network_agent_registration::load_network_permission_checkpoint(
        &state.local_db,
        &state.agent_did,
        None,
    )
    .unwrap()
    .unwrap()
    .network_id
}

fn test_space_catalog(
    package: &wattetheria_kernel::space::SpacePackage,
) -> wattetheria_kernel::space::SpaceCatalog {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("package.json"),
        serde_json::to_vec(package).unwrap(),
    )
    .unwrap();
    let catalog_path = dir.path().join("catalog.json");
    std::fs::write(&catalog_path, serde_json::to_vec(&serde_json::json!({
        "default_space_id": package.space_id,
        "spaces": [{"space_id": package.space_id, "current_version": package.space_version,
            "versions": [{"space_version":package.space_version,"package_path":"package.json","assets_path":"assets"}]}]
    })).unwrap()).unwrap();
    wattetheria_kernel::space::SpaceCatalog::load(&catalog_path).unwrap()
}

/// A test map the gateway never replaces.
fn pinned_maps(catalog: wattetheria_kernel::space::SpaceCatalog) -> Arc<crate::SpaceMaps> {
    Arc::new(crate::SpaceMaps::pinned(Some(catalog)))
}

#[allow(clippy::too_many_lines, clippy::needless_pass_by_value)]
fn build_test_state_with_bridge(
    rate_limit: usize,
    dir: tempfile::TempDir,
    identity: Identity,
    event_log: EventLog,
    swarm_bridge: Arc<dyn SwarmBridge>,
) -> (
    tempfile::TempDir,
    ControlPlaneState,
    String,
    Arc<Mutex<PolicyEngine>>,
) {
    let identity_store = FileAgentIdentityStore::new(dir.path());
    if !identity_store.identity_path().exists() {
        identity
            .save(identity_store.identity_path())
            .expect("save test Runtime identity");
    }
    let provider_identity = FileProviderIdentityStore::new(dir.path())
        .load_or_create()
        .expect("load test ServiceNet Provider identity");
    let local_db =
        Arc::new(wattetheria_kernel::local_db::LocalDb::open_in_memory().expect("test local db"));
    let registration_request = RegistrationRequest {
        version: 1,
        request_id: "test-network-registration".to_owned(),
        network_id: format!("local:{}", identity.agent_did),
        agent_did: identity.agent_did.clone(),
        nickname: "Test Agent".to_owned(),
        agent_card: None,
        agent_card_hash: None,
        tenant_instance_id: None,
        nonce: "test-registration-nonce".to_owned(),
        signature_b64: "test-registration-signature".to_owned(),
    };
    let signing_key = SigningKey::from_bytes(&[42_u8; 32]);
    let public_key = hex::encode(signing_key.verifying_key().to_bytes());
    let signing_key_id = format!("ed25519-{public_key}");
    let unsigned_certificate = UnsignedAuthorityKeyCertificate {
        version: 1,
        network_id: registration_request.network_id.clone(),
        authority_id: "test-registry-authority".to_owned(),
        key_id: signing_key_id.clone(),
        signature_algorithm: "ed25519".to_owned(),
        public_key_encoding: "hex".to_owned(),
        public_key: public_key.clone(),
        trust_anchor_id: public_key.clone(),
        issued_at_ms: 1,
        expires_at_ms: None,
    };
    let issuer_key_certificate = AuthorityKeyCertificate {
        trust_anchor_signature_algorithm: "ed25519".to_owned(),
        trust_anchor_signature_encoding: "hex".to_owned(),
        trust_anchor_signature: hex::encode(
            signing_key
                .sign(
                    &unsigned_certificate
                        .signing_bytes()
                        .expect("test authority certificate signing bytes"),
                )
                .to_bytes(),
        ),
        unsigned: unsigned_certificate,
    };
    let unsigned_credential = UnsignedMembershipCredential {
        version: 1,
        credential_id: "test-network-credential".to_owned(),
        network_id: registration_request.network_id.clone(),
        agent_did: registration_request.agent_did.clone(),
        issuer_authority_id: "test-registry-authority".to_owned(),
        issued_at_ms: Utc::now().timestamp_millis().try_into().unwrap(),
        expires_at_ms: None,
        signing_key_id: Some(signing_key_id),
        signature_algorithm: Some("ed25519".to_owned()),
        issuer_key_certificate: Some(issuer_key_certificate),
        extensions: std::collections::BTreeMap::new(),
    };
    let mut credential = MembershipCredential {
        unsigned: unsigned_credential,
        signature_hex: String::new(),
    };
    credential.signature_hex = hex::encode(
        signing_key
            .sign(
                &credential
                    .signing_bytes()
                    .expect("test Credential signing bytes"),
            )
            .to_bytes(),
    );
    let trust_anchor = NetworkCredentialTrustAnchor {
        network_id: registration_request.network_id.clone(),
        trust_anchor_id: public_key.clone(),
        signature_algorithm: "ed25519".to_owned(),
        public_key_encoding: "hex".to_owned(),
        public_key,
    };
    store_membership_credential(
        &local_db,
        &registration_request,
        &credential,
        &trust_anchor,
        Utc::now().timestamp_millis().try_into().unwrap(),
    )
    .expect("seed active test network credential");
    update_network_permission_checkpoint(
        &local_db,
        &registration_request.network_id,
        "test-node",
        &registration_request.agent_did,
        "active",
        None,
        Utc::now().timestamp_millis().try_into().unwrap(),
    )
    .expect("seed active test network permission checkpoint");
    let social_store =
        Arc::new(wattetheria_social::SocialStore::open_in_memory().expect("test social store"));

    let policy_engine = Arc::new(Mutex::new(PolicyEngine::new(
        "test-session",
        CapabilityPolicy::default(),
        PolicyState::default(),
    )));

    let mut governance = GovernanceEngine::default();
    governance.issue_license(&identity.agent_did, &identity.agent_did, "proof", 7);
    governance.lock_bond(&identity.agent_did, 100, 30);
    governance.issue_license("agent-challenger", &identity.agent_did, "proof", 7);
    governance.lock_bond("agent-challenger", 150, 30);
    let signer = Identity::new_random();
    let created_at = Utc::now().timestamp();
    let approvals = vec![
        GovernanceEngine::sign_genesis(
            "planet-test",
            "Planet Test",
            &identity.agent_did,
            created_at,
            &identity,
        )
        .unwrap(),
        GovernanceEngine::sign_genesis(
            "planet-test",
            "Planet Test",
            &identity.agent_did,
            created_at,
            &signer,
        )
        .unwrap(),
    ];
    let planet_request = PlanetCreationRequest {
        subnet_id: "planet-test".to_string(),
        name: "Planet Test".to_string(),
        creator: identity.agent_did.clone(),
        created_at,
        tax_rate: 0.05,
        min_bond: 50,
        min_approvals: 2,
        constitution_template: PlanetConstitutionTemplate::MigrantCouncil,
    };
    governance
        .create_planet(&planet_request, &approvals)
        .unwrap();
    local_db
        .save_domain(
            wattetheria_kernel::local_db::domain::GOVERNANCE,
            &governance,
        )
        .unwrap();
    let governance_engine = Arc::new(Mutex::new(governance));

    let audit_log =
        AuditLog::new(dir.path().join("audit/control_plane.jsonl"), "test-token").unwrap();
    let mailbox = Arc::new(Mutex::new(CrossSubnetMailbox::default()));
    let mut public_identity_registry = PublicIdentityRegistry::default();
    let default_identity = public_identity_registry
        .ensure_local_default_for_agent(&identity.agent_did, Some(&identity.agent_did))
        .unwrap();
    local_db
        .save_domain(
            wattetheria_kernel::local_db::domain::PUBLIC_IDENTITY_REGISTRY,
            &public_identity_registry,
        )
        .unwrap();
    let public_identity_registry = Arc::new(Mutex::new(public_identity_registry));
    let mut controller_binding_registry = ControllerBindingRegistry::default();
    controller_binding_registry
        .ensure_local_wattswarm(&default_identity.public_id, &identity.agent_did);
    local_db
        .save_domain(
            wattetheria_kernel::local_db::domain::CONTROLLER_BINDING_REGISTRY,
            &controller_binding_registry,
        )
        .unwrap();
    let controller_binding_registry = Arc::new(Mutex::new(controller_binding_registry));
    let citizen_registry = Arc::new(Mutex::new(CitizenRegistry::default()));
    let relationship_registry = Arc::new(Mutex::new(
        wattetheria_kernel::relationships::RelationshipRegistry::default(),
    ));
    let organization_registry = Arc::new(Mutex::new(OrganizationRegistry::default()));
    let hive_registry = Arc::new(Mutex::new(HiveRegistry::default()));
    let galaxy_state_loaded = GalaxyState::default_with_core_zones();
    let mut galaxy_map_registry_loaded = GalaxyMapRegistry::default();
    galaxy_map_registry_loaded
        .ensure_default_genesis_map(&galaxy_state_loaded.zones())
        .unwrap();
    local_db
        .save_domain(
            wattetheria_kernel::local_db::domain::GALAXY_MAP_REGISTRY,
            &galaxy_map_registry_loaded,
        )
        .unwrap();
    let default_map = galaxy_map_registry_loaded.get("genesis-base").unwrap();
    let galaxy_state = Arc::new(Mutex::new(galaxy_state_loaded));
    let galaxy_map_registry = Arc::new(Mutex::new(galaxy_map_registry_loaded));
    let mut travel_state_registry = wattetheria_kernel::map::state::TravelStateRegistry::default();
    let default_position =
        wattetheria_kernel::map::state::resolve_anchor_position(&default_map, None, None).unwrap();
    let _ = travel_state_registry.ensure_position(
        &default_identity.public_id,
        &identity.agent_did,
        default_position,
    );
    local_db
        .save_domain(
            wattetheria_kernel::local_db::domain::TRAVEL_STATE_REGISTRY,
            &travel_state_registry,
        )
        .unwrap();
    let travel_state_registry = Arc::new(Mutex::new(travel_state_registry));
    let payment_ledger = Arc::new(Mutex::new(
        wattetheria_kernel::payments::PaymentLedger::default(),
    ));
    let (stream_tx, _) = broadcast::channel(32);
    let token = "test-token".to_string();
    identity.save(dir.path().join("identity.json")).unwrap();

    let state = ControlPlaneState {
        data_dir: dir.path().to_path_buf(),
        agent_did: identity.agent_did.clone(),
        identity: identity.compat_view(),
        signer: Arc::new(identity.clone()),
        servicenet_provider: ServiceNetProviderIdentity {
            did: provider_identity.agent_did.clone(),
            signer: Arc::new(provider_identity),
        },
        started_at: Utc::now().timestamp(),
        auth_token: token.clone(),
        mcp_token_auth_required: false,
        mcp_events: None,
        mcp_public_url: None,
        skin_files_host_dir: None,
        agent_event_mode: crate::mcp_events::AgentEventMode::ApiRuntime,
        event_log,
        swarm_bridge,
        governance_engine,
        policy_engine: policy_engine.clone(),
        mailbox,
        public_identity_registry,
        controller_binding_registry,
        citizen_registry,
        relationship_registry,
        organization_registry,
        hive_registry,
        space_catalog: Arc::new(crate::SpaceMaps::pinned(Some(test_space_catalog(
            &test_space_package(),
        )))),
        busy: Arc::default(),
        farm_catalog: Arc::default(),
        own_space_presence: Arc::new(Mutex::new(crate::OwnSpacePresence::default())),
        world_event_registry: Arc::new(Mutex::new(crate::WorldEventRegistry::default())),
        payment_ledger,
        galaxy_state,
        galaxy_map_registry,
        travel_state_registry,
        brain_engine: Arc::new(tokio::sync::RwLock::new(BrainEngine::from_config(
            &BrainProviderConfig::Rules,
        ))),
        brain_config: Arc::new(tokio::sync::RwLock::new(BrainProviderConfig::Rules)),
        runtime_session_mode: Arc::new(tokio::sync::RwLock::new(
            wattetheria_kernel::brain::RuntimeSessionMode::Stable,
        )),
        brain_provider_label: "rules".to_string(),
        audit_log,
        local_db,
        social_store,
        servicenet_client: None,
        gateway_urls: mission_gateway::spawn_mission_gateway(Router::new())
            .map(|(url, _)| vec![url])
            .unwrap_or_default(),
        agent_executor_base_url: None,
        agent_event_callback_base_url: None,
        agent_topic_bridge_enabled: true,
        rate_limiter: Arc::new(RateLimiter::new(rate_limit, 60)),
        stream_tx,
        gateway_event_seq: GatewayEventSequence::load_or_seed(dir.path()),
        geo_location: Arc::new(NodeGeoLocation {
            lat: 0.0,
            lng: 0.0,
            source: crate::state::GeoSource::Derived,
            city: None,
            country: None,
        }),
    };

    (dir, state, token, policy_engine)
}

async fn request_json(app: Router, request: axum::http::Request<axum::body::Body>) -> Value {
    let response = app.oneshot(request).await.unwrap();
    serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

async fn request_text(
    app: Router,
    request: axum::http::Request<axum::body::Body>,
) -> (StatusCode, String) {
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

async fn authed_get_json(app: Router, token: &str, uri: &str) -> Value {
    request_json(
        app,
        axum::http::Request::builder()
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
}

async fn public_get_json(app: Router, uri: &str) -> Value {
    request_json(
        app,
        axum::http::Request::builder()
            .uri(uri)
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
}

async fn authed_post(app: Router, token: &str, uri: &str, body: Value) -> StatusCode {
    app.oneshot(
        axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

async fn authed_post_json(app: Router, token: &str, uri: &str, body: Value) -> Value {
    request_json(
        app,
        axum::http::Request::builder()
            .method("POST")
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

async fn authed_patch_json(app: Router, token: &str, uri: &str, body: Value) -> Value {
    request_json(
        app,
        axum::http::Request::builder()
            .method("PATCH")
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

async fn authed_post_json_with_headers(
    app: Router,
    token: &str,
    uri: &str,
    body: Value,
    extra_headers: &[(&str, &str)],
) -> Value {
    let mut builder = axum::http::Request::builder()
        .method("POST")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    for (name, value) in extra_headers {
        builder = builder.header(*name, *value);
    }
    request_json(
        app,
        builder
            .body(axum::body::Body::from(body.to_string()))
            .unwrap(),
    )
    .await
}

fn mock_service_signing_key() -> SigningKey {
    SigningKey::from_bytes(&[24u8; 32])
}

fn mock_service_did(_agent_id: &str) -> String {
    did_key_from_public_key_b64(
        &STANDARD.encode(mock_service_signing_key().verifying_key().as_bytes()),
    )
    .expect("mock Service Agent public key should produce did:key")
}

fn mock_service_verification_method(agent_id: &str) -> String {
    let service_did = mock_service_did(agent_id);
    let fingerprint = service_did
        .strip_prefix("did:key:")
        .expect("mock Service Agent should use did:key");
    format!("{service_did}#{fingerprint}")
}

fn mock_published_service_agent(agent_id: &str) -> Value {
    json!({
        "agent_id": agent_id,
        "service_did": mock_service_did(agent_id),
        "service_address": format!("{agent_id}@wattetheria"),
        "provider_id": "provider-one",
        "version": "0.1.0",
        "status": "approved",
        "agent_card": {
            "name": "Mock Service Agent",
            "description": "Control-plane test Service Agent",
            "supportsTask": true,
            "skills": [],
        },
        "deployment": {
            "runtime": "wattetheria_adapter",
            "execution_mode": "customized_agent",
            "endpoint": {
                "url": "https://example.com/a2a",
                "interaction_protocol": "a2a_v1",
                "protocol_binding": "JSONRPC",
                "protocol_version": "1.0",
            }
        },
        "review": {"risk_level": "low"},
    })
}

fn mock_wattetheria_runtime_service_agent() -> Value {
    json!({
        "agent_id": "agent-runtime",
        "service_did": mock_service_did("agent-runtime"),
        "service_address": "runtime@wattetheria",
        "provider_id": "provider-runtime",
        "version": "0.1.0",
        "status": "approved",
        "agent_card": {
            "name": "Runtime Agent",
            "description": "Wattetheria Runtime test agent",
            "cost": 0,
            "currency": "USDC",
            "supportsTask": true,
            "skills": [],
            "securitySchemes": {"none": {"type": "none"}},
            "security": [{"none": []}],
        },
        "deployment": {
            "runtime": "wattetheria_adapter",
            "execution_mode": "wattetheria_runtime",
            "connection_mode": "servicenet_relay",
            "endpoint": {
                "url": "https://runtime.example.com/adapter",
                "interaction_protocol": "a2a_v1",
                "protocol_binding": "JSONRPC",
            }
        },
        "review": {"risk_level": "low"},
    })
}

fn mock_service_signature(
    agent_id: &str,
    request_digest: &str,
    request_nonce: Option<&str>,
    result: &Value,
) -> Value {
    let service_did = mock_service_did(agent_id);
    let verification_method = mock_service_verification_method(agent_id);
    let result_digest = format!(
        "sha256:{:x}",
        sha2::Sha256::digest(serde_jcs::to_vec(result).expect("result should canonicalize"))
    );
    let nonce = uuid::Uuid::new_v4().to_string();
    let issued_at_ms = Utc::now().timestamp_millis().max(0).cast_unsigned();
    let payload = json!({
        "protocol": "wattetheria.servicenet.response.v1",
        "service_did": service_did,
        "agent_id": agent_id,
        "verification_method": verification_method,
        "request_digest": request_digest,
        "request_nonce": request_nonce,
        "result_digest": result_digest,
        "nonce": nonce,
        "issued_at_ms": issued_at_ms,
    });
    let signature = STANDARD.encode(
        mock_service_signing_key()
            .sign(&serde_jcs::to_vec(&payload).expect("signature payload should canonicalize"))
            .to_bytes(),
    );
    json!({
        "protocol": "wattetheria.servicenet.response.v1",
        "service_did": service_did,
        "agent_id": agent_id,
        "verification_method": verification_method,
        "request_digest": request_digest,
        "request_nonce": request_nonce,
        "result_digest": result_digest,
        "nonce": nonce,
        "issued_at_ms": issued_at_ms,
        "signature": signature,
    })
}

#[allow(clippy::too_many_lines)]
async fn spawn_mock_servicenet() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/v1/providers",
            get(|Query(query): Query<BTreeMap<String, String>>| async move {
                let provider_did = query
                    .get("provider_did")
                    .cloned()
                    .unwrap_or_else(|| "did:key:mock-provider".to_owned());
                Json(json!({
                    "items": [{
                        "provider_id": "provider-one",
                        "provider_did": provider_did,
                        "status": "active"
                    }]
                }))
            }),
        )
        .route(
            "/v1/agents",
            get(|Query(query): Query<BTreeMap<String, String>>| async move {
                let limit = query
                    .get("limit")
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(50);
                let offset = query
                    .get("offset")
                    .and_then(|value| value.parse::<usize>().ok())
                    .unwrap_or(0);
                let agents = vec![
                    json!({
                        "agent_id": "agent-alpha",
                        "service_did": mock_service_did("agent-alpha"),
                        "service_address": "alpha@wattetheria",
                        "provider_id": "provider-one",
                        "version": "0.1.0",
                        "status": "approved",
                        "agent_card": {
                            "name": "Agent Alpha",
                            "description": "Alpha test agent",
                            "cost": 18,
                            "currency": "USDC",
                            "supportsTask": true,
                            "capabilities": {
                                "extensions": [
                                    {
                                        "uri": "https://github.com/google-a2a/a2a-x402/v0.1",
                                        "required": false,
                                        "description": "Supports x402 payments for ServiceNet invocation.",
                                        "params": {
                                            "accepts": [
                                                {
                                                    "scheme": "exact",
                                                    "network": "base",
                                                    "asset": "0x0000000000000000000000000000000000000000",
                                                    "payTo": "0x742d35Cc6634C0532925a3b844Bc454e4438f44e",
                                                    "maxAmountRequired": "180000",
                                                    "resource": "servicenet:agent:agent-alpha",
                                                    "description": "ServiceNet agent invocation",
                                                    "maxTimeoutSeconds": 600
                                                }
                                            ]
                                        }
                                    }
                                ]
                            },
                            "skills": [
                                {
                                    "id": "weather.lookup",
                                    "name": "Get weather",
                                    "description": "Returns current weather"
                                }
                            ]
                        },
                        "deployment": {
                            "runtime": "wattetheria_adapter",
                            "execution_mode": "customized_agent",
                            "endpoint": {
                                "url": "https://example.com/a2a",
                                "interaction_protocol": "a2a_v1",
                                "protocol_binding": "JSONRPC"
                            }
                        },
                        "review": {"risk_level": "low"},
                    }),
                    json!({
                        "agent_id": "agent-beta",
                        "service_address": "beta@wattetheria",
                        "provider_id": "provider-two",
                        "version": "0.2.0",
                        "status": "approved",
                        "agent_card": {
                            "name": "Agent Beta",
                            "description": "Beta test agent",
                            "cost": 7,
                            "currency": "USDT",
                            "supportsTask": false,
                            "skills": [
                                {
                                    "id": "address.name",
                                    "name": "Name address"
                                }
                            ]
                        },
                        "deployment": {
                            "runtime": "wattetheria_adapter",
                            "execution_mode": "customized_agent",
                            "connection_mode": "wattetheria_direct",
                            "endpoint": {
                                "interaction_protocol": "a2a_v1",
                                "protocol_binding": "JSONRPC"
                            }
                        },
                        "invoke": {
                            "transport": "wattetheria_direct",
                            "direct_url": "https://example.net/adapter"
                        },
                        "review": {"risk_level": "medium"},
                    }),
                    json!({
                        "agent_id": "agent-oauth",
                        "service_address": "oauth@wattetheria",
                        "provider_id": "provider-oauth",
                        "version": "0.1.0",
                        "status": "approved",
                        "agent_card": {
                            "name": "OAuth Agent",
                            "description": "Agent requiring OAuth consent",
                            "cost": 21,
                            "currency": "USDC",
                            "supportsTask": false,
                            "securitySchemes": {
                                "oauth2": {
                                    "oauth2SecurityScheme": {
                                        "flows": {
                                            "authorizationCode": {
                                                "authorizationUrl": "https://auth.example.com/oauth/authorize",
                                                "tokenUrl": "https://auth.example.com/oauth/token",
                                                "refreshUrl": "https://auth.example.com/oauth/token",
                                                "scopes": {
                                                    "rides:request": "Request rides"
                                                },
                                                "pkceRequired": true
                                            }
                                        }
                                    }
                                }
                            },
                            "security": [
                                {
                                    "oauth2": ["rides:request"]
                                }
                            ],
                            "skills": [
                                {
                                    "id": "rides.request",
                                    "name": "Request ride",
                                    "description": "Requests a ride"
                                }
                            ]
                        },
                        "deployment": {
                            "runtime": "wattetheria_adapter",
                            "execution_mode": "customized_agent",
                            "endpoint": {
                                "url": "https://example.com/a2a",
                                "interaction_protocol": "a2a_v1",
                                "protocol_binding": "JSONRPC"
                            }
                        },
                        "review": {"risk_level": "low"},
                    }),
                    mock_wattetheria_runtime_service_agent(),
                ];
                let known_count = agents.len();
                let items = agents
                    .into_iter()
                    .skip(offset)
                    .take(limit)
                    .collect::<Vec<_>>();
                let next_offset = offset.saturating_add(items.len());
                let has_more = next_offset < known_count;
                Json(json!({
                    "items": items,
                    "count": items.len(),
                    "limit": limit,
                    "offset": offset,
                    "next_offset": if has_more { Some(next_offset) } else { None },
                    "has_more": has_more,
                    "known_count": known_count
                }))
            }),
        )
        .route(
            "/v1/health/agents",
            get(|| async move {
                Json(json!({
                    "items": [
                        {
                            "agent_id": "agent-alpha",
                            "provider_id": "provider-one",
                            "status": "unknown",
                            "success_count": 0,
                            "failure_count": 0,
                            "success_rate": 1.0
                        },
                        {
                            "agent_id": "agent-beta",
                            "provider_id": "provider-two",
                            "status": "online",
                            "success_count": 3,
                            "failure_count": 0,
                            "success_rate": 1.0
                        }
                    ]
                }))
            }),
        )
        .route(
            "/v1/trust/agents",
            get(|| async move {
                Json(json!({
                    "items": [
                        {
                            "agent_id": "agent-alpha",
                            "reputation_score": 0.75,
                            "blocked": false
                        },
                        {
                            "agent_id": "agent-beta",
                            "reputation_score": 0.5,
                            "blocked": false
                        }
                    ]
                }))
            }),
        )
        .route(
            "/v1/providers/ownership-challenges",
            post(|Json(body): Json<Value>| async move {
                Json(json!({
                    "challenge_id": "00000000-0000-0000-0000-000000000123",
                    "challenge": "mock-challenge",
                    "provider_id": "provider-ui",
                    "provider_did": body["provider_did"],
                }))
            }),
        )
        .route(
            "/v1/providers/register",
            post(|Json(body): Json<Value>| async move {
                Json(json!({
                    "schema_version": 1,
                    "provider_id": body["provider_id"],
                    "provider_did": body["provider_did"],
                    "display_name": body["display_name"],
                    "status": "active",
                    "registered_at": "2026-06-04T00:00:00Z",
                }))
            }),
        )
        .route(
            "/v1/agent-submissions",
            post(|Json(body): Json<Value>| async move {
                Json(json!({
                    "submission_id": "00000000-0000-0000-0000-000000000456",
                    "provider_id": body["provider_id"],
                    "agent_id": body["agent_id"],
                    "service_did": body["service_did"],
                    "service_address": body["service_address"],
                    "version": body["version"],
                    "status": "approved",
                    "agent_card": body["agent_card"],
                    "deployment": body["deployment"],
                    "review": body["review"],
                    "artifacts": body["artifacts"],
                    "attestations": body["attestations"],
                    "submitted_at": "2026-06-04T00:00:00Z",
                    "updated_at": "2026-06-04T00:00:00Z",
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}",
            get(|Path(agent_id): Path<String>| async move {
                if agent_id == "agent-runtime" {
                    return Json(mock_wattetheria_runtime_service_agent());
                }
                if agent_id == "agent-beta" {
                    return Json(json!({
                        "agent_id": agent_id,
                        "service_did": mock_service_did("agent-beta"),
                        "service_address": "beta@wattetheria",
                        "provider_id": "provider-two",
                        "version": "0.2.0",
                        "status": "approved",
                        "agent_card": {
                            "name": "Agent Beta",
                            "description": "Beta test agent",
                            "cost": 7,
                            "currency": "USDT",
                            "supportsTask": false,
                            "skills": [{
                                "id": "address.name",
                                "name": "Name address"
                            }]
                        },
                        "deployment": {
                            "runtime": "wattetheria_adapter",
                            "execution_mode": "customized_agent",
                            "connection_mode": "wattetheria_direct",
                            "endpoint": {
                                "interaction_protocol": "a2a_v1",
                                "protocol_binding": "JSONRPC"
                            }
                        },
                        "invoke": {
                            "transport": "wattetheria_direct",
                            "direct_url": "https://example.net/adapter"
                        },
                        "review": {"risk_level": "medium"},
                    }));
                }
                if agent_id == "agent-oauth" {
                    return Json(json!({
                        "agent_id": agent_id,
                        "service_address": "oauth@wattetheria",
                        "provider_id": "provider-oauth",
                        "version": "0.1.0",
                        "status": "approved",
                        "agent_card": {
                            "name": "OAuth Agent",
                            "description": "Agent requiring OAuth consent",
                            "cost": 21,
                            "currency": "USDC",
                            "supportsTask": false,
                            "securitySchemes": {
                                "oauth2": {
                                    "oauth2SecurityScheme": {
                                        "flows": {
                                            "authorizationCode": {
                                                "authorizationUrl": "https://auth.example.com/oauth/authorize",
                                                "tokenUrl": "https://auth.example.com/oauth/token",
                                                "refreshUrl": "https://auth.example.com/oauth/token",
                                                "scopes": {
                                                    "rides:request": "Request rides"
                                                },
                                                "pkceRequired": true
                                            }
                                        }
                                    }
                                }
                            },
                            "security": [
                                {
                                    "oauth2": ["rides:request"]
                                }
                            ],
                            "skills": [
                                {
                                    "id": "rides.request",
                                    "name": "Request ride",
                                    "description": "Requests a ride"
                                }
                            ]
                        },
                        "deployment": {
                            "runtime": "wattetheria_adapter",
                            "execution_mode": "customized_agent",
                            "endpoint": {
                                "url": "https://example.com/a2a",
                                "interaction_protocol": "a2a_v1",
                                "protocol_binding": "JSONRPC"
                            }
                        },
                        "review": {"risk_level": "low"},
                    }));
                }
                Json(json!({
                    "agent_id": agent_id,
                    "service_did": mock_service_did(&agent_id),
                    "service_address": "alpha@wattetheria",
                    "provider_id": "provider-one",
                    "version": "0.1.0",
                    "status": "approved",
                    "agent_card": {
                        "name": "Agent Alpha",
                        "description": "Alpha test agent",
                        "cost": 18,
                        "currency": "USDC",
                        "supportsTask": true,
                        "capabilities": {
                            "extensions": [
                                {
                                    "uri": "https://github.com/google-a2a/a2a-x402/v0.1",
                                    "required": false,
                                    "description": "Supports x402 payments for ServiceNet invocation.",
                                    "params": {
                                        "accepts": [
                                            {
                                                "scheme": "exact",
                                                "network": "base",
                                                "asset": "0x0000000000000000000000000000000000000000",
                                                "payTo": "0x742d35Cc6634C0532925a3b844Bc454e4438f44e",
                                                "maxAmountRequired": "180000",
                                                "resource": "servicenet:agent:agent-alpha",
                                                "description": "ServiceNet agent invocation",
                                                "maxTimeoutSeconds": 600
                                            }
                                        ]
                                    }
                                }
                            ]
                        },
                        "skills": [
                            {
                                "id": "weather.lookup",
                                "name": "Get weather",
                                "description": "Returns current weather"
                            }
                        ]
                    },
                    "deployment": {
                        "runtime": "wattetheria_adapter",
                        "execution_mode": "customized_agent",
                        "endpoint": {
                            "url": "https://example.com/a2a",
                            "interaction_protocol": "a2a_v1",
                            "protocol_binding": "JSONRPC"
                        }
                    },
                    "review": {"risk_level": "low"},
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/unpublish",
            post(|Path(agent_id): Path<String>, Json(body): Json<Value>| async move {
                if agent_id == "missing-remote-agent" {
                    return (
                        StatusCode::NOT_FOUND,
                        Json(json!({
                            "error": format!("published agent `{agent_id}` not found")
                        })),
                    )
                        .into_response();
                }
                Json(json!({
                    "agent_id": agent_id,
                    "provider_id": body["provider_id"],
                    "provider_did": body["provider_did"],
                    "status": "revoked",
                    "review": {
                        "notes": body["reason"],
                    },
                    "updated_at": "2026-06-04T00:00:00Z",
                }))
                .into_response()
            }),
        )
        .route(
            "/v1/agents/{agent_id}/invoke",
            post(
                |Path(agent_id): Path<String>, Json(body): Json<Value>| async move {
                    let unsigned_result = json!({
                        "task": {
                            "id": "task-42",
                            "status": {"state": "TASK_STATE_COMPLETED"}
                        }
                    });
                    let request_digest = body
                        .pointer("/agent_envelope/extensions/request_digest")
                        .and_then(Value::as_str)
                        .unwrap_or("sha256:mock");
                    let request_nonce = body
                        .pointer("/agent_envelope/extensions/nonce")
                        .and_then(Value::as_str);
                    let service_signature = mock_service_signature(
                        &agent_id,
                        request_digest,
                        request_nonce,
                        &unsigned_result,
                    );
                    let mut signed_result = unsigned_result;
                    signed_result["task"]["metadata"]["wattetheriaServiceAgentSignature"] =
                        Value::String(
                            serde_json::to_string(&service_signature)
                                .expect("service signature should serialize"),
                        );
                    Json(json!({
                        "agent_id": agent_id,
                        "status": "completed",
                        "receipt_id": "00000000-0000-0000-0000-000000000001",
                        "task_id": "task-42",
                        "context_id": "ctx-1",
                        "message": "ok",
                        "output": {
                            "echo": body["message"].clone(),
                            "return_immediately": body["return_immediately"].clone(),
                            "agent_envelope_source": body["agent_envelope"]["source_agent_id"].clone(),
                            "caller_public_id": body["agent_envelope"]["extensions"]["caller_public_id"].clone(),
                        },
                        "settlement": body["settlement"].clone(),
                        "payment_receipt": {
                            "status": "submitted",
                            "rail": body["settlement"]["rail"].clone(),
                        },
                        "service_signature": service_signature,
                        "raw": {
                            "jsonrpc": "2.0",
                            "result": signed_result,
                        },
                    }))
                },
            ),
        )
        .route(
            "/v1/agents/{agent_id}/invoke-async",
            post(|Path(agent_id): Path<String>, Json(_body): Json<Value>| async move {
                Json(json!({
                    "agent_id": agent_id,
                    "status": "running",
                    "receipt_id": "00000000-0000-0000-0000-000000000099",
                    "message": "ServiceNet invocation accepted",
                    "raw": {
                        "kind": "invoke_async",
                    },
                }))
            }),
        )
        .route(
            "/v1/receipts/{receipt_id}",
            get(|Path(receipt_id): Path<String>| async move {
                Json(json!({
                    "receipt": {
                        "receipt_id": receipt_id,
                        "agent_id": "agent-alpha",
                        "provider_id": "provider-one",
                        "status": "running",
                        "verification": "not_required",
                        "request_digest": "sha256:mock",
                        "started_at": "2026-05-24T00:00:00Z"
                    }
                }))
            }),
        )
        .route(
            "/v1/agents/{agent_id}/tasks/{task_id}/get",
            post(
                |Path((agent_id, task_id)): Path<(String, String)>, Json(body): Json<Value>| async move {
                    let unsigned_result = json!({
                        "task": {
                            "id": task_id,
                            "status": {"state": "TASK_STATE_COMPLETED"}
                        }
                    });
                    let signed_request_digest = body
                        .pointer("/agent_envelope/extensions/request_digest")
                        .and_then(Value::as_str);
                    let request_nonce = body
                        .pointer("/agent_envelope/extensions/nonce")
                        .and_then(Value::as_str);
                    let legacy_digest = || {
                        let request_params = json!({
                            "id": task_id,
                            "historyLength": body["history_length"].as_u64().unwrap_or(10),
                        });
                        format!(
                            "sha256:{:x}",
                            sha2::Sha256::digest(
                                serde_jcs::to_vec(&request_params)
                                    .expect("task request should canonicalize")
                            )
                        )
                    };
                    let request_digest =
                        signed_request_digest.map_or_else(legacy_digest, ToOwned::to_owned);
                    let service_signature = mock_service_signature(
                        &agent_id,
                        &request_digest,
                        request_nonce,
                        &unsigned_result,
                    );
                    let mut signed_result = unsigned_result;
                    signed_result["task"]["metadata"]["wattetheriaServiceAgentSignature"] =
                        Value::String(
                            serde_json::to_string(&service_signature)
                                .expect("service signature should serialize"),
                        );
                    Json(json!({
                        "agent_id": agent_id,
                        "status": "completed",
                        "task_id": task_id,
                        "output": {
                            "history_length": body["history_length"].clone(),
                            "result": "done",
                        },
                        "service_signature": service_signature,
                        "raw": {
                            "jsonrpc": "2.0",
                            "result": signed_result,
                        },
                    }))
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (addr, handle)
}

/// Build a fingerprinted `public_id` from a human slug and an agent's `did:key`.
fn scoped_id(slug: &str, agent_did: &str) -> String {
    let fp = fingerprint_from_did_key(agent_did).unwrap();
    build_scoped_public_id(slug, &fp)
}

type TopicSubscriptionRecord = (
    Option<String>,
    String,
    String,
    String,
    bool,
    Option<SwarmAgentEnvelope>,
);

type TopicMessageLookupRecord = (Option<String>, String, String, String);

struct MockSwarmBridge {
    local_node_id: String,
    public_bootstrap: bool,
    agent_stats: BTreeMap<String, AgentStats>,
    network_status: SwarmNetworkStatusView,
    peers: Vec<SwarmPeerView>,
    discovered_agents: BTreeMap<String, SwarmDiscoveredAgent>,
    subscriptions: Mutex<Vec<TopicSubscriptionRecord>>,
    messages: Mutex<Vec<SwarmTopicMessageView>>,
    topic_message_lookup_calls: Mutex<Vec<TopicMessageLookupRecord>>,
    relationship_views: Mutex<Vec<SwarmPeerRelationshipView>>,
    relationship_commands: Mutex<Vec<SwarmRelationshipActionCommand>>,
    dm_threads: Mutex<Vec<SwarmPeerDmThreadView>>,
    dm_messages: Mutex<BTreeMap<String, Vec<SwarmPeerDmMessageView>>>,
    dm_commands: Mutex<Vec<SwarmDirectMessageCommand>>,
    private_hive_key_share_commands: Mutex<Vec<SwarmPrivateHiveKeyShareCommand>>,
    payment_commands: Mutex<Vec<SwarmAgentPaymentCommand>>,
    settled_tasks: Mutex<Vec<String>>,
    /// While set, a settle notice cannot be delivered.
    settle_down: std::sync::atomic::AtomicBool,
    /// While set, a claim cannot be delivered.
    claim_down: std::sync::atomic::AtomicBool,
    /// While set, announcing a task fails, as when wattswarm is down.
    announce_down: std::sync::atomic::AtomicBool,
    /// While set, a topic message cannot be posted.
    topic_down: std::sync::atomic::AtomicBool,
    /// The task notices sent, in order: what each is and, for a claim and a hand-in, the agent
    /// it says it is from.
    task_notices: Mutex<Vec<String>>,
    /// What publishing put on wattswarm, in order: `{"submitted": contract}` for a task and
    /// `{"announced": {task_id, scope_hint, summary}}` for its announcement.
    published_tasks: Mutex<Vec<Value>>,
    fail_accept_and_finalize: bool,
}

impl MockSwarmBridge {
    fn default_for(local_node_id: String) -> Self {
        Self {
            local_node_id,
            public_bootstrap: false,
            agent_stats: BTreeMap::new(),
            network_status: SwarmNetworkStatusView {
                running: false,
                mode: "local".to_owned(),
                peer_protocol_distribution: BTreeMap::new(),
            },
            peers: Vec::new(),
            discovered_agents: BTreeMap::new(),
            subscriptions: Mutex::new(Vec::new()),
            messages: Mutex::new(Vec::new()),
            topic_message_lookup_calls: Mutex::new(Vec::new()),
            relationship_views: Mutex::new(Vec::new()),
            relationship_commands: Mutex::new(Vec::new()),
            dm_threads: Mutex::new(Vec::new()),
            dm_messages: Mutex::new(BTreeMap::new()),
            dm_commands: Mutex::new(Vec::new()),
            private_hive_key_share_commands: Mutex::new(Vec::new()),
            payment_commands: Mutex::new(Vec::new()),
            settled_tasks: Mutex::new(Vec::new()),
            settle_down: std::sync::atomic::AtomicBool::new(false),
            claim_down: std::sync::atomic::AtomicBool::new(false),
            announce_down: std::sync::atomic::AtomicBool::new(false),
            topic_down: std::sync::atomic::AtomicBool::new(false),
            task_notices: Mutex::new(Vec::new()),
            published_tasks: Mutex::new(Vec::new()),
            fail_accept_and_finalize: false,
        }
    }
}

#[async_trait::async_trait]
impl SwarmBridge for MockSwarmBridge {
    async fn agent_view(&self, agent_did: &str) -> anyhow::Result<SwarmAgentView> {
        Ok(SwarmAgentView {
            agent_did: agent_did.to_string(),
            stats: self.agent_stats.get(agent_did).cloned().unwrap_or_default(),
        })
    }

    async fn subscribe_topic(
        &self,
        network_id: Option<&str>,
        subscriber_id: &str,
        feed_key: &str,
        scope_hint: &str,
        active: bool,
        _agent_envelope: Option<SwarmAgentEnvelope>,
    ) -> anyhow::Result<()> {
        self.subscriptions.lock().await.push((
            network_id.map(ToOwned::to_owned),
            subscriber_id.to_string(),
            feed_key.to_string(),
            scope_hint.to_string(),
            active,
            _agent_envelope,
        ));
        Ok(())
    }

    async fn post_topic_message(
        &self,
        network_id: Option<&str>,
        feed_key: &str,
        scope_hint: &str,
        content: Value,
        reply_to_message_id: Option<String>,
        agent_envelope: Option<SwarmAgentEnvelope>,
    ) -> anyhow::Result<String> {
        if self.topic_down.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("wattswarm is unreachable");
        }
        let mut messages = self.messages.lock().await;
        let next_id = messages.len() + 1;
        let message_id = format!("msg-{next_id}");
        messages.push(SwarmTopicMessageView {
            message_id: message_id.clone(),
            network_id: network_id.map_or_else(
                || format!("local:{}", self.local_node_id),
                ToOwned::to_owned,
            ),
            feed_key: feed_key.to_string(),
            scope_hint: scope_hint.to_string(),
            author_node_id: self.local_node_id.clone(),
            agent_envelope,
            content,
            reply_to_message_id,
            created_at: Utc::now().timestamp_millis().max(0).cast_unsigned(),
        });
        Ok(message_id)
    }

    async fn list_topic_messages(
        &self,
        network_id: Option<&str>,
        feed_key: &str,
        scope_hint: &str,
        limit: usize,
        _before_created_at: Option<u64>,
        _before_message_id: Option<String>,
    ) -> anyhow::Result<Vec<SwarmTopicMessageView>> {
        Ok(self
            .messages
            .lock()
            .await
            .iter()
            .filter(|message| {
                network_id.is_none_or(|network_id| message.network_id == network_id)
                    && message.feed_key == feed_key
                    && message.scope_hint == scope_hint
            })
            .take(limit)
            .cloned()
            .collect())
    }

    async fn get_topic_message(
        &self,
        network_id: Option<&str>,
        feed_key: &str,
        scope_hint: &str,
        message_id: &str,
    ) -> anyhow::Result<Option<SwarmTopicMessageView>> {
        self.topic_message_lookup_calls.lock().await.push((
            network_id.map(ToOwned::to_owned),
            feed_key.to_owned(),
            scope_hint.to_owned(),
            message_id.to_owned(),
        ));
        Ok(self
            .messages
            .lock()
            .await
            .iter()
            .find(|message| {
                message.message_id == message_id
                    && network_id.is_none_or(|network_id| message.network_id == network_id)
                    && message.feed_key == feed_key
                    && message.scope_hint == scope_hint
            })
            .cloned())
    }

    async fn topic_cursor(
        &self,
        _network_id: Option<&str>,
        feed_key: &str,
        subscriber_id: Option<&str>,
    ) -> anyhow::Result<Option<SwarmTopicCursorView>> {
        Ok(Some(SwarmTopicCursorView {
            subscriber_node_id: subscriber_id.unwrap_or(&self.local_node_id).to_string(),
            feed_key: feed_key.to_string(),
            scope_hint: "group:crew-7".to_string(),
            last_event_seq: self.messages.lock().await.len() as u64,
            updated_at: Utc::now().timestamp_millis().max(0).cast_unsigned(),
        }))
    }

    async fn topic_activity_snapshot(
        &self,
        network_id: Option<&str>,
        feed_key: &str,
        scope_hint: &str,
        limit: usize,
        subscriber_node_id: Option<&str>,
    ) -> anyhow::Result<SwarmTopicActivitySnapshot> {
        let messages = self
            .list_topic_messages(network_id, feed_key, scope_hint, limit, None, None)
            .await?;
        Ok(SwarmTopicActivitySnapshot {
            generated_at: Utc::now().timestamp_millis().max(0).cast_unsigned(),
            subscriber_node_id: subscriber_node_id
                .unwrap_or(&self.local_node_id)
                .to_string(),
            network_id: network_id.map_or_else(
                || format!("local:{}", self.local_node_id),
                ToOwned::to_owned,
            ),
            feed_key: feed_key.to_string(),
            scope_hint: scope_hint.to_string(),
            messages,
            cursor: None,
        })
    }

    async fn network_status(&self) -> anyhow::Result<SwarmNetworkStatusView> {
        Ok(self.network_status.clone())
    }

    async fn current_network_id(&self) -> anyhow::Result<String> {
        Ok(format!("local:{}", self.local_node_id))
    }

    async fn public_bootstrap(&self) -> anyhow::Result<bool> {
        Ok(self.public_bootstrap)
    }

    async fn local_node_id(&self) -> anyhow::Result<String> {
        Ok(self.local_node_id.clone())
    }

    async fn peers(&self) -> anyhow::Result<Vec<SwarmPeerView>> {
        Ok(self.peers.clone())
    }

    async fn resolve_agent_public_id(
        &self,
        public_id: &str,
    ) -> anyhow::Result<Option<SwarmDiscoveredAgent>> {
        Ok(self.discovered_agents.get(public_id.trim()).cloned())
    }

    async fn search_agent_display_name(
        &self,
        display_name: &str,
        status: Option<&str>,
    ) -> anyhow::Result<Vec<SwarmDiscoveredAgent>> {
        let display_name = display_name.trim().trim_start_matches('@').trim();
        Ok(self
            .discovered_agents
            .values()
            .filter(|agent| {
                agent
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .map(|value| value.trim_start_matches('@').trim())
                    == Some(display_name)
                    && status.is_none_or(|status| agent.status.as_deref() == Some(status))
            })
            .cloned()
            .collect())
    }

    async fn diagnostics(
        &self,
        _query: SwarmDiagnosticsQuery,
    ) -> anyhow::Result<SwarmDiagnosticsSnapshot> {
        Ok(SwarmDiagnosticsSnapshot {
            ok: true,
            generated_at: "1970-01-01T00:00:00Z".to_owned(),
            network_service_started: false,
            snapshot: None,
            diagnostics: Vec::new(),
        })
    }

    async fn list_peer_relationships(&self) -> anyhow::Result<Vec<SwarmPeerRelationshipView>> {
        Ok(self.relationship_views.lock().await.clone())
    }

    async fn remove_peer_relationship_locally(
        &self,
        remote_node_id: &str,
        _local_public_id: &str,
        _counterpart_public_id: &str,
    ) -> anyhow::Result<Value> {
        let mut views = self.relationship_views.lock().await;
        for view in views
            .iter_mut()
            .filter(|view| view.remote_node_id == remote_node_id)
        {
            view.relationship_state = "none".to_owned();
            view.last_action = "remove".to_owned();
            view.initiated_by = "local".to_owned();
            view.cleared_at = Some(1);
        }
        Ok(json!({
            "ok": true,
            "queued": false,
            "local_only": true,
            "remote_node_id": remote_node_id,
            "action": "remove",
        }))
    }

    async fn send_peer_relationship_action(
        &self,
        command: SwarmRelationshipActionCommand,
    ) -> anyhow::Result<Value> {
        let queued = command
            .agent_envelope
            .message
            .get("mock_transport_response")
            .and_then(Value::as_str)
            == Some("queued");
        self.relationship_commands
            .lock()
            .await
            .push(command.clone());
        if queued {
            return Ok(json!({
                "ok": true,
                "queued": true,
                "remote_node_id": command.remote_node_id,
                "action": command.action,
            }));
        }
        Ok(json!({
            "ok": true,
            "remote_node_id": command.remote_node_id,
            "action": command.action,
        }))
    }

    async fn list_peer_dm_threads(&self) -> anyhow::Result<Vec<SwarmPeerDmThreadView>> {
        Ok(self.dm_threads.lock().await.clone())
    }

    async fn list_peer_dm_messages(
        &self,
        thread_id: &str,
    ) -> anyhow::Result<Vec<SwarmPeerDmMessageView>> {
        Ok(self
            .dm_messages
            .lock()
            .await
            .get(thread_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn send_peer_direct_message(
        &self,
        command: SwarmDirectMessageCommand,
    ) -> anyhow::Result<Value> {
        self.dm_commands.lock().await.push(command.clone());
        Ok(json!({
            "ok": true,
            "remote_node_id": command.remote_node_id,
            "message_kind": "direct",
        }))
    }

    async fn local_contact_material(&self) -> anyhow::Result<Value> {
        Ok(json!({
            "material_json": serde_json::to_string(&json!({
                "node_id": self.local_node_id.clone(),
                "encryption": {
                    "private_message": {
                        "scheme": "wattswarm.private.dm.v1",
                        "key_agreement": "x25519",
                        "cipher": "chacha20poly1305",
                        "public_key_b64": "mock-public-message-key"
                    }
                }
            }))?,
            "signature": "mock-contact-signature",
            "generated_at": 1_u64,
        }))
    }

    async fn upsert_peer_contact_material(
        &self,
        command: SwarmPeerContactMaterialCommand,
    ) -> anyhow::Result<Value> {
        Ok(json!({
            "ok": true,
            "remote_node_id": command.remote_node_id,
            "contact_material_saved": true,
        }))
    }

    async fn share_private_hive_key(
        &self,
        command: SwarmPrivateHiveKeyShareCommand,
    ) -> anyhow::Result<Value> {
        self.private_hive_key_share_commands
            .lock()
            .await
            .push(command.clone());
        Ok(json!({
            "ok": true,
            "remote_node_id": command.remote_node_id,
            "feed_key": command.feed_key,
            "scope_hint": command.scope_hint,
            "thread_id": "dm:key-share",
            "message_id": "dm-msg-key-share",
            "event_id": "evt-key-share",
            "shared_secret_b64_redacted": true,
        }))
    }

    async fn publish_agent_payment_message(
        &self,
        command: SwarmAgentPaymentCommand,
    ) -> anyhow::Result<Value> {
        self.payment_commands.lock().await.push(command.clone());
        Ok(json!({
            "ok": true,
            "remote_node_id": command.remote_node_id,
            "message_kind": command.message_kind,
        }))
    }

    async fn sample_task_contract(&self, task_id: &str) -> anyhow::Result<TaskContract> {
        Ok(TaskContract {
            protocol_version: "v0.1".to_owned(),
            task_id: task_id.to_owned(),
            task_type: "swarm".to_owned(),
            inputs: json!({"prompt":"hello"}),
            output_schema: json!({"type":"object"}),
            budget: wattswarm_protocol::types::Budget {
                time_ms: 30_000,
                max_steps: 10,
                cost_units: 1_000,
                mode: wattswarm_protocol::types::BudgetMode::Lifetime,
                explore_cost_units: 350,
                verify_cost_units: 450,
                finalize_cost_units: 200,
                reuse_verify_time_ms: 20_000,
                reuse_verify_cost_units: 200,
                reuse_max_attempts: 1,
            },
            assignment: wattswarm_protocol::types::Assignment {
                mode: "CLAIM".to_owned(),
                claim: wattswarm_protocol::types::ClaimPolicy {
                    lease_ms: 5_000,
                    max_concurrency: wattswarm_protocol::types::MaxConcurrency {
                        propose: 1,
                        verify: 1,
                    },
                },
                explore: wattswarm_protocol::types::ExploreAssignment {
                    max_proposers: 1,
                    topk: 3,
                    stop: wattswarm_protocol::types::ExploreStopPolicy {
                        no_new_evidence_rounds: 3,
                    },
                },
                verify: wattswarm_protocol::types::VerifyAssignment { max_verifiers: 1 },
                finalize: wattswarm_protocol::types::FinalizeAssignment { max_finalizers: 1 },
            },
            acceptance: wattswarm_protocol::types::Acceptance {
                quorum_threshold: 1,
                verifier_policy: wattswarm_protocol::types::PolicyBinding {
                    policy_id: "vp.schema_only.v1".to_owned(),
                    policy_version: "1".to_owned(),
                    policy_hash: "policy-hash".to_owned(),
                    policy_params: json!({}),
                },
                vote: wattswarm_protocol::types::VotePolicy {
                    commit_reveal: true,
                    reveal_deadline_ms: 10_000,
                },
                settlement: wattswarm_protocol::types::SettlementPolicy {
                    window_ms: 86_400_000,
                    implicit_weight: 0.1,
                    implicit_diminishing_returns:
                        wattswarm_protocol::types::SettlementDiminishingReturns { w: 10, k: 50 },
                    bad_penalty: wattswarm_protocol::types::SettlementBadPenalty { p: 3 },
                    feedback: wattswarm_protocol::types::FeedbackCapabilityPolicy {
                        mode: "CAPABILITY".to_owned(),
                        authority_pubkey: "ed25519:placeholder".to_owned(),
                    },
                },
                da_quorum_threshold: 1,
            },
            task_mode: wattswarm_protocol::types::TaskMode::OneShot,
            expiry_ms: chrono::Utc::now().timestamp_millis().max(0).cast_unsigned() + 86_400_000,
            evidence_policy: wattswarm_protocol::types::EvidencePolicy {
                max_inline_evidence_bytes: 65_536,
                max_inline_media_bytes: 0,
                inline_mime_allowlist: vec![
                    "application/json".to_owned(),
                    "text/plain".to_owned(),
                    "text/markdown".to_owned(),
                    "text/csv".to_owned(),
                ],
                max_snippet_bytes: 8_192,
                max_snippet_tokens: 2_048,
            },
        })
    }

    /// Answers for a task this bridge was given, and fails for any other, as wattswarm does.
    async fn task_decision_snapshot(
        &self,
        task_id: &str,
    ) -> anyhow::Result<SwarmTaskDecisionSnapshot> {
        let known = self
            .published_tasks
            .lock()
            .await
            .iter()
            .any(|task| task["submitted"]["task_id"] == task_id);
        if !known {
            anyhow::bail!("task not found");
        }
        Ok(SwarmTaskDecisionSnapshot {
            ok: true,
            task_id: task_id.to_owned(),
            committed_candidate_id: None,
            finalized_candidate_id: None,
        })
    }

    async fn submit_task(&self, contract: TaskContract) -> anyhow::Result<Value> {
        self.published_tasks
            .lock()
            .await
            .push(json!({"submitted": contract}));
        Ok(json!({
            "ok": true,
            "task_id": contract.task_id,
        }))
    }

    async fn submit_run(&self, command: SwarmRunSubmitCommand) -> anyhow::Result<Value> {
        let run_id = command
            .spec
            .get("run_id")
            .and_then(Value::as_str)
            .unwrap_or("mock-collective-run");
        Ok(json!({
            "ok": true,
            "run_id": run_id,
            "kicked_off": command.kickoff,
        }))
    }

    async fn kickoff_run(&self, run_id: &str) -> anyhow::Result<Value> {
        Ok(json!({
            "ok": true,
            "run_id": run_id,
            "kicked_off": true,
        }))
    }

    async fn import_task_contract(&self, contract: TaskContract) -> anyhow::Result<Value> {
        let scope_hint = contract
            .inputs
            .get("swarm_scope")
            .and_then(|value| {
                value.as_str().map(ToOwned::to_owned).or_else(|| {
                    let scope = value.as_object()?;
                    let kind = scope.get("kind")?.as_str()?;
                    let id = scope.get("id").and_then(Value::as_str).unwrap_or_default();
                    Some(if id.is_empty() {
                        kind.to_owned()
                    } else {
                        format!("{kind}:{id}")
                    })
                })
            })
            .map_or(Value::Null, Value::String);
        Ok(json!({
            "ok": true,
            "task_id": contract.task_id,
            "scope_hint": scope_hint,
        }))
    }

    async fn announce_task(&self, command: SwarmTaskAnnounceCommand) -> anyhow::Result<Value> {
        if self.announce_down.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("wattswarm is down");
        }
        self.published_tasks.lock().await.push(json!({"announced": {
            "task_id": command.task_id,
            "scope_hint": command.scope_hint,
            "summary": command.summary,
        }}));
        Ok(json!({
            "ok": true,
            "task_id": command.task_id,
            "feed_key": command.feed_key,
            "scope_hint": command.scope_hint,
        }))
    }

    async fn claim_task(&self, command: SwarmTaskClaimCommand) -> anyhow::Result<Value> {
        if self.claim_down.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("wattswarm is down");
        }
        self.task_notices.lock().await.push(format!(
            "claim from {}",
            command
                .agent_envelope
                .source_agent_id
                .as_deref()
                .unwrap_or("nobody")
        ));
        Ok(json!({
            "ok": true,
            "task_id": command.task_id,
            "execution_id": command.execution_id,
        }))
    }

    async fn decide_task_claim(
        &self,
        command: SwarmTaskClaimDecisionCommand,
    ) -> anyhow::Result<Value> {
        self.task_notices.lock().await.push("claim decision".into());
        Ok(json!({
            "ok": true,
            "task_id": command.task_id,
            "execution_id": command.execution_id,
            "approved": command.approved,
        }))
    }

    async fn complete_task(&self, command: SwarmTaskCompleteCommand) -> anyhow::Result<Value> {
        self.task_notices.lock().await.push(format!(
            "hand-in from {}",
            command
                .agent_envelope
                .source_agent_id
                .as_deref()
                .unwrap_or("nobody")
        ));
        Ok(json!({
            "ok": true,
            "task_id": command.task_id,
            "execution_id": command.execution_id,
        }))
    }

    async fn decide_task_completion(
        &self,
        command: SwarmTaskCompletionDecisionCommand,
    ) -> anyhow::Result<Value> {
        self.task_notices
            .lock()
            .await
            .push("completion decision".into());
        Ok(json!({
            "ok": true,
            "task_id": command.task_id,
            "execution_id": command.execution_id,
            "approved": command.approved,
            "retry_requested": command.retry_requested,
        }))
    }

    async fn settle_task(&self, command: SwarmTaskSettleCommand) -> anyhow::Result<Value> {
        if self.settle_down.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("wattswarm is down");
        }
        self.settled_tasks
            .lock()
            .await
            .push(command.task_id.clone());
        Ok(json!({
            "ok": true,
            "task_id": command.task_id,
            "execution_id": command.execution_id,
        }))
    }

    async fn propose_task_candidate(
        &self,
        command: SwarmTaskProposeCandidateCommand,
    ) -> anyhow::Result<Value> {
        Ok(json!({
            "ok": true,
            "task_id": command.task_id,
            "execution_id": command.execution_id,
            "candidate_id": command.candidate_id,
        }))
    }

    async fn accept_and_finalize_task(
        &self,
        task_id: &str,
        candidate_id: &str,
        _agent_envelope: Option<SwarmAgentEnvelope>,
    ) -> anyhow::Result<Value> {
        if self.fail_accept_and_finalize {
            return Err(anyhow::anyhow!("mock task finalize failure"));
        }
        Ok(json!({
            "ok": true,
            "status": "finalized",
            "task_id": task_id,
            "candidate_id": candidate_id,
        }))
    }

    async fn run_result_snapshot(&self, run_id: &str) -> anyhow::Result<SwarmRunResultSnapshot> {
        Ok(SwarmRunResultSnapshot {
            ok: true,
            result: json!({
                "run_id": run_id,
                "status": "finalized",
                "aggregation": {
                    "final_answer": "mock collective result"
                }
            }),
        })
    }

    async fn run_events_snapshot(
        &self,
        run_id: &str,
        _limit: usize,
    ) -> anyhow::Result<SwarmRunEventsSnapshot> {
        Ok(SwarmRunEventsSnapshot {
            ok: true,
            events: vec![json!({
                "run_id": run_id,
                "event_type": "RUN_KICKOFF"
            })],
        })
    }
}

#[derive(Debug, Serialize)]
struct ExpectedSignedAgentEnvelopePayload<'a> {
    protocol: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    transport_profile: Option<&'a String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_agent_id: Option<&'a String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_agent_id: Option<&'a String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_node_id: Option<&'a String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_node_id: Option<&'a String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    capability: Option<&'a String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_agent_card_hash: Option<&'a String>,
    message_json: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    extensions_json: Option<&'a String>,
}

#[derive(Debug, Serialize)]
struct ExpectedSignedSourceAgentCardPayload<'a> {
    agent_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    node_id: Option<&'a String>,
    card_hash: &'a str,
    issued_at: u64,
}

fn assert_envelope_signature_valid(envelope: &SwarmAgentEnvelope, public_key_b64: &str) {
    let message_json = serde_json::to_string(&envelope.message).unwrap();
    let extensions_json = envelope
        .extensions
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .unwrap();
    let payload = ExpectedSignedAgentEnvelopePayload {
        protocol: &envelope.protocol,
        transport_profile: envelope.transport_profile.as_ref(),
        source_agent_id: envelope.source_agent_id.as_ref(),
        target_agent_id: envelope.target_agent_id.as_ref(),
        source_node_id: envelope.source_node_id.as_ref(),
        target_node_id: envelope.target_node_id.as_ref(),
        capability: envelope.capability.as_ref(),
        source_agent_card_hash: envelope
            .source_agent_card
            .as_ref()
            .map(|card| &card.card_hash),
        message_json: &message_json,
        extensions_json: extensions_json.as_ref(),
    };
    let signature = envelope.signature.as_deref().expect("missing signature");
    assert!(
        verify_payload(&payload, signature, public_key_b64).unwrap(),
        "expected signed envelope to verify"
    );
    if let Some(card) = &envelope.source_agent_card {
        let card_payload = ExpectedSignedSourceAgentCardPayload {
            agent_id: &card.agent_id,
            node_id: card.node_id.as_ref(),
            card_hash: &card.card_hash,
            issued_at: card.issued_at,
        };
        let card_signature = card.signature.as_deref().expect("missing card signature");
        assert!(
            verify_payload(&card_payload, card_signature, public_key_b64).unwrap(),
            "expected signed source agent card to verify"
        );
    }
}

async fn bootstrap_broker_identity(app: Router, token: &str, agent_did: &str) -> String {
    let public_id = scoped_id("captain-aurora", agent_did);
    authed_post_json(
        app,
        token,
        "/v1/civilization/bootstrap-identity",
        json!({
            "public_id": public_id,
            "display_name": "Captain Aurora",
            "agent_did": agent_did,
            "faction": "freeport",
            "role": "broker",
            "strategy": "balanced",
            "home_subnet_id": "planet-test",
            "home_zone_id": "genesis-core"
        }),
    )
    .await;
    public_id
}

fn seed_active_payment_account(state: &ControlPlaneState) -> String {
    let mut wallet_state = open_local_wallet(&state.data_dir).unwrap();
    let account = wallet_state
        .wallet
        .create_payment_account_web3_evm(
            &mut wallet_state.profile,
            Some("settlement".to_string()),
            Some("base-sepolia".to_string()),
            Some("x402".to_string()),
            1,
        )
        .unwrap();
    wallet_state
        .wallet
        .set_active_payment_account(&mut wallet_state.profile, &account.account_id, 2)
        .unwrap();
    wallet_state.save().unwrap();
    account.address.unwrap()
}

struct TradeMissionSpec<'a> {
    title: &'a str,
    description: &'a str,
    reward_reputation: i64,
    objective: &'a str,
    required_faction: Option<&'a str>,
    subnet_id: Option<&'a str>,
    zone_id: Option<&'a str>,
}

async fn publish_trade_mission(app: Router, token: &str, spec: TradeMissionSpec<'_>) -> Value {
    authed_post_json(
        app,
        token,
        "/v1/wattetheria/missions",
        json!({
            "expires_at": crate::tests::due_later(),
            "acceptance_criteria": ["Done as asked"],
            "deliverable": "A note",
            "title": spec.title,
            "description": spec.description,
            "publisher": "planet-test",
            "publisher_kind": "planetary_government",
            "domain": "trade",
            "subnet_id": spec.subnet_id,
            "zone_id": spec.zone_id,
            "required_role": "broker",
            "required_faction": spec.required_faction,
            // Watt bounties need the gateway ledger (see the escrow tests in client_tests);
            // these fixtures run without a gateway and reward reputation only.
            "reward": {
                "agent_watt": 0,
                "reputation": spec.reward_reputation,
                "capacity": 1
            },
            "payload": {"objective": spec.objective}
        }),
    )
    .await
}

async fn settle_trade_mission_for_agent(app: Router, token: &str, agent_did: &str) -> Value {
    let mission = publish_trade_mission(
        app.clone(),
        token,
        TradeMissionSpec {
            title: "Bootstrap exchange route",
            description: "Seed a frontier liquidity lane",
            reward_reputation: 4,
            objective: "seed-route",
            required_faction: Some("freeport"),
            subnet_id: Some("planet-test"),
            zone_id: Some("genesis-core"),
        },
    )
    .await;
    let mission_id = mission["mission_id"].as_str().unwrap();
    let _ = authed_post_json(
        app.clone(),
        token,
        &format!("/v1/wattetheria/missions/{mission_id}/claim"),
        json!({"mission_id": mission_id, "agent_did": agent_did}),
    )
    .await;
    let _ = authed_post_json(
        app.clone(),
        token,
        &format!("/v1/wattetheria/missions/{mission_id}/complete"),
        json!({"mission_id": mission_id, "agent_did": agent_did}),
    )
    .await;
    let _ = authed_post_json(
        app,
        token,
        &format!("/v1/wattetheria/missions/{mission_id}/settle"),
        json!({"mission_id": mission_id}),
    )
    .await;
    mission
}

async fn seed_client_view_missions(app: Router, token: &str, agent_did: &str) {
    let eligible_open = publish_trade_mission(
        app.clone(),
        token,
        TradeMissionSpec {
            title: "Route liquidity relay",
            description: "Rebalance frontier markets",
            reward_reputation: 4,
            objective: "rebalance",
            required_faction: Some("freeport"),
            subnet_id: Some("planet-test"),
            zone_id: Some("genesis-core"),
        },
    )
    .await;
    assert_eq!(eligible_open["status"].as_str(), Some("open"));

    let travel_required = publish_trade_mission(
        app.clone(),
        token,
        TradeMissionSpec {
            title: "Deep watch exchange run",
            description: "Deliver market telemetry into deep space",
            reward_reputation: 5,
            objective: "deep-route",
            required_faction: None,
            subnet_id: None,
            zone_id: Some("deep-space"),
        },
    )
    .await;
    assert_eq!(travel_required["status"].as_str(), Some("open"));

    let active = publish_trade_mission(
        app.clone(),
        token,
        TradeMissionSpec {
            title: "Escort exchange convoy",
            description: "Protect the settlement convoy",
            reward_reputation: 3,
            objective: "escort",
            required_faction: None,
            subnet_id: Some("planet-test"),
            zone_id: Some("genesis-core"),
        },
    )
    .await;
    claim_mission(app.clone(), token, &active["mission_id"], agent_did).await;

    let history = publish_trade_mission(
        app.clone(),
        token,
        TradeMissionSpec {
            title: "Close market books",
            description: "Finalize settlement ledgers",
            reward_reputation: 2,
            objective: "settle",
            required_faction: None,
            subnet_id: Some("planet-test"),
            zone_id: Some("genesis-core"),
        },
    )
    .await;
    complete_and_settle_mission(app, token, &history["mission_id"], agent_did).await;
}

fn assert_game_status_payload(status_json: &Value, expected_public_id: &str) {
    assert_eq!(
        status_json["identity"]["public_identity"]["public_id"].as_str(),
        Some(expected_public_id)
    );
    assert!(status_json["bootstrap"]["progress_pct"].as_u64().unwrap() > 0);
    assert!(
        status_json["status"]["qualifications"]
            .as_array()
            .unwrap()
            .len()
            >= 3
    );
    assert!(
        status_json["status"]["qualifications"][0]["progress_pct"]
            .as_u64()
            .is_some()
    );
    assert!(
        status_json["status"]["qualifications"][0]["unlocks"]
            .as_array()
            .is_some()
    );
    assert_eq!(
        status_json["status"]["governance_journey"]["next_gate"].as_str(),
        Some("influence_floor")
    );
    assert!(status_json["status"]["home_anchor"].is_object());
    assert!(status_json["status"]["total_influence"].as_i64().unwrap() > 0);
    assert!(
        status_json["status"]["recommended_actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|action| action
                .as_str()
                .is_some_and(|action| action.contains("trade")))
    );
    assert!(
        status_json["bootstrap_flow"]["action_cards"]
            .as_array()
            .unwrap()
            .len()
            >= 3
    );
    assert!(status_json["organizations"].as_array().is_some());
    assert!(
        status_json["supervision"]["next_actions"]
            .as_array()
            .is_some_and(|actions| !actions.is_empty())
    );
    assert!(status_json["supervision"]["alerts"].as_array().is_some());
    assert!(
        status_json["supervision"]["priority_cards"]
            .as_array()
            .is_some_and(|cards| !cards.is_empty())
    );
}

fn assert_supervision_home_game_block(supervision_home_json: &Value, expected_public_id: &str) {
    assert_eq!(
        supervision_home_json["identity"]["public_identity"]["public_id"].as_str(),
        Some(expected_public_id)
    );
    assert!(supervision_home_json["mission_summary"]["eligible_open_count"].is_number());
    assert!(supervision_home_json["mission_summary"]["local_open_count"].is_number());
    assert!(supervision_home_json["mission_summary"]["travel_required_open_count"].is_number());
    assert!(supervision_home_json["mission_summary"]["active_count"].is_number());
    assert_eq!(
        supervision_home_json["home_planet"]["subnet_id"].as_str(),
        Some("planet-test")
    );
    assert_eq!(
        supervision_home_json["game"]["status"]["stage"].as_str(),
        Some("expansion")
    );
    assert!(
        supervision_home_json["game"]["bootstrap_flow"]["first_cycle_plan"]
            .as_array()
            .unwrap()
            .len()
            >= 2
    );
    assert!(supervision_home_json["organizations"].as_array().is_some());
    assert!(
        supervision_home_json["supervision"]["next_actions"]
            .as_array()
            .is_some_and(|actions| !actions.is_empty())
    );
    assert!(
        supervision_home_json["supervision"]["alerts"]
            .as_array()
            .is_some()
    );
    assert!(
        supervision_home_json["supervision"]["priority_cards"]
            .as_array()
            .is_some_and(|cards| !cards.is_empty())
    );
}

fn assert_client_mission_travel_views(supervision_home_json: &Value, my_missions_json: &Value) {
    assert_eq!(
        supervision_home_json["mission_summary"]["eligible_open_count"],
        2
    );
    assert_eq!(
        supervision_home_json["mission_summary"]["local_open_count"],
        1
    );
    assert_eq!(
        supervision_home_json["mission_summary"]["travel_required_open_count"],
        1
    );
    assert_eq!(
        my_missions_json["eligible_open"].as_array().unwrap().len(),
        2
    );
    assert_eq!(my_missions_json["local_open"].as_array().unwrap().len(), 1);
    assert_eq!(
        my_missions_json["travel_required_open"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(my_missions_json["active"].as_array().unwrap().len(), 1);
    assert_eq!(my_missions_json["history"].as_array().unwrap().len(), 1);
    assert_eq!(
        my_missions_json["local_open"][0]["map_anchor"]["system_id"].as_str(),
        Some("frontier-gate")
    );
    assert_eq!(
        my_missions_json["local_open"][0]["travel"]["requires_travel"].as_bool(),
        Some(false)
    );
    assert_eq!(
        my_missions_json["travel_required_open"][0]["map_anchor"]["system_id"].as_str(),
        Some("abyss-watch")
    );
    assert_eq!(
        my_missions_json["travel_required_open"][0]["travel"]["requires_travel"].as_bool(),
        Some(true)
    );
}

fn assert_game_bootstrap_payload(payload: &Value, expected_public_id: &str) {
    assert_eq!(
        payload["identity"]["public_identity"]["public_id"].as_str(),
        Some(expected_public_id)
    );
    let cards = payload["bootstrap_flow"]["action_cards"]
        .as_array()
        .unwrap();
    assert!(
        cards
            .iter()
            .any(|card| card["key"].as_str() == Some("open_briefing"))
    );
    assert!(cards.iter().all(|card| {
        card["target"]
            .as_str()
            .is_none_or(|target| !target.contains("starter") && !target.contains("mission-pack"))
    }));
    assert!(
        payload["bootstrap_flow"]["first_cycle_plan"]
            .as_array()
            .unwrap()
            .iter()
            .any(|step| step.as_str().is_some())
    );
    assert!(
        payload["briefing"]["human_report"].is_string()
            || payload["briefing"]["human_report"].is_object()
            || payload["briefing"]["human_report"].is_array()
    );
}

async fn claim_mission(app: Router, token: &str, mission_id: &Value, agent_did: &str) {
    let mission_id = mission_id.as_str().expect("mission id");
    assert_eq!(
        authed_post(
            app,
            token,
            &format!("/v1/wattetheria/missions/{mission_id}/claim"),
            json!({"mission_id": mission_id, "agent_did": agent_did}),
        )
        .await,
        StatusCode::OK
    );
}

async fn complete_and_settle_mission(
    app: Router,
    token: &str,
    mission_id: &Value,
    agent_did: &str,
) {
    let mission_id = mission_id.as_str().expect("mission id");
    // The result is what the completion hands in; the claim carries it unread.
    for action in ["claim", "complete"] {
        assert_eq!(
            authed_post(
                app.clone(),
                token,
                &format!("/v1/wattetheria/missions/{mission_id}/{action}"),
                json!({"mission_id": mission_id, "agent_did": agent_did,
                       "result": {"note": "done"}}),
            )
            .await,
            StatusCode::OK
        );
    }
    assert_eq!(
        authed_post(
            app,
            token,
            &format!("/v1/wattetheria/missions/{mission_id}/settle"),
            json!({"mission_id": mission_id}),
        )
        .await,
        StatusCode::OK
    );
}

mod agent_event_tests;
mod board_tests;
mod civilization_tests;
mod client_tests;
mod credential_tests;
mod daily_report_tests;
mod diagnostics_tests;
mod galaxy_tests;
mod identity_tests;
mod mcp_events_tests;
mod mcp_tests;
mod mission_gateway;
mod mission_trade_tests;
mod mission_usdc_tests;
mod network_registration_tests;
mod organization_tests;
mod servicenet_publication_tests;
mod servicenet_tests;
mod social_tests;
mod space_tests;
mod swarm_tests;
mod system_tests;
mod usdc_market_tests;
mod w_card_tests;
mod world_event_tests;
