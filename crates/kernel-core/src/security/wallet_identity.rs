use crate::signing::PayloadSigner;
use anyhow::{Context, Result};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use watt_did::{Did, DidKey, PaymentAccountBindingProof, PaymentAccountCustody};
use watt_wallet::{
    ExternalAgentPaymentAccountBindingProofOptions, FileKeyStore, FileWalletMetadataStore,
    KeyMaterialInfo, KeyStore, PaymentAccount, PaymentAccountSigner, PaymentAccountStatus,
    SignatureBytes, Wallet, WalletProfileMetadata,
    build_payment_account_binding_proof_with_agent_signer,
};

const DEFAULT_WALLET_PROFILE_ID: &str = "default";

pub type LocalWallet = Wallet<FileKeyStore, FileWalletMetadataStore>;

pub struct LocalWalletState {
    pub wallet: LocalWallet,
    pub profile: WalletProfileMetadata,
}

impl LocalWalletState {
    pub fn save(&self) -> Result<()> {
        Ok(self.wallet.save_profile(&self.profile)?)
    }
}

pub fn open_local_wallet(data_dir: impl AsRef<Path>) -> Result<LocalWalletState> {
    let data_dir = data_dir.as_ref();
    fs::create_dir_all(data_dir).context("create data directory for wallet")?;
    let wallet_paths = wallet_paths(data_dir);
    let metadata_store = FileWalletMetadataStore::new(&wallet_paths.metadata_path);
    let keystore =
        FileKeyStore::open(&wallet_paths.keystore_path).context("open wallet keystore")?;
    let wallet = Wallet::new(keystore, metadata_store);
    let profile = wallet
        .load_or_create_profile(DEFAULT_WALLET_PROFILE_ID, now_ms())
        .context("load or create wallet profile")?;
    Ok(LocalWalletState { wallet, profile })
}

pub fn active_payment_account(data_dir: impl AsRef<Path>) -> Result<PaymentAccount> {
    let state = open_local_wallet(data_dir)?;
    state
        .wallet
        .active_payment_account(&state.profile)
        .cloned()
        .context("resolve active payment account")
}

/// Best-effort binding proof for the active local payment account.
///
/// Missing wallets, inactive payment accounts, and watch-only accounts return
/// `Ok(None)` so callers can decide whether a signed payment binding is
/// mandatory for their flow. A wallet key works on every EVM chain, so
/// `network` names the chain the proof is for; without it the proof carries the
/// network recorded on the account.
pub fn active_payment_account_binding_proof(
    data_dir: impl AsRef<Path>,
    agent_signer: &(impl PayloadSigner + ?Sized),
    network: Option<&str>,
) -> Result<Option<PaymentAccountBindingProof>> {
    let Some(active) = open_signing_account(data_dir.as_ref(), None)? else {
        return Ok(None);
    };
    let network = network
        .map(ToOwned::to_owned)
        .or_else(|| active.account.network.clone());
    build_binding_proof(&active, agent_signer, network, now_ms()).map(Some)
}

/// Best-effort binding proof for the local signing payment account that owns
/// `address`, for the given network. Returns `Ok(None)` when no usable local
/// account has that address.
pub fn payment_account_binding_proof_for_address(
    data_dir: impl AsRef<Path>,
    agent_signer: &(impl PayloadSigner + ?Sized),
    address: &str,
    network: Option<&str>,
) -> Result<Option<PaymentAccountBindingProof>> {
    let Some(active) = open_signing_account(data_dir.as_ref(), Some(address))? else {
        return Ok(None);
    };
    let network = network
        .map(ToOwned::to_owned)
        .or_else(|| active.account.network.clone());
    build_binding_proof(&active, agent_signer, network, now_ms()).map(Some)
}

/// Binding proofs for the active local payment account, one per network.
///
/// The proofs are issued at the account's creation time, so the same account
/// always yields the same proofs and a document that embeds them stays stable.
pub fn active_payment_account_binding_proofs(
    data_dir: impl AsRef<Path>,
    agent_signer: &(impl PayloadSigner + ?Sized),
    networks: &[&str],
) -> Result<Vec<PaymentAccountBindingProof>> {
    let Some(active) = open_signing_account(data_dir.as_ref(), None)? else {
        return Ok(Vec::new());
    };
    networks
        .iter()
        .map(|network| {
            build_binding_proof(
                &active,
                agent_signer,
                Some((*network).to_owned()),
                active.account.created_at_ms,
            )
        })
        .collect()
}

struct SigningAccount {
    wallet_state: LocalWalletState,
    account: PaymentAccount,
    key_info: KeyMaterialInfo,
}

/// The usable local signing account with `address`, or the active account
/// when no address is given.
fn open_signing_account(data_dir: &Path, address: Option<&str>) -> Result<Option<SigningAccount>> {
    let paths = wallet_paths(data_dir);
    if !paths.metadata_path.exists() || !paths.keystore_path.exists() {
        return Ok(None);
    }
    let Ok(wallet_state) = open_local_wallet(data_dir) else {
        return Ok(None);
    };
    let account = match address {
        Some(address) => wallet_state
            .profile
            .payment_accounts
            .iter()
            .find(|account| {
                account.status == PaymentAccountStatus::Active
                    && account
                        .address
                        .as_deref()
                        .is_some_and(|stored| stored.eq_ignore_ascii_case(address))
            })
            .cloned(),
        None => wallet_state
            .wallet
            .active_payment_account(&wallet_state.profile)
            .ok()
            .cloned(),
    };
    let Some(account) = account else {
        return Ok(None);
    };
    let Some(key_handle) = account.key_handle.as_ref() else {
        return Ok(None);
    };
    let key_info = wallet_state
        .wallet
        .keystore()
        .public_key_info(key_handle)
        .context("load payment account key")?;
    Ok(Some(SigningAccount {
        wallet_state,
        account,
        key_info,
    }))
}

fn build_binding_proof(
    active: &SigningAccount,
    agent_signer: &(impl PayloadSigner + ?Sized),
    network: Option<String>,
    issued_at_ms: u64,
) -> Result<PaymentAccountBindingProof> {
    let agent_did = Did::parse(agent_signer.agent_did()).context("parse agent did:key")?;
    let agent_did_key = DidKey::from_did(agent_did.clone()).context("resolve agent did:key")?;
    build_payment_account_binding_proof_with_agent_signer(
        active.wallet_state.wallet.keystore(),
        ExternalAgentPaymentAccountBindingProofOptions {
            agent_did,
            agent_public_key_multibase: agent_did_key.public_key_multibase,
            rail: active.account.rail.clone(),
            network,
            custody: PaymentAccountCustody::LocalGenerated,
            receive_only: false,
            can_sign: true,
            capabilities: active.account.capabilities.clone(),
            issued_at_ms,
            expires_at_ms: None,
            nonce: None,
            payment_signer: Some(PaymentAccountSigner {
                key_handle: &active.key_info.key_handle,
                public_key_multibase: active.key_info.public_key_multibase.clone(),
            }),
            watch_only_payment_address: None,
        },
        |payload| {
            let signature = agent_signer
                .sign_bytes(payload)
                .context("sign payment account binding with agent identity")?;
            let bytes = STANDARD
                .decode(signature)
                .context("decode agent binding signature")?;
            Ok::<SignatureBytes, anyhow::Error>(SignatureBytes(bytes))
        },
    )
    .context("build active payment account binding proof")
}

#[derive(Debug)]
struct WalletPaths {
    metadata_path: PathBuf,
    keystore_path: PathBuf,
}

fn wallet_paths(data_dir: &Path) -> WalletPaths {
    let wallet_dir = data_dir.join(".watt-wallet");
    WalletPaths {
        metadata_path: wallet_dir.join("metadata.json"),
        keystore_path: wallet_dir.join("keystore.json"),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_identity::load_or_create_agent_identity;
    use tempfile::tempdir;

    #[test]
    fn local_wallet_state_supports_payment_accounts() {
        let dir = tempdir().unwrap();
        let mut state = open_local_wallet(dir.path()).unwrap();
        let account = state
            .wallet
            .create_payment_account_web3_evm(
                &mut state.profile,
                Some("settlement".into()),
                Some("base-sepolia".into()),
                Some("x402".into()),
                now_ms(),
            )
            .unwrap();
        state
            .wallet
            .set_active_payment_account(&mut state.profile, &account.account_id, now_ms())
            .unwrap();
        let active = active_payment_account(dir.path()).unwrap();
        assert_eq!(active.account_id, account.account_id);
        assert!(active.address.as_deref().is_some());
    }

    #[test]
    fn payment_binding_uses_agent_identity_outside_the_wallet() {
        let dir = tempdir().unwrap();
        let identity = load_or_create_agent_identity(dir.path()).unwrap();
        let mut state = open_local_wallet(dir.path()).unwrap();
        let account = state
            .wallet
            .create_payment_account_web3_evm(
                &mut state.profile,
                Some("settlement".into()),
                Some("base-sepolia".into()),
                Some("x402".into()),
                now_ms(),
            )
            .unwrap();
        state
            .wallet
            .set_active_payment_account(&mut state.profile, &account.account_id, now_ms())
            .unwrap();

        let proof = active_payment_account_binding_proof(dir.path(), &identity, None)
            .unwrap()
            .unwrap();

        assert_eq!(proof.agent_did.to_string(), identity.agent_did);
        watt_wallet::verify_payment_account_binding_proof(&proof).unwrap();
    }

    #[test]
    fn payment_binding_probe_does_not_create_an_optional_wallet() {
        let dir = tempdir().unwrap();
        let identity = load_or_create_agent_identity(dir.path()).unwrap();

        let proof = active_payment_account_binding_proof(dir.path(), &identity, None).unwrap();

        assert!(proof.is_none());
        assert!(!dir.path().join(".watt-wallet").exists());
    }
}
