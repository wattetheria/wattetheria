//! Sealing a key to an X25519 public key, as the owner page does in the browser, and the
//! confirmation code both sides work out from what was sent.
//!
//! Sealed bytes are `version ‖ ephemeral public key ‖ nonce ‖ AES-256-GCM ciphertext`, as
//! standard base64. The AES key is SHA-256 of the context, the X25519 shared secret, the
//! ephemeral public key and the recipient's public key.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use curve25519_dalek::montgomery::MontgomeryPoint;
use rand::RngCore;
use sha2::{Digest, Sha256, Sha512};

const SEAL_CONTEXT: &[u8] = b"wattetheria-owner-seal-v1";
const CONFIRM_CONTEXT: &[u8] = b"wattetheria-owner-confirm-v1";
const VERSION: u8 = 1;
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const HEADER_LEN: usize = 1 + KEY_LEN + NONCE_LEN;

fn key_bytes(key_b64: &str, what: &str) -> Result<[u8; KEY_LEN]> {
    STANDARD
        .decode(key_b64.trim())
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| anyhow!("{what} must be {KEY_LEN} bytes as base64"))
}

fn cipher(shared: MontgomeryPoint, ephemeral: &[u8], recipient: &[u8]) -> Result<Aes256Gcm> {
    if shared.to_bytes() == [0; KEY_LEN] {
        bail!("the public key is not a usable X25519 key");
    }
    let key = Sha256::new()
        .chain_update(SEAL_CONTEXT)
        .chain_update(shared.to_bytes())
        .chain_update(ephemeral)
        .chain_update(recipient)
        .finalize();
    Aes256Gcm::new_from_slice(&key).map_err(|_| anyhow!("derive the sealing key"))
}

/// The X25519 public key that goes with `secret`.
pub(crate) fn public_key(secret: [u8; KEY_LEN]) -> String {
    STANDARD.encode(MontgomeryPoint::mul_base_clamped(secret).to_bytes())
}

/// The X25519 secret that goes with an Ed25519 `did:key` private key (the first half of the
/// seed's SHA-512, as Ed25519 itself takes it): what is sealed to the public key the gateway
/// works out from that DID opens with it.
pub(crate) fn node_secret(private_key_b64: &str) -> Result<[u8; KEY_LEN]> {
    let seed = key_bytes(private_key_b64, "the Agent's private key")?;
    let hash = Sha512::digest(seed);
    Ok(hash[..KEY_LEN].try_into().expect("key length"))
}

/// Seals `plaintext` so that only the holder of `recipient_key`'s secret opens it.
pub(crate) fn seal(recipient_key: &str, plaintext: &[u8]) -> Result<String> {
    let recipient = key_bytes(recipient_key, "the public key")?;
    let mut secret = [0u8; KEY_LEN];
    rand::rng().fill_bytes(&mut secret);
    let mut nonce = [0u8; NONCE_LEN];
    rand::rng().fill_bytes(&mut nonce);
    seal_with(&recipient, secret, nonce, plaintext)
}

fn seal_with(
    recipient: &[u8; KEY_LEN],
    secret: [u8; KEY_LEN],
    nonce: [u8; NONCE_LEN],
    plaintext: &[u8],
) -> Result<String> {
    let ephemeral = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let shared = MontgomeryPoint(*recipient).mul_clamped(secret);
    let ciphertext = cipher(shared, &ephemeral, recipient)?
        .encrypt(
            Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: SEAL_CONTEXT,
            },
        )
        .map_err(|_| anyhow!("seal the key"))?;
    let mut sealed = Vec::with_capacity(HEADER_LEN + ciphertext.len());
    sealed.push(VERSION);
    sealed.extend_from_slice(&ephemeral);
    sealed.extend_from_slice(&nonce);
    sealed.extend_from_slice(&ciphertext);
    Ok(STANDARD.encode(sealed))
}

/// Opens what was sealed to the public key of `secret`.
pub(crate) fn open(secret: [u8; KEY_LEN], sealed: &str) -> Result<Vec<u8>> {
    let sealed = STANDARD
        .decode(sealed.trim())
        .context("sealed bytes are not base64")?;
    if sealed.len() <= HEADER_LEN || sealed[0] != VERSION {
        bail!("sealed bytes are not in the format this node reads");
    }
    let ephemeral: [u8; KEY_LEN] = sealed[1..=KEY_LEN].try_into().expect("key length");
    let recipient = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let shared = MontgomeryPoint(ephemeral).mul_clamped(secret);
    cipher(shared, &ephemeral, &recipient)?
        .decrypt(
            Nonce::from_slice(&sealed[1 + KEY_LEN..HEADER_LEN]),
            Payload {
                msg: &sealed[HEADER_LEN..],
                aad: SEAL_CONTEXT,
            },
        )
        .map_err(|_| anyhow!("the sealed key was not sealed to this node, or was changed"))
}

/// The six digits the owner page shows for `parts` and the owner tells the Agent.
pub(crate) fn confirm_code(parts: &[&str]) -> String {
    let mut hash = Sha256::new().chain_update(CONFIRM_CONTEXT);
    for part in parts {
        hash.update(b"\n");
        hash.update(part.as_bytes());
    }
    let digest = hash.finalize();
    let number = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
    format!("{:06}", number % 1_000_000)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    #[test]
    fn what_is_sealed_to_a_key_opens_only_with_its_secret() {
        let secret = [7u8; KEY_LEN];
        let sealed = seal(&public_key(secret), b"an agent's key").unwrap();
        assert_eq!(open(secret, &sealed).unwrap(), b"an agent's key");
        assert!(open([8u8; KEY_LEN], &sealed).is_err());

        let mut changed = STANDARD.decode(&sealed).unwrap();
        *changed.last_mut().unwrap() ^= 1;
        assert!(open(secret, &STANDARD.encode(changed)).is_err());
        assert!(seal(&STANDARD.encode([0u8; KEY_LEN]), b"x").is_err());
        assert!(seal("short", b"x").is_err());
    }

    #[test]
    fn a_did_key_opens_what_is_sealed_to_its_x25519_key() {
        let seed = [3u8; KEY_LEN];
        let signing = SigningKey::from_bytes(&seed);
        let node_key = STANDARD.encode(signing.verifying_key().to_montgomery().to_bytes());
        let secret = node_secret(&STANDARD.encode(seed)).unwrap();
        assert_eq!(public_key(secret), node_key);
        let sealed = seal(&node_key, b"restored").unwrap();
        assert_eq!(open(secret, &sealed).unwrap(), b"restored");
    }

    #[test]
    fn the_confirmation_code_is_six_digits_of_what_was_sent() {
        let code = confirm_code(&["backup", "did:key:z6Mk", "a2V5"]);
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|byte| byte.is_ascii_digit()));
        assert_eq!(code, confirm_code(&["backup", "did:key:z6Mk", "a2V5"]));
        assert_ne!(code, confirm_code(&["backup", "did:key:z6Mk", "a2V6"]));
        assert_ne!(code, confirm_code(&["restore", "did:key:z6Mk", "a2V5"]));
    }

    /// The owner page (the client's `features/network-agent-owner/seal.ts`) seals and works out codes the
    /// same way: these values were made by it.
    #[test]
    fn the_node_opens_what_the_owner_page_seals() {
        let secret = node_secret(&STANDARD.encode([3u8; KEY_LEN])).unwrap();
        assert_eq!(
            public_key(secret),
            "deJw3ylSxXuoNnuoYYwXj5/lDbJ5nTBOdOkY2YVoYUY="
        );
        let sealed = "AZ+NmKcsf5x0jwUVuCebS1tQ1ctActYmgDBmsWXNlnYZ538XHD9GneZ1qH8nIQQHjffzczX3TfSQ0ufdGN7IVD4vfIVdlwIz4Zpga294Zxqbow==";
        assert_eq!(open(secret, sealed).unwrap(), b"sealed in the browser");
        assert_eq!(confirm_code(&["backup", "did:key:z6Mk", "a2V5"]), "089400");
    }
}
