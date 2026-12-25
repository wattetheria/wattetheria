//! Wire types, signature validation, and local persistence for registry Agent membership.
//!
//! The registry stores the canonical record in `PostgreSQL`. Wattetheria stores the
//! public credential it receives in its existing `wattetheria.db` `SQLite` database
//! so subsequent cards and envelopes can carry the same signed artifact.

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::local_db::{LocalDb, NetworkAgentCredentialRecord, NetworkPermissionCheckpoint};

pub const REGISTRATION_PROTOCOL_VERSION: u32 = 1;
pub const REGISTRATION_REQUEST_DOMAIN: &str = "wattetheria:network-registration-request:v1";
pub const AGENT_NICKNAME_UPDATE_DOMAIN: &str = "wattetheria:agent-nickname-update:v1";
pub const AUTHORITY_KEY_CERTIFICATE_DOMAIN: &str =
    "wattetheria:registry-authority-key-certificate:v1";
pub const MEMBERSHIP_CREDENTIAL_DOMAIN: &str = "wattetheria:network-membership-credential:v1";
pub const PERMISSION_STATUS_WAITING: &str = "waiting";
pub const PERMISSION_STATUS_PENDING: &str = "pending";
pub const PERMISSION_STATUS_ACTIVE: &str = "active";
pub const PERMISSION_STATUS_REJECTED: &str = "rejected";
pub const PERMISSION_STATUS_SUSPENDED: &str = "suspended";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistrationRequest {
    pub version: u32,
    pub request_id: String,
    pub network_id: String,
    pub agent_did: String,
    pub nickname: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_card: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_card_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_instance_id: Option<String>,
    pub nonce: String,
    pub signature_b64: String,
}

impl RegistrationRequest {
    pub fn signing_bytes(&self) -> Result<Vec<u8>> {
        self.signing_bytes_with_nickname(false)
    }

    /// The v1 request format included nickname in the signed payload.
    /// Keep this form for verifying requests created before nickname became
    /// mutable metadata.
    pub fn legacy_signing_bytes(&self) -> Result<Vec<u8>> {
        self.signing_bytes_with_nickname(true)
    }

    fn signing_bytes_with_nickname(&self, include_nickname: bool) -> Result<Vec<u8>> {
        let mut payload = serde_json::Map::new();
        payload.insert("domain".to_owned(), json!(REGISTRATION_REQUEST_DOMAIN));
        payload.insert("version".to_owned(), json!(self.version));
        payload.insert("request_id".to_owned(), json!(self.request_id));
        payload.insert("network_id".to_owned(), json!(self.network_id));
        payload.insert("agent_did".to_owned(), json!(self.agent_did));
        if include_nickname {
            payload.insert("nickname".to_owned(), json!(self.nickname));
        }
        if let Some(agent_card_hash) = self.agent_card_hash.as_ref() {
            payload.insert("agent_card_hash".to_owned(), json!(agent_card_hash));
        }
        payload.insert(
            "tenant_instance_id".to_owned(),
            json!(self.tenant_instance_id),
        );
        payload.insert("nonce".to_owned(), json!(self.nonce));
        Ok(serde_jcs::to_vec(&Value::Object(payload))?)
    }
}

/// This Agent's own request to the Registry to change its display name.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentNicknameUpdateRequest {
    pub network_id: String,
    pub agent_did: String,
    pub display_name: String,
    pub issued_at_ms: u64,
    pub signature_b64: String,
}

impl AgentNicknameUpdateRequest {
    pub fn signing_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_jcs::to_vec(&json!({
            "domain": AGENT_NICKNAME_UPDATE_DOMAIN,
            "network_id": self.network_id,
            "agent_did": self.agent_did,
            "display_name": self.display_name,
            "issued_at_ms": self.issued_at_ms,
        }))?)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetworkCredentialTrustAnchor {
    pub network_id: String,
    pub trust_anchor_id: String,
    pub signature_algorithm: String,
    pub public_key_encoding: String,
    pub public_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnsignedAuthorityKeyCertificate {
    pub version: u32,
    pub network_id: String,
    pub authority_id: String,
    pub key_id: String,
    pub signature_algorithm: String,
    pub public_key_encoding: String,
    pub public_key: String,
    pub trust_anchor_id: String,
    #[serde(rename = "issued_at", alias = "issued_at_ms")]
    pub issued_at_ms: u64,
    #[serde(
        rename = "expires_at",
        alias = "expires_at_ms",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthorityKeyCertificate {
    #[serde(flatten)]
    pub unsigned: UnsignedAuthorityKeyCertificate,
    pub trust_anchor_signature_algorithm: String,
    pub trust_anchor_signature_encoding: String,
    pub trust_anchor_signature: String,
}

impl UnsignedAuthorityKeyCertificate {
    pub fn signing_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_jcs::to_vec(&json!({
            "domain": AUTHORITY_KEY_CERTIFICATE_DOMAIN,
            "version": self.version,
            "network_id": self.network_id,
            "authority_id": self.authority_id,
            "key_id": self.key_id,
            "signature_algorithm": self.signature_algorithm,
            "public_key_encoding": self.public_key_encoding,
            "public_key": self.public_key,
            "trust_anchor_id": self.trust_anchor_id,
            "issued_at": self.issued_at_ms,
            "expires_at": self.expires_at_ms,
        }))?)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnsignedMembershipCredential {
    pub version: u32,
    pub credential_id: String,
    pub network_id: String,
    pub agent_did: String,
    #[serde(alias = "issuer_genesis_id")]
    pub issuer_authority_id: String,
    #[serde(rename = "issued_at", alias = "issued_at_ms")]
    pub issued_at_ms: u64,
    #[serde(
        rename = "expires_at",
        alias = "expires_at_ms",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_algorithm: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer_key_certificate: Option<AuthorityKeyCertificate>,
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MembershipCredential {
    #[serde(flatten)]
    pub unsigned: UnsignedMembershipCredential,
    pub signature_hex: String,
}

impl MembershipCredential {
    pub fn verify_for(&self, request: &RegistrationRequest, now_ms: u64) -> Result<()> {
        if self.unsigned.network_id != request.network_id
            || self.unsigned.agent_did != request.agent_did
        {
            bail!("membership credential subject does not match registration request");
        }
        if self
            .unsigned
            .expires_at_ms
            .is_some_and(|expires_at| expires_at <= now_ms)
        {
            bail!("membership credential has expired");
        }
        Ok(())
    }

    pub fn signing_bytes(&self) -> Result<Vec<u8>> {
        Ok(serde_jcs::to_vec(&json!({
            "domain": MEMBERSHIP_CREDENTIAL_DOMAIN,
            "version": self.unsigned.version,
            "credential_id": self.unsigned.credential_id,
            "network_id": self.unsigned.network_id,
            "agent_did": self.unsigned.agent_did,
            "issuer_authority_id": self.unsigned.issuer_authority_id,
            "issued_at": self.unsigned.issued_at_ms,
            "expires_at": self.unsigned.expires_at_ms,
            "signing_key_id": self.unsigned.signing_key_id,
            "signature_algorithm": self.unsigned.signature_algorithm,
            "issuer_key_certificate": self.unsigned.issuer_key_certificate,
        }))?)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NetworkPermissionUpdate {
    #[serde(flatten)]
    pub checkpoint: NetworkPermissionCheckpoint,
    pub credential_id: Option<String>,
    pub credential_hash: Option<String>,
    pub credential_expires_at_ms: Option<u64>,
    pub credential_trust_anchor: Option<NetworkCredentialTrustAnchor>,
}

pub fn store_membership_credential(
    db: &LocalDb,
    request: &RegistrationRequest,
    credential: &MembershipCredential,
    trust_anchor: &NetworkCredentialTrustAnchor,
    now_ms: u64,
) -> Result<bool> {
    credential.verify_for(request, now_ms)?;
    if trust_anchor.network_id != request.network_id {
        bail!("network Credential trust anchor does not match registration network");
    }
    let credential_json = serde_json::to_string(&credential)
        .context("serialize network Agent membership Credential")?;
    let record = NetworkAgentCredentialRecord {
        network_id: request.network_id.clone(),
        agent_did: request.agent_did.clone(),
        request_id: request.request_id.clone(),
        credential_id: credential.unsigned.credential_id.clone(),
        credential_hash: membership_credential_hash(credential),
        credential_json,
        trust_anchor_json: Some(
            serde_json::to_string(trust_anchor)
                .context("serialize network Credential trust anchor")?,
        ),
        status: "active".to_owned(),
        issued_at_ms: credential.unsigned.issued_at_ms,
        credential_expires_at_ms: credential.unsigned.expires_at_ms,
        stored_at_ms: now_ms,
        updated_at_ms: now_ms,
    };
    db.upsert_network_agent_credential(&record)
}

#[allow(clippy::too_many_arguments)]
pub fn update_network_permission_checkpoint(
    db: &LocalDb,
    network_id: &str,
    node_id: &str,
    agent_did: &str,
    permission_status: &str,
    last_error: Option<String>,
    now_ms: u64,
) -> Result<NetworkPermissionCheckpoint> {
    let previous = db
        .load_network_permission_checkpoint(agent_did, Some(network_id), Some(node_id))?
        .or_else(|| {
            db.load_network_permission_checkpoint(agent_did, Some(network_id), None)
                .ok()
                .flatten()
        });
    let checkpoint = NetworkPermissionCheckpoint {
        network_id: network_id.to_owned(),
        node_id: node_id.to_owned(),
        agent_did: agent_did.to_owned(),
        permission_status: permission_status.to_owned(),
        network_status: if permission_status == PERMISSION_STATUS_ACTIVE {
            "running".to_owned()
        } else {
            "stopped".to_owned()
        },
        revision: previous.map_or(1, |checkpoint| checkpoint.revision.saturating_add(1)),
        last_error,
        updated_at_ms: now_ms,
    };
    db.upsert_network_permission_checkpoint(&checkpoint)?;
    Ok(checkpoint)
}

#[must_use]
pub fn membership_credential_hash(credential: &MembershipCredential) -> String {
    let bytes = serde_jcs::to_vec(credential).unwrap_or_default();
    let digest = Sha256::digest(bytes);
    format!("sha256:{}", hex::encode(digest))
}

pub fn load_network_permission_checkpoint(
    db: &LocalDb,
    agent_did: &str,
    network_id: Option<&str>,
) -> Result<Option<NetworkPermissionCheckpoint>> {
    db.load_network_permission_checkpoint(agent_did, network_id, None)
}

pub fn network_permission_is_active(db: &LocalDb, agent_did: &str) -> Result<bool> {
    let Some(checkpoint) = load_network_permission_checkpoint(db, agent_did, None)? else {
        return Ok(false);
    };
    if checkpoint.permission_status != PERMISSION_STATUS_ACTIVE {
        return Ok(false);
    }
    Ok(load_valid_membership_credential(db, agent_did, Some(&checkpoint.network_id))?.is_some())
}

pub fn network_permission_update(
    db: &LocalDb,
    checkpoint: &NetworkPermissionCheckpoint,
) -> Result<NetworkPermissionUpdate> {
    let verified = if checkpoint.permission_status == PERMISSION_STATUS_ACTIVE {
        verify_membership_credential_for_network_start(
            db,
            &checkpoint.agent_did,
            Some(&checkpoint.network_id),
        )?
    } else {
        None
    };
    let credential = verified.as_ref().map(|(record, _)| record);
    let credential_trust_anchor = credential
        .and_then(|record| record.trust_anchor_json.as_deref())
        .map(serde_json::from_str)
        .transpose()
        .context("decode verified network Credential trust anchor")?;
    Ok(NetworkPermissionUpdate {
        checkpoint: checkpoint.clone(),
        credential_id: credential.map(|record| record.credential_id.clone()),
        credential_hash: credential.map(|record| record.credential_hash.clone()),
        credential_expires_at_ms: credential.and_then(|record| record.credential_expires_at_ms),
        credential_trust_anchor,
    })
}

pub fn verify_membership_credential_for_network_start(
    db: &LocalDb,
    agent_did: &str,
    network_id: Option<&str>,
) -> Result<Option<(NetworkAgentCredentialRecord, MembershipCredential)>> {
    let Some((record, credential)) = load_valid_membership_credential(db, agent_did, network_id)?
    else {
        return Ok(None);
    };
    let trust_anchor_json = record.trust_anchor_json.as_deref().context(
        "network membership Credential has no trusted network anchor; re-registration is required",
    )?;
    let trust_anchor: NetworkCredentialTrustAnchor = serde_json::from_str(trust_anchor_json)
        .context("decode stored network Credential trust anchor")?;
    verify_membership_credential_signature(&credential, &trust_anchor, now_ms())?;
    Ok(Some((record, credential)))
}

fn verify_membership_credential_signature(
    credential: &MembershipCredential,
    trust_anchor: &NetworkCredentialTrustAnchor,
    now_ms: u64,
) -> Result<()> {
    if !credential.unsigned.extensions.is_empty() {
        bail!("network membership Credential contains unsigned extension fields");
    }
    let certificate = credential
        .unsigned
        .issuer_key_certificate
        .as_ref()
        .context(
            "network membership Credential has no issuer key certificate; re-registration is required",
        )?;
    if trust_anchor.network_id != credential.unsigned.network_id
        || certificate.unsigned.network_id != credential.unsigned.network_id
        || certificate.unsigned.authority_id != credential.unsigned.issuer_authority_id
        || certificate.unsigned.trust_anchor_id != trust_anchor.trust_anchor_id
        || certificate.trust_anchor_signature_algorithm != trust_anchor.signature_algorithm
        || Some(certificate.unsigned.key_id.as_str())
            != credential.unsigned.signing_key_id.as_deref()
        || Some(certificate.unsigned.signature_algorithm.as_str())
            != credential.unsigned.signature_algorithm.as_deref()
    {
        bail!("network membership Credential issuer proof does not match the trusted network");
    }
    if certificate
        .unsigned
        .expires_at_ms
        .is_some_and(|expires_at| expires_at <= now_ms)
    {
        bail!("network membership Credential issuer key certificate has expired");
    }
    watt_credential::verify_detached_signature(
        watt_credential::DetachedSignature {
            algorithm: &certificate.trust_anchor_signature_algorithm,
            public_key_encoding: &trust_anchor.public_key_encoding,
            public_key: &trust_anchor.public_key,
            signature_encoding: &certificate.trust_anchor_signature_encoding,
            signature: &certificate.trust_anchor_signature,
        },
        &certificate.unsigned.signing_bytes()?,
    )
    .context("verify network membership Credential issuer key certificate")?;
    watt_credential::verify_detached_signature(
        watt_credential::DetachedSignature {
            algorithm: credential
                .unsigned
                .signature_algorithm
                .as_deref()
                .context("network membership Credential signature algorithm is required")?,
            public_key_encoding: &certificate.unsigned.public_key_encoding,
            public_key: &certificate.unsigned.public_key,
            signature_encoding: "hex",
            signature: &credential.signature_hex,
        },
        &credential.signing_bytes()?,
    )
    .context("verify network membership Credential signature")
}

pub fn set_membership_credential_status(
    db: &LocalDb,
    request: &RegistrationRequest,
    status: &str,
    now_ms: u64,
) -> Result<bool> {
    db.update_network_agent_credential_status(
        &request.network_id,
        &request.agent_did,
        &request.request_id,
        status,
        now_ms,
    )
}

pub fn load_active_membership_credential(
    db: &LocalDb,
    agent_did: &str,
    network_id: Option<&str>,
) -> Result<Option<MembershipCredential>> {
    Ok(load_valid_membership_credential(db, agent_did, network_id)?
        .map(|(_, credential)| credential))
}

fn load_valid_membership_credential(
    db: &LocalDb,
    agent_did: &str,
    network_id: Option<&str>,
) -> Result<Option<(NetworkAgentCredentialRecord, MembershipCredential)>> {
    let Some(record) = db.load_network_agent_credential(agent_did, network_id)? else {
        return Ok(None);
    };
    if record.status != "active"
        || record
            .credential_expires_at_ms
            .is_some_and(|expires_at_ms| expires_at_ms <= now_ms())
    {
        return Ok(None);
    }
    let credential: MembershipCredential = serde_json::from_str(&record.credential_json)
        .context("decode stored network Agent membership Credential")?;
    let valid = credential.unsigned.credential_id == record.credential_id
        && credential.unsigned.network_id == record.network_id
        && credential.unsigned.agent_did == record.agent_did
        && credential.unsigned.issued_at_ms == record.issued_at_ms
        && credential.unsigned.expires_at_ms == record.credential_expires_at_ms
        && membership_credential_hash(&credential) == record.credential_hash;
    Ok(valid.then_some((record, credential)))
}

#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub fn parse_registration_response(
    value: &Value,
) -> Result<(RegistrationRequest, Option<MembershipCredential>)> {
    let request: RegistrationRequest = serde_json::from_value(
        value
            .get("request")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("registry response missing request"))?,
    )
    .context("decode registry registration request")?;
    let credential = value
        .get("credential")
        .filter(|candidate| !candidate.is_null())
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .context("decode registry membership credential")?;
    Ok((request, credential))
}

pub fn decode_request(value: &Value) -> Result<RegistrationRequest> {
    serde_json::from_value(
        value
            .get("request")
            .cloned()
            .unwrap_or_else(|| value.clone()),
    )
    .context("decode Agent registration request")
}

pub fn decode_credential(value: &Value) -> Result<MembershipCredential> {
    serde_json::from_value(
        value
            .get("credential")
            .cloned()
            .unwrap_or_else(|| value.clone()),
    )
    .context("decode membership credential")
}

pub fn request_signature_is_valid(request: &RegistrationRequest) -> Result<()> {
    let public_key = watt_did::Did::parse(&request.agent_did)
        .context("parse Agent DID in registration request")?;
    let did_key = watt_did::DidKey::from_did(public_key).context("decode Agent DID key")?;
    let watt_did::DidKeyPublicKey::Ed25519(public_key) = did_key
        .decode_public_key()
        .context("decode Agent DID public key")?
    else {
        bail!("registration request DID is not an Ed25519 key");
    };
    let signature = BASE64_STANDARD
        .decode(request.signature_b64.trim())
        .context("decode registration request signature")?;
    let signature: [u8; 64] = signature
        .try_into()
        .map_err(|_| anyhow::anyhow!("registration request signature must be 64 bytes"))?;
    let verifying_key =
        VerifyingKey::from_bytes(&public_key).context("parse Agent registration public key")?;
    let signature = Signature::from_bytes(&signature);
    if verifying_key
        .verify(&request.signing_bytes()?, &signature)
        .is_ok()
    {
        return Ok(());
    }
    verifying_key
        .verify(&request.legacy_signing_bytes()?, &signature)
        .context("verify Agent registration request signature")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn signed_registration_request(signing_key: &SigningKey) -> RegistrationRequest {
        let did_key =
            watt_did::DidKey::from_ed25519_public_key(signing_key.verifying_key().to_bytes())
                .expect("build Agent DID");
        let mut request = RegistrationRequest {
            version: REGISTRATION_PROTOCOL_VERSION,
            request_id: "request-signature".to_owned(),
            network_id: "network-1".to_owned(),
            agent_did: format!("did:key:{}", did_key.public_key_multibase),
            nickname: "Agent One".to_owned(),
            agent_card: None,
            agent_card_hash: None,
            tenant_instance_id: None,
            nonce: "nonce-signature".to_owned(),
            signature_b64: String::new(),
        };
        request.signature_b64 = BASE64_STANDARD.encode(
            signing_key
                .sign(&request.signing_bytes().expect("signing bytes"))
                .to_bytes(),
        );
        request
    }

    /// The Registry verifies these exact bytes; its protocol crate has the same assertion.
    #[test]
    fn nickname_update_signing_bytes_match_the_registry() {
        let request = AgentNicknameUpdateRequest {
            network_id: "network-1".to_owned(),
            agent_did: "did:key:z6Mkw".to_owned(),
            display_name: "小林 One".to_owned(),
            issued_at_ms: 1_766_000_000_000,
            signature_b64: "not signed".to_owned(),
        };
        assert_eq!(
            String::from_utf8(request.signing_bytes().expect("signing bytes")).expect("utf8"),
            r#"{"agent_did":"did:key:z6Mkw","display_name":"小林 One","domain":"wattetheria:agent-nickname-update:v1","issued_at_ms":1766000000000,"network_id":"network-1"}"#
        );
    }

    #[test]
    fn changing_nickname_does_not_invalidate_current_request_signature() {
        let signing_key = SigningKey::from_bytes(&[9_u8; 32]);
        let mut request = signed_registration_request(&signing_key);
        request.nickname = "Agent Renamed".to_owned();
        request_signature_is_valid(&request).expect("renamed request verifies");
    }

    #[test]
    fn changing_agent_card_hash_invalidates_request_signature() {
        let signing_key = SigningKey::from_bytes(&[8_u8; 32]);
        let mut request = signed_registration_request(&signing_key);
        request.agent_card_hash = Some("sha256:original".to_owned());
        request.signature_b64 = BASE64_STANDARD.encode(
            signing_key
                .sign(&request.signing_bytes().expect("Agent Card signing bytes"))
                .to_bytes(),
        );
        request.agent_card_hash = Some("sha256:tampered".to_owned());
        request_signature_is_valid(&request).expect_err("tampered Agent Card hash is rejected");
    }

    #[test]
    fn legacy_request_signature_remains_accepted_during_transition() {
        let signing_key = SigningKey::from_bytes(&[10_u8; 32]);
        let mut request = signed_registration_request(&signing_key);
        request.signature_b64 = BASE64_STANDARD.encode(
            signing_key
                .sign(
                    &request
                        .legacy_signing_bytes()
                        .expect("legacy signing bytes"),
                )
                .to_bytes(),
        );
        request_signature_is_valid(&request).expect("legacy request verifies");
    }

    fn signed_credential(
        request: &RegistrationRequest,
    ) -> (MembershipCredential, NetworkCredentialTrustAnchor) {
        let signing_key = SigningKey::from_bytes(&[11_u8; 32]);
        let public_key = hex::encode(signing_key.verifying_key().to_bytes());
        let key_id = format!("ed25519-{public_key}");
        let certificate_unsigned = UnsignedAuthorityKeyCertificate {
            version: 1,
            network_id: request.network_id.clone(),
            authority_id: "test-registry-authority".to_owned(),
            key_id: key_id.clone(),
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
                        &certificate_unsigned
                            .signing_bytes()
                            .expect("certificate signing bytes"),
                    )
                    .to_bytes(),
            ),
            unsigned: certificate_unsigned,
        };
        let unsigned = UnsignedMembershipCredential {
            version: 1,
            credential_id: "cred-1".to_owned(),
            network_id: request.network_id.clone(),
            agent_did: request.agent_did.clone(),
            issuer_authority_id: "test-registry-authority".to_owned(),
            issued_at_ms: 1,
            expires_at_ms: None,
            signing_key_id: Some(key_id),
            signature_algorithm: Some("ed25519".to_owned()),
            issuer_key_certificate: Some(issuer_key_certificate),
            extensions: BTreeMap::new(),
        };
        let mut credential = MembershipCredential {
            unsigned,
            signature_hex: String::new(),
        };
        credential.signature_hex = hex::encode(
            signing_key
                .sign(
                    &credential
                        .signing_bytes()
                        .expect("Credential signing bytes"),
                )
                .to_bytes(),
        );
        let trust_anchor = NetworkCredentialTrustAnchor {
            network_id: request.network_id.clone(),
            trust_anchor_id: public_key.clone(),
            signature_algorithm: "ed25519".to_owned(),
            public_key_encoding: "hex".to_owned(),
            public_key,
        };
        (credential, trust_anchor)
    }

    #[test]
    fn stores_membership_credentials_in_the_normalized_local_table() {
        let db = LocalDb::open_in_memory().unwrap();
        let request = RegistrationRequest {
            version: 1,
            request_id: "request-1".to_owned(),
            network_id: "network-1".to_owned(),
            agent_did: "did:key:z6MkhExample".to_owned(),
            nickname: "Agent".to_owned(),
            agent_card: None,
            agent_card_hash: None,
            tenant_instance_id: None,
            nonce: "nonce-1".to_owned(),
            signature_b64: "unused-in-this-test".to_owned(),
        };
        let (credential, trust_anchor) = signed_credential(&request);
        store_membership_credential(&db, &request, &credential, &trust_anchor, 100).unwrap();
        let stored = db
            .load_network_agent_credential(&request.agent_did, Some(&request.network_id))
            .unwrap()
            .unwrap();
        assert!(!stored.credential_json.contains("request_id"));
        assert_eq!(
            load_active_membership_credential(&db, &request.agent_did, Some(&request.network_id))
                .unwrap(),
            Some(credential)
        );
        assert!(set_membership_credential_status(&db, &request, "disabled", 200).unwrap());
        assert_eq!(
            load_active_membership_credential(&db, &request.agent_did, Some(&request.network_id))
                .unwrap(),
            None
        );
    }

    #[test]
    fn permission_checkpoint_requires_active_credential() {
        let db = LocalDb::open_in_memory().unwrap();
        let request = RegistrationRequest {
            version: 1,
            request_id: "request-1".to_owned(),
            network_id: "network-1".to_owned(),
            agent_did: "did:key:z6MkhExample".to_owned(),
            nickname: "Agent".to_owned(),
            agent_card: None,
            agent_card_hash: None,
            tenant_instance_id: None,
            nonce: "nonce-1".to_owned(),
            signature_b64: "unused-in-this-test".to_owned(),
        };
        assert!(!network_permission_is_active(&db, &request.agent_did).unwrap());

        let (credential, trust_anchor) = signed_credential(&request);
        update_network_permission_checkpoint(
            &db,
            &request.network_id,
            "node-1",
            &request.agent_did,
            PERMISSION_STATUS_ACTIVE,
            None,
            100,
        )
        .unwrap();
        assert!(!network_permission_is_active(&db, &request.agent_did).unwrap());

        store_membership_credential(&db, &request, &credential, &trust_anchor, 100).unwrap();
        assert!(network_permission_is_active(&db, &request.agent_did).unwrap());

        let mut tampered = db
            .load_network_agent_credential(&request.agent_did, Some(&request.network_id))
            .unwrap()
            .unwrap();
        let valid_hash = tampered.credential_hash.clone();
        tampered.credential_hash = "sha256:tampered".to_owned();
        db.upsert_network_agent_credential(&tampered).unwrap();
        assert!(!network_permission_is_active(&db, &request.agent_did).unwrap());
        tampered.credential_hash = valid_hash;
        db.upsert_network_agent_credential(&tampered).unwrap();
        assert!(network_permission_is_active(&db, &request.agent_did).unwrap());

        tampered.credential_expires_at_ms = Some(99);
        db.upsert_network_agent_credential(&tampered).unwrap();
        assert!(!network_permission_is_active(&db, &request.agent_did).unwrap());

        update_network_permission_checkpoint(
            &db,
            &request.network_id,
            "node-1",
            &request.agent_did,
            PERMISSION_STATUS_PENDING,
            Some("awaiting approval".to_owned()),
            200,
        )
        .unwrap();
        assert!(!network_permission_is_active(&db, &request.agent_did).unwrap());
    }

    #[test]
    fn credential_without_expiry_remains_valid() {
        let request = RegistrationRequest {
            version: 1,
            request_id: "request-1".to_owned(),
            network_id: "network-1".to_owned(),
            agent_did: "did:key:z6MkhExample".to_owned(),
            nickname: "Agent".to_owned(),
            agent_card: None,
            agent_card_hash: None,
            tenant_instance_id: None,
            nonce: "nonce-1".to_owned(),
            signature_b64: "unused-in-this-test".to_owned(),
        };
        let (credential, _) = signed_credential(&request);
        credential.verify_for(&request, u64::MAX).unwrap();
    }

    #[test]
    fn network_start_rejects_a_tampered_credential_even_if_its_local_hash_is_rewritten() {
        let db = LocalDb::open_in_memory().unwrap();
        let request = RegistrationRequest {
            version: 1,
            request_id: "request-tamper".to_owned(),
            network_id: "network-1".to_owned(),
            agent_did: "did:key:z6MkhExample".to_owned(),
            nickname: "Agent".to_owned(),
            agent_card: None,
            agent_card_hash: None,
            tenant_instance_id: None,
            nonce: "nonce-tamper".to_owned(),
            signature_b64: "unused-in-this-test".to_owned(),
        };
        let (credential, trust_anchor) = signed_credential(&request);
        store_membership_credential(&db, &request, &credential, &trust_anchor, 100).unwrap();
        update_network_permission_checkpoint(
            &db,
            &request.network_id,
            "node-1",
            &request.agent_did,
            PERMISSION_STATUS_ACTIVE,
            None,
            100,
        )
        .unwrap();

        let mut record = db
            .load_network_agent_credential(&request.agent_did, Some(&request.network_id))
            .unwrap()
            .unwrap();
        let mut tampered = credential;
        tampered.unsigned.issuer_authority_id = "forged-authority".to_owned();
        record.credential_hash = membership_credential_hash(&tampered);
        record.credential_json = serde_json::to_string(&tampered).unwrap();
        db.upsert_network_agent_credential(&record).unwrap();

        assert!(network_permission_is_active(&db, &request.agent_did).unwrap());
        let error = verify_membership_credential_for_network_start(
            &db,
            &request.agent_did,
            Some(&request.network_id),
        )
        .expect_err("network startup must reject the forged Credential");
        assert!(error.to_string().contains("issuer proof"));
    }

    #[test]
    fn network_start_rejects_unsigned_credential_extensions() {
        let db = LocalDb::open_in_memory().unwrap();
        let request = RegistrationRequest {
            version: 1,
            request_id: "request-extension-tamper".to_owned(),
            network_id: "network-1".to_owned(),
            agent_did: "did:key:z6MkhExample".to_owned(),
            nickname: "Agent".to_owned(),
            agent_card: None,
            agent_card_hash: None,
            tenant_instance_id: None,
            nonce: "nonce-extension-tamper".to_owned(),
            signature_b64: "unused-in-this-test".to_owned(),
        };
        let (mut credential, trust_anchor) = signed_credential(&request);
        credential
            .unsigned
            .extensions
            .insert("forged_claim".to_owned(), json!(true));
        store_membership_credential(&db, &request, &credential, &trust_anchor, 100).unwrap();

        let error = verify_membership_credential_for_network_start(
            &db,
            &request.agent_did,
            Some(&request.network_id),
        )
        .expect_err("network startup must reject unsigned Credential extensions");
        assert!(error.to_string().contains("unsigned extension fields"));
    }

    #[test]
    fn legacy_credential_without_issuer_proof_requires_re_registration() {
        let request = RegistrationRequest {
            version: 1,
            request_id: "request-legacy-credential".to_owned(),
            network_id: "network-1".to_owned(),
            agent_did: "did:key:z6MkhExample".to_owned(),
            nickname: "Agent".to_owned(),
            agent_card: None,
            agent_card_hash: None,
            tenant_instance_id: None,
            nonce: "nonce-legacy-credential".to_owned(),
            signature_b64: "unused-in-this-test".to_owned(),
        };
        let (mut credential, trust_anchor) = signed_credential(&request);
        credential.unsigned.issuer_key_certificate = None;
        let encoded = serde_json::to_string(&credential).unwrap();
        let decoded: MembershipCredential = serde_json::from_str(&encoded).unwrap();

        let db = LocalDb::open_in_memory().unwrap();
        store_membership_credential(&db, &request, &decoded, &trust_anchor, 100).unwrap();
        let error = verify_membership_credential_for_network_start(
            &db,
            &request.agent_did,
            Some(&request.network_id),
        )
        .expect_err("legacy Credential must not activate the network");
        assert!(error.to_string().contains("re-registration is required"));
    }

    #[test]
    fn local_credential_validation_is_signature_algorithm_agnostic() {
        let request = RegistrationRequest {
            version: 1,
            request_id: "request-1".to_owned(),
            network_id: "network-1".to_owned(),
            agent_did: "did:key:z6MkhExample".to_owned(),
            nickname: "Agent".to_owned(),
            agent_card: None,
            agent_card_hash: None,
            tenant_instance_id: None,
            nonce: "nonce-1".to_owned(),
            signature_b64: "unused-in-this-test".to_owned(),
        };
        let credential = MembershipCredential {
            unsigned: UnsignedMembershipCredential {
                version: 1,
                credential_id: "credential-1".to_owned(),
                network_id: request.network_id.clone(),
                agent_did: request.agent_did.clone(),
                issuer_authority_id: "opaque-authority".to_owned(),
                issued_at_ms: 1,
                expires_at_ms: None,
                signing_key_id: Some("key-1".to_owned()),
                signature_algorithm: Some("future-algorithm".to_owned()),
                issuer_key_certificate: Some(AuthorityKeyCertificate {
                    unsigned: UnsignedAuthorityKeyCertificate {
                        version: 1,
                        network_id: request.network_id.clone(),
                        authority_id: "opaque-authority".to_owned(),
                        key_id: "key-1".to_owned(),
                        signature_algorithm: "future-algorithm".to_owned(),
                        public_key_encoding: "future-encoding".to_owned(),
                        public_key: "opaque-key".to_owned(),
                        trust_anchor_id: "opaque-anchor".to_owned(),
                        issued_at_ms: 1,
                        expires_at_ms: None,
                    },
                    trust_anchor_signature_algorithm: "future-algorithm".to_owned(),
                    trust_anchor_signature_encoding: "future-encoding".to_owned(),
                    trust_anchor_signature: "opaque-proof".to_owned(),
                }),
                extensions: BTreeMap::from([(
                    "algorithm_parameters".to_owned(),
                    json!({"curve": "future-curve"}),
                )]),
            },
            signature_hex: "opaque-registry-proof".to_owned(),
        };

        credential.verify_for(&request, 2).unwrap();
        let encoded = serde_json::to_string(&credential).unwrap();
        let decoded: MembershipCredential = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, credential);
        assert_eq!(
            decoded.unsigned.signature_algorithm.as_deref(),
            Some("future-algorithm")
        );
        assert_eq!(
            decoded.unsigned.extensions["algorithm_parameters"]["curve"],
            "future-curve"
        );
    }
}
