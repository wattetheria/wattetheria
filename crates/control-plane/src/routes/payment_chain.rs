use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use k256::ecdsa::SigningKey;
use reqwest::Client;
use serde_json::{Value, json};
use sha3::{Digest, Keccak256};
use std::path::Path;
use std::time::Duration;
use watt_wallet::{KeyStore, PaymentAccountKind, PaymentAccountStatus};
use wattetheria_kernel::payments::{
    PaymentTransaction, SettlementLayer, validate_x402_settlement_receipt,
};
use wattetheria_kernel::wallet_identity::open_local_wallet;

const ERC20_TRANSFER_SELECTOR: [u8; 4] = [0xa9, 0x05, 0x9c, 0xbb];
const ERC20_BALANCE_OF_SELECTOR: [u8; 4] = [0x70, 0xa0, 0x82, 0x31];
const BASE_SEPOLIA_USDC: &str = "0x036CbD53842c5426634e7929541eC2318f3dCF7e";
const ERC20_TRANSFER_TOPIC: &str =
    "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";
const EIP712_DOMAIN_TYPE: &str =
    "EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)";
const TRANSFER_WITH_AUTHORIZATION_TYPE: &str = "TransferWithAuthorization(address from,address to,uint256 value,uint256 validAfter,uint256 validBefore,bytes32 nonce)";
const AUTHORIZATION_STATE_SIGNATURE: &str = "authorizationState(address,bytes32)";
/// How long a signed transfer authorization stays usable. The gateway relay takes at most an
/// hour.
const AUTHORIZATION_VALIDITY_SECS: u64 = 600;
const RPC_TIMEOUT: Duration = Duration::from_secs(15);
const RECEIPT_WAIT_ATTEMPTS: u32 = 20;
const RECEIPT_WAIT_INTERVAL: Duration = Duration::from_secs(1);
const RPC_URL_ENV_PREFIX: &str = "WATTETHERIA_EVM_RPC_URL_";
/// Tests never reach a public RPC: every chain resolves to this dead local
/// address unless the running test sets its own mock with `set_test_rpc_url`.
#[cfg(test)]
const TEST_UNSET_RPC_URL: &str = "http://127.0.0.1:9";
#[cfg(test)]
thread_local! {
    static TEST_RPC_URL: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Serializes every chain submission of this node: two transfers signed at the
/// same time would otherwise pick the same account nonce.
static CHAIN_SUBMIT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The EIP-712 domain a token signs `transferWithAuthorization` (EIP-3009) under.
pub(crate) struct Eip3009Domain {
    name: &'static str,
    version: &'static str,
}

const USD_COIN: Option<Eip3009Domain> = Some(Eip3009Domain {
    name: "USD Coin",
    version: "2",
});
const USDT0: Option<Eip3009Domain> = Some(Eip3009Domain {
    name: "USD\u{20ae}0",
    version: "1",
});

pub(crate) struct ChainToken {
    pub(crate) symbol: &'static str,
    pub(crate) address: &'static str,
    pub(crate) decimals: u32,
    /// Set when the wallet can pay this token with a signed authorization that a gateway
    /// relay sends, so the wallet needs no gas coin. `None`: the wallet sends the transfer
    /// itself and pays the gas.
    eip3009: Option<Eip3009Domain>,
}

pub(crate) struct SupportedChain {
    pub(crate) network: &'static str,
    pub(crate) chain_id: u64,
    pub(crate) caip2: &'static str,
    pub(crate) native_symbol: &'static str,
    aliases: &'static [&'static str],
    #[cfg_attr(test, allow(dead_code, reason = "tests never reach a public RPC"))]
    default_rpc_url: &'static str,
    pub(crate) tokens: &'static [ChainToken],
}

/// The chains and tokens a node wallet can hold and pay with. A wallet address
/// is the same on every chain listed here.
pub(crate) const SUPPORTED_CHAINS: &[SupportedChain] = &[
    SupportedChain {
        network: "base",
        chain_id: 8453,
        caip2: "eip155:8453",
        native_symbol: "ETH",
        aliases: &["base-mainnet"],
        default_rpc_url: "https://mainnet.base.org",
        tokens: &[
            ChainToken {
                symbol: "USDC",
                address: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
                decimals: 6,
                eip3009: USD_COIN,
            },
            // Bridged Tether USD, not issued natively on Base.
            ChainToken {
                symbol: "USDT",
                address: "0xfde4C96c8593536E31F229EA8f37b2ADa2699bb2",
                decimals: 6,
                eip3009: None,
            },
        ],
    },
    SupportedChain {
        network: "polygon",
        chain_id: 137,
        caip2: "eip155:137",
        native_symbol: "POL",
        aliases: &["polygon-mainnet"],
        default_rpc_url: "https://polygon-bor-rpc.publicnode.com",
        tokens: &[
            ChainToken {
                symbol: "USDC",
                address: "0x3c499c542cEF5E3811e1192ce70d8cC03d5c3359",
                decimals: 6,
                eip3009: USD_COIN,
            },
            ChainToken {
                symbol: "USDT",
                address: "0xc2132D05D31c914a87C6611C10748AEb04B58e8F",
                decimals: 6,
                eip3009: None,
            },
        ],
    },
    SupportedChain {
        network: "arbitrum",
        chain_id: 42161,
        caip2: "eip155:42161",
        native_symbol: "ETH",
        aliases: &["arbitrum-one"],
        default_rpc_url: "https://arb1.arbitrum.io/rpc",
        tokens: &[
            ChainToken {
                symbol: "USDC",
                address: "0xaf88d065e77c8cC2239327C5EDb3A432268e5831",
                decimals: 6,
                eip3009: USD_COIN,
            },
            ChainToken {
                symbol: "USDT",
                address: "0xFd086bC7CD5C481DCC9C85ebE478A1C0b69FCbb9",
                decimals: 6,
                eip3009: USDT0,
            },
        ],
    },
    SupportedChain {
        network: "base-sepolia",
        chain_id: 84532,
        caip2: "eip155:84532",
        native_symbol: "ETH",
        aliases: &[],
        default_rpc_url: "https://sepolia.base.org",
        tokens: &[ChainToken {
            symbol: "USDC",
            address: BASE_SEPOLIA_USDC,
            decimals: 6,
            eip3009: None,
        }],
    },
];

/// Finds a supported chain by its name, an alias, CAIP-2 id or chain id
/// (decimal or `0x` hex).
pub(crate) fn supported_chain(network: &str) -> Option<&'static SupportedChain> {
    let normalized = network.trim().to_ascii_lowercase().replace('_', "-");
    let chain_id = normalized.strip_prefix("0x").map_or_else(
        || normalized.parse().ok(),
        |hex| u64::from_str_radix(hex, 16).ok(),
    );
    SUPPORTED_CHAINS.iter().find(|chain| {
        normalized == chain.network
            || normalized == chain.caip2
            || chain.aliases.contains(&normalized.as_str())
            || chain_id == Some(chain.chain_id)
    })
}

struct ChainConfig {
    chain_id: u64,
    network: &'static str,
    native_symbol: &'static str,
    rpc_url: String,
    asset: String,
    eip3009: Option<&'static Eip3009Domain>,
}

/// An EIP-3009 transfer authorization: the payer's signed permission to move `value` of a
/// token from `from` to `to`, once, before `valid_before`.
struct TransferAuthorization {
    from: [u8; 20],
    to: [u8; 20],
    value: u128,
    valid_after: u64,
    valid_before: u64,
    nonce: [u8; 32],
}

/// A token amount an address must hold for a payment.
struct TokenHolding<'a> {
    network: &'a str,
    token: &'a str,
    currency: &'a str,
    owner: &'a str,
    amount: u128,
}

struct Erc20TransferRequest<'a> {
    rpc_url: &'a str,
    chain_id: u64,
    network: &'a str,
    native_symbol: &'a str,
    secret: [u8; 32],
    from: &'a str,
    token: &'a str,
    currency: &'a str,
    to: &'a str,
    amount: u128,
}

struct EvmReceiptExpectations<'a> {
    tx_hash: &'a str,
    token: &'a str,
    from: &'a str,
    to: &'a str,
    amount: u128,
}

#[cfg(test)]
pub(crate) struct TestRpcUrlGuard {
    previous: Option<String>,
}

#[cfg(test)]
impl Drop for TestRpcUrlGuard {
    fn drop(&mut self) {
        TEST_RPC_URL.with(|url| *url.borrow_mut() = self.previous.take());
    }
}

/// Points every chain at a mock RPC for the test running on this thread.
#[cfg(test)]
pub(crate) fn set_test_rpc_url(value: String) -> TestRpcUrlGuard {
    let previous = TEST_RPC_URL.with(|url| url.borrow_mut().replace(value));
    TestRpcUrlGuard { previous }
}

pub(crate) fn is_x402_chain_payment(payment: &PaymentTransaction) -> bool {
    payment.rail.eq_ignore_ascii_case("x402") && matches!(payment.layer, SettlementLayer::Web3)
}

pub(crate) async fn lock_chain_submissions() -> tokio::sync::MutexGuard<'static, ()> {
    CHAIN_SUBMIT_LOCK.lock().await
}

/// Signs the ERC20 transfer of an authorized x402 payment without sending it.
///
/// The returned receipt carries the transaction hash and the signed raw
/// transaction, so the caller can store it before the transfer is broadcast.
/// Sending the same raw transaction again can never pay twice.
pub(crate) async fn prepare_x402_erc20_payment(
    data_dir: &Path,
    payment: &PaymentTransaction,
) -> Result<Option<Value>> {
    if !is_x402_chain_payment(payment) {
        return Ok(None);
    }

    let config = resolve_chain_config(payment)?;
    let (sender_address, recipient_address, amount) = payment_transfer_parts(payment)?;

    let secret = export_payment_secret(data_dir, sender_address)?;
    prepare_erc20_transfer(Erc20TransferRequest {
        rpc_url: &config.rpc_url,
        chain_id: config.chain_id,
        network: config.network,
        native_symbol: config.native_symbol,
        secret,
        from: sender_address,
        token: &config.asset,
        currency: &payment.currency,
        to: recipient_address,
        amount,
    })
    .await
    .map(Some)
}

/// Sender address, recipient address and amount (token base units) of a payment to send.
fn payment_transfer_parts(payment: &PaymentTransaction) -> Result<(&str, &str, u128)> {
    let sender_address = required_payment_address(payment.sender_address.as_deref(), "sender")?;
    let recipient_address =
        required_payment_address(payment.recipient_address.as_deref(), "recipient")?;
    let amount = payment
        .amount
        .parse::<u128>()
        .context("parse payment amount as token base units")?;
    if amount == 0 {
        bail!("payment amount must be greater than zero");
    }
    Ok((sender_address, recipient_address, amount))
}

/// Sends a prepared transfer unless the chain already knows the transaction.
pub(crate) async fn broadcast_x402_erc20_payment(
    payment: &PaymentTransaction,
    receipt: &Value,
) -> Result<()> {
    let config = resolve_chain_config(payment)?;
    let tx_hash = required_receipt_string(receipt, &["transaction", "tx_hash", "txHash"])?;
    let raw_transaction = required_receipt_string(receipt, &["rawTransaction"])
        .context("read prepared x402 raw transaction")?;
    broadcast_raw_transaction(&config.rpc_url, tx_hash, raw_transaction).await
}

/// Waits for a broadcast transfer to be mined. `Ok(true)` means it succeeded
/// on chain, `Ok(false)` means it is still pending, and an error means the
/// chain rejected it.
pub(crate) async fn confirm_x402_erc20_payment(
    payment: &PaymentTransaction,
    receipt: &Value,
) -> Result<bool> {
    let config = resolve_chain_config(payment)?;
    let tx_hash = required_receipt_string(receipt, &["transaction", "tx_hash", "txHash"])?;
    wait_for_transaction(&config.rpc_url, tx_hash, RECEIPT_WAIT_ATTEMPTS).await
}

async fn broadcast_raw_transaction(
    rpc_url: &str,
    tx_hash: &str,
    raw_transaction: &str,
) -> Result<()> {
    let client = rpc_client()?;
    let known = rpc_value(
        &client,
        rpc_url,
        "eth_getTransactionByHash",
        json!([tx_hash]),
    )
    .await?;
    if known.is_null() {
        rpc_string(
            &client,
            rpc_url,
            "eth_sendRawTransaction",
            json!([raw_transaction]),
        )
        .await?;
    }
    Ok(())
}

async fn wait_for_transaction(rpc_url: &str, tx_hash: &str, attempts: u32) -> Result<bool> {
    let client = rpc_client()?;
    for attempt in 0..attempts {
        if attempt > 0 {
            tokio::time::sleep(RECEIPT_WAIT_INTERVAL).await;
        }
        let chain_receipt = rpc_value(
            &client,
            rpc_url,
            "eth_getTransactionReceipt",
            json!([tx_hash]),
        )
        .await?;
        if chain_receipt.is_null() {
            continue;
        }
        if chain_receipt.get("status").and_then(Value::as_str) != Some("0x1") {
            bail!("x402 transaction {tx_hash} was mined but did not succeed on chain");
        }
        return Ok(true);
    }
    Ok(false)
}

pub(crate) async fn verify_x402_erc20_settlement_receipt(
    payment: &PaymentTransaction,
    receipt: &Value,
) -> Result<()> {
    if !is_x402_chain_payment(payment) {
        return Ok(());
    }

    validate_x402_settlement_receipt(payment, receipt)?;
    let config = resolve_chain_config(payment)?;
    let tx_hash = required_receipt_string(receipt, &["transaction", "tx_hash", "txHash"])
        .context("read x402 settlement transaction hash")?;
    if !is_evm_transaction_hash(tx_hash) {
        bail!("x402 settlement transaction must be an EVM transaction hash");
    }
    let sender_address = required_payment_address(payment.sender_address.as_deref(), "sender")?;
    let recipient_address =
        required_payment_address(payment.recipient_address.as_deref(), "recipient")?;
    let amount = payment
        .amount
        .parse::<u128>()
        .context("parse payment amount as token base units")?;
    verify_erc20_transfer_receipt(
        &config,
        EvmReceiptExpectations {
            tx_hash,
            token: &config.asset,
            from: sender_address,
            to: recipient_address,
            amount,
        },
    )
    .await
}

/// The network (CAIP-2) and token contract of a payment whose token moves by a signed
/// authorization. `None`: the token has no `transferWithAuthorization`.
pub(crate) fn relayable_asset(payment: &PaymentTransaction) -> Option<(&'static str, String)> {
    if !is_x402_chain_payment(payment) {
        return None;
    }
    let config = resolve_chain_config(payment).ok()?;
    config.eip3009.map(|_| (config.network, config.asset))
}

/// Whether a stored receipt holds a transfer authorization for a relay, not a transaction the
/// wallet signed to send itself.
pub(crate) fn is_relay_receipt(receipt: &Value) -> bool {
    receipt.get("authorization").is_some()
}

/// Signs the transfer authorization (EIP-3009) of an authorized x402 payment without
/// sending it anywhere.
///
/// The authorization lets a relay move exactly this amount from the wallet to the payee,
/// once, for the next few minutes. The wallet sends no transaction, so it needs no gas coin.
pub(crate) async fn prepare_x402_transfer_authorization(
    data_dir: &Path,
    payment: &PaymentTransaction,
) -> Result<Value> {
    let config = resolve_chain_config(payment)?;
    let domain = config.eip3009.ok_or_else(|| {
        anyhow::anyhow!(
            "{} on {} cannot be paid by a signed authorization",
            payment.currency,
            config.network
        )
    })?;
    let (sender_address, recipient_address, amount) = payment_transfer_parts(payment)?;
    let client = rpc_client()?;
    ensure_chain_and_token_balance(
        &client,
        &config.rpc_url,
        config.chain_id,
        TokenHolding {
            network: config.network,
            token: &config.asset,
            currency: &payment.currency,
            owner: sender_address,
            amount,
        },
    )
    .await?;
    let authorization = TransferAuthorization {
        from: decode_evm_address(sender_address)?,
        to: decode_evm_address(recipient_address)?,
        value: amount,
        valid_after: 0,
        valid_before: latest_block_timestamp(&client, &config.rpc_url)
            .await?
            .saturating_add(AUTHORIZATION_VALIDITY_SECS),
        nonce: rand::random(),
    };
    let secret = export_payment_secret(data_dir, sender_address)?;
    let signature = sign_transfer_authorization(
        domain,
        config.chain_id,
        decode_evm_address(&config.asset)?,
        &authorization,
        secret,
    )?;
    Ok(json!({
        "rail": "x402",
        "relay": "gateway",
        "payer": sender_address,
        "network": config.network,
        "amount": amount.to_string(),
        "payTo": recipient_address,
        "asset": config.asset,
        "authorization": {
            "from": sender_address,
            "to": recipient_address,
            "value": amount.to_string(),
            "validAfter": authorization.valid_after.to_string(),
            "validBefore": authorization.valid_before.to_string(),
            "nonce": format!("0x{}", hex::encode(authorization.nonce)),
        },
        "signature": signature,
    }))
}

/// A token this node pays by signed authorizations, with what it signs them under. It comes
/// from this node's own chain table: what somebody else says of a token is never signed.
pub(crate) struct AuthorizedToken {
    chain: &'static SupportedChain,
    token: &'static ChainToken,
    domain: &'static Eip3009Domain,
}

impl AuthorizedToken {
    pub(crate) fn find(network: &str, symbol: &str) -> Option<Self> {
        let chain = supported_chain(network)?;
        let token = chain.tokens.iter().find(|token| token.symbol == symbol)?;
        Some(Self {
            chain,
            token,
            domain: token.eip3009.as_ref()?,
        })
    }

    /// Whether `chain_id` and `asset` name this very token.
    pub(crate) fn is(&self, chain_id: Option<u64>, asset: Option<&str>) -> bool {
        chain_id == Some(self.chain.chain_id)
            && asset.is_some_and(|asset| asset.eq_ignore_ascii_case(self.token.address))
    }

    pub(crate) const fn caip2(&self) -> &'static str {
        self.chain.caip2
    }

    pub(crate) const fn address(&self) -> &'static str {
        self.token.address
    }

    /// An amount in base units as the decimal number people read.
    pub(crate) fn decimal(&self, amount: u128) -> String {
        format_units(amount, self.token.decimals)
    }

    /// The base units of a decimal amount such as `12.5`; `None` when it is no such number or
    /// is finer than the token.
    pub(crate) fn units(&self, amount: &str) -> Option<u128> {
        let (whole, part) = amount.split_once('.').unwrap_or((amount, ""));
        let decimals = self.token.decimals as usize;
        let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
        if whole.is_empty() || part.len() > decimals || !digits(whole) || !digits(part) {
            return None;
        }
        format!("{whole}{part:0<decimals$}").parse().ok()
    }

    /// What the wallet `owner` holds of it, in base units.
    pub(crate) async fn balance_of(&self, owner: &str) -> Result<u128> {
        let rpc_url = chain_rpc_url(self.chain);
        erc20_balance_of(&rpc_client()?, &rpc_url, self.token.address, owner).await
    }
}

/// One transfer to sign, under a nonce the payee's side chose.
pub(crate) struct NamedTransfer {
    pub(crate) to: String,
    pub(crate) value: u128,
    pub(crate) nonce: String,
}

/// Signs each of `transfers` from the wallet `payer`, all valid for the next few minutes, and
/// sends nothing. With `check_balance`, refuses when the wallet does not hold their sum.
pub(crate) async fn sign_transfers(
    data_dir: &Path,
    token: &AuthorizedToken,
    payer: &str,
    transfers: &[NamedTransfer],
    check_balance: bool,
) -> Result<Vec<Value>> {
    let client = rpc_client()?;
    let rpc_url = chain_rpc_url(token.chain);
    if check_balance {
        ensure_chain_and_token_balance(
            &client,
            &rpc_url,
            token.chain.chain_id,
            TokenHolding {
                network: token.chain.network,
                token: token.token.address,
                currency: token.token.symbol,
                owner: payer,
                amount: transfers.iter().map(|transfer| transfer.value).sum(),
            },
        )
        .await?;
    }
    let valid_before = latest_block_timestamp(&client, &rpc_url)
        .await?
        .saturating_add(AUTHORIZATION_VALIDITY_SECS);
    let secret = export_payment_secret(data_dir, payer)?;
    transfers
        .iter()
        .map(|transfer| {
            let nonce: [u8; 32] = hex::decode(transfer.nonce.trim_start_matches("0x"))
                .context("decode transfer nonce")?
                .try_into()
                .map_err(|_| anyhow::anyhow!("transfer nonce must be 32 bytes"))?;
            let authorization = TransferAuthorization {
                from: decode_evm_address(payer)?,
                to: decode_evm_address(&transfer.to)?,
                value: transfer.value,
                valid_after: 0,
                valid_before,
                nonce,
            };
            let signature = sign_transfer_authorization(
                token.domain,
                token.chain.chain_id,
                decode_evm_address(token.token.address)?,
                &authorization,
                secret,
            )?;
            Ok(json!({
                "from": payer,
                "to": transfer.to,
                "value": u64::try_from(transfer.value).context("transfer amount is too large")?,
                "valid_after": 0,
                "valid_before": valid_before,
                "nonce": transfer.nonce,
                "signature": signature,
            }))
        })
        .collect()
}

/// The x402 settle request that asks a relay to send the authorization stored in `receipt`.
pub(crate) fn relay_settle_request(payment: &PaymentTransaction, receipt: &Value) -> Result<Value> {
    let config = resolve_chain_config(payment)?;
    let domain = config
        .eip3009
        .ok_or_else(|| anyhow::anyhow!("payment asset has no transfer authorization"))?;
    let authorization = receipt
        .get("authorization")
        .filter(|authorization| authorization.is_object())
        .ok_or_else(|| anyhow::anyhow!("payment receipt holds no transfer authorization"))?;
    let requirements = json!({
        "scheme": "exact",
        "network": config.network,
        "amount": required_receipt_string(receipt, &["amount"])?,
        "payTo": required_receipt_string(receipt, &["payTo"])?,
        "maxTimeoutSeconds": AUTHORIZATION_VALIDITY_SECS,
        "asset": config.asset,
        "extra": {"name": domain.name, "version": domain.version},
    });
    Ok(json!({
        "x402Version": 2,
        "paymentPayload": {
            "x402Version": 2,
            "accepted": requirements,
            "payload": {
                "signature": required_receipt_string(receipt, &["signature"])?,
                "authorization": authorization,
            },
        },
        "paymentRequirements": requirements,
    }))
}

/// The receipt once a relay reports the transaction that used its authorization.
pub(crate) fn relayed_receipt(receipt: &Value, transaction: &str) -> Result<Value> {
    if !is_evm_transaction_hash(transaction) {
        bail!("the relay reported {transaction}, which is not a transaction hash");
    }
    let mut receipt = receipt.clone();
    receipt["success"] = json!(true);
    receipt["transaction"] = json!(transaction);
    Ok(receipt)
}

/// What the chain says about a stored transfer authorization.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AuthorizationFate {
    /// Still inside its validity window: the same authorization is sent again. If it was
    /// used meanwhile, the relay answers with that transaction.
    Open,
    /// A transaction used it: the payment is made.
    Used,
    /// Its window closed and no transaction used it. It can never move money, so a new one
    /// may be signed.
    Expired,
}

/// Reads from the chain what became of the authorization stored in `receipt`.
pub(crate) async fn x402_authorization_fate(
    payment: &PaymentTransaction,
    receipt: &Value,
) -> Result<AuthorizationFate> {
    let config = resolve_chain_config(payment)?;
    let authorization = &receipt["authorization"];
    let valid_before = required_receipt_string(authorization, &["validBefore"])?
        .parse::<u64>()
        .context("parse authorization validBefore")?;
    let from = decode_evm_address(required_receipt_string(authorization, &["from"])?)?;
    let nonce: [u8; 32] =
        hex::decode(required_receipt_string(authorization, &["nonce"])?.trim_start_matches("0x"))
            .context("decode authorization nonce")?
            .try_into()
            .map_err(|_| anyhow::anyhow!("authorization nonce must be 32 bytes"))?;
    let client = rpc_client()?;
    // The block time is read first. A block at or past `validBefore` means no later block
    // can use the authorization, so "unused" read after it is final.
    if latest_block_timestamp(&client, &config.rpc_url).await? < valid_before {
        return Ok(AuthorizationFate::Open);
    }
    let mut data = Vec::with_capacity(68);
    data.extend_from_slice(&keccak(AUTHORIZATION_STATE_SIGNATURE.as_bytes())[..4]);
    data.extend_from_slice(&address_word(&from));
    data.extend_from_slice(&nonce);
    let used = rpc_string(
        &client,
        &config.rpc_url,
        "eth_call",
        json!([{"to": config.asset, "data": format!("0x{}", hex::encode(data))}, "latest"]),
    )
    .await?;
    let used =
        hex::decode(used.trim_start_matches("0x")).context("decode authorizationState response")?;
    if used.is_empty() {
        bail!("authorizationState returned no data");
    }
    Ok(if used.iter().any(|byte| *byte != 0) {
        AuthorizationFate::Used
    } else {
        AuthorizationFate::Expired
    })
}

async fn latest_block_timestamp(client: &Client, rpc_url: &str) -> Result<u64> {
    let block = rpc_value(
        client,
        rpc_url,
        "eth_getBlockByNumber",
        json!(["latest", false]),
    )
    .await?;
    let timestamp = block
        .get("timestamp")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("latest block has no timestamp"))?;
    parse_hex_u64(timestamp).context("parse latest block timestamp")
}

/// The payer's EIP-712 signature over a transfer authorization: `r ‖ s ‖ v`, as `0x` hex.
fn sign_transfer_authorization(
    domain: &Eip3009Domain,
    chain_id: u64,
    token: [u8; 20],
    authorization: &TransferAuthorization,
    secret: [u8; 32],
) -> Result<String> {
    let signing_key =
        SigningKey::from_bytes((&secret).into()).context("load payment signing key")?;
    let public_key = signing_key.verifying_key().to_encoded_point(false);
    if keccak(&public_key.as_bytes()[1..])[12..] != authorization.from {
        bail!("the wallet key does not belong to the payment's sender address");
    }
    let digest = transfer_authorization_digest(domain, chain_id, token, authorization);
    let (signature, recovery_id) = signing_key
        .sign_prehash_recoverable(&digest)
        .context("sign transfer authorization")?;
    let mut bytes = signature.to_bytes().to_vec();
    bytes.push(27 + (recovery_id.to_byte() & 1));
    Ok(format!("0x{}", hex::encode(bytes)))
}

/// The EIP-712 hash a payer signs for a transfer authorization of `token` on `chain_id`.
fn transfer_authorization_digest(
    domain: &Eip3009Domain,
    chain_id: u64,
    token: [u8; 20],
    authorization: &TransferAuthorization,
) -> [u8; 32] {
    let mut domain_fields = Vec::with_capacity(160);
    domain_fields.extend_from_slice(&keccak(EIP712_DOMAIN_TYPE.as_bytes()));
    domain_fields.extend_from_slice(&keccak(domain.name.as_bytes()));
    domain_fields.extend_from_slice(&keccak(domain.version.as_bytes()));
    domain_fields.extend_from_slice(&u256_word(u128::from(chain_id)));
    domain_fields.extend_from_slice(&address_word(&token));

    let mut message_fields = Vec::with_capacity(224);
    message_fields.extend_from_slice(&keccak(TRANSFER_WITH_AUTHORIZATION_TYPE.as_bytes()));
    message_fields.extend_from_slice(&address_word(&authorization.from));
    message_fields.extend_from_slice(&address_word(&authorization.to));
    message_fields.extend_from_slice(&u256_word(authorization.value));
    message_fields.extend_from_slice(&u256_word(u128::from(authorization.valid_after)));
    message_fields.extend_from_slice(&u256_word(u128::from(authorization.valid_before)));
    message_fields.extend_from_slice(&authorization.nonce);

    let mut signed = Vec::with_capacity(66);
    signed.extend_from_slice(&[0x19, 0x01]);
    signed.extend_from_slice(&keccak(&domain_fields));
    signed.extend_from_slice(&keccak(&message_fields));
    keccak(&signed)
}

fn keccak(bytes: &[u8]) -> [u8; 32] {
    Keccak256::digest(bytes).into()
}

fn u256_word(value: u128) -> [u8; 32] {
    let mut word = [0_u8; 32];
    word[16..].copy_from_slice(&value.to_be_bytes());
    word
}

fn address_word(address: &[u8; 20]) -> [u8; 32] {
    let mut word = [0_u8; 32];
    word[12..].copy_from_slice(address);
    word
}

/// Native and token balances of one address on every supported chain. A chain
/// whose RPC cannot be reached reports an `error` instead of balances.
pub(crate) async fn wallet_chain_balances(address: &str) -> Vec<Value> {
    join_all(SUPPORTED_CHAINS.iter().map(|chain| async move {
        match chain_balances(chain, address).await {
            Ok(balances) => balances,
            Err(error) => json!({
                "network": chain.network,
                "error": format!("{error:#}"),
            }),
        }
    }))
    .await
}

pub(crate) fn supported_chains_json() -> Value {
    Value::Array(
        SUPPORTED_CHAINS
            .iter()
            .map(|chain| {
                json!({
                    "network": chain.network,
                    "chain_id": chain.chain_id,
                    "caip2": chain.caip2,
                    "native_symbol": chain.native_symbol,
                    "tokens": chain.tokens.iter().map(|token| json!({
                        "symbol": token.symbol,
                        "address": token.address,
                        "decimals": token.decimals,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect(),
    )
}

/// Decimals of a payment's token when the chain table knows it.
pub(crate) fn payment_token_decimals(payment: &PaymentTransaction) -> Option<u32> {
    let chain = supported_chain(payment.network.as_deref()?)?;
    let asset = metadata_asset(payment);
    chain
        .tokens
        .iter()
        .find(|token| match asset.as_deref() {
            Some(asset) => token.address.eq_ignore_ascii_case(asset),
            None => token.symbol.eq_ignore_ascii_case(payment.currency.trim()),
        })
        .map(|token| token.decimals)
}

pub(crate) fn format_units(amount: u128, decimals: u32) -> String {
    let scale = 10_u128.pow(decimals);
    let whole = amount / scale;
    let fraction = amount % scale;
    if fraction == 0 {
        return whole.to_string();
    }
    let fraction = format!("{fraction:0width$}", width = decimals as usize);
    format!("{whole}.{}", fraction.trim_end_matches('0'))
}

async fn chain_balances(chain: &SupportedChain, address: &str) -> Result<Value> {
    let client = rpc_client()?;
    let rpc_url = chain_rpc_url(chain);
    let native = rpc_hex_u128(
        &client,
        &rpc_url,
        "eth_getBalance",
        json!([address, "latest"]),
    )
    .await?;
    let mut tokens = Vec::with_capacity(chain.tokens.len());
    for token in chain.tokens {
        let balance = erc20_balance_of(&client, &rpc_url, token.address, address).await?;
        tokens.push(json!({
            "symbol": token.symbol,
            "address": token.address,
            "balance": format_units(balance, token.decimals),
            "balance_base_units": balance.to_string(),
        }));
    }
    Ok(json!({
        "network": chain.network,
        "chain_id": chain.chain_id,
        "native": {
            "symbol": chain.native_symbol,
            "balance": format_units(native, 18),
            "balance_base_units": native.to_string(),
        },
        "tokens": tokens,
    }))
}

async fn erc20_balance_of(
    client: &Client,
    rpc_url: &str,
    token: &str,
    owner: &str,
) -> Result<u128> {
    let mut data = Vec::with_capacity(36);
    data.extend_from_slice(&ERC20_BALANCE_OF_SELECTOR);
    data.extend_from_slice(&[0_u8; 12]);
    data.extend_from_slice(&decode_evm_address(owner)?);
    let value = rpc_string(
        client,
        rpc_url,
        "eth_call",
        json!([{"to": token, "data": format!("0x{}", hex::encode(data))}, "latest"]),
    )
    .await?;
    parse_hex_u128(&value).with_context(|| format!("parse balanceOf response of token {token}"))
}

fn rpc_client() -> Result<Client> {
    Client::builder()
        .timeout(RPC_TIMEOUT)
        .build()
        .context("build chain RPC client")
}

fn resolve_chain_config(payment: &PaymentTransaction) -> Result<ChainConfig> {
    let network = payment
        .network
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("x402 chain payment requires network"))?;
    let Some(chain) = supported_chain(network) else {
        bail!(
            "x402 chain payment does not support network {}",
            network.trim().to_ascii_lowercase()
        );
    };
    let asset = metadata_asset(payment).or_else(|| default_asset(chain, &payment.currency));
    let Some(asset) = asset else {
        bail!(
            "x402 chain payment has no ERC20 asset configured for {} on {}",
            payment.currency,
            chain.network
        );
    };
    required_payment_address(Some(&asset), "asset")?;
    let eip3009 = chain
        .tokens
        .iter()
        .find(|token| token.address.eq_ignore_ascii_case(&asset))
        .and_then(|token| token.eip3009.as_ref());
    Ok(ChainConfig {
        chain_id: chain.chain_id,
        network: chain.caip2,
        native_symbol: chain.native_symbol,
        rpc_url: chain_rpc_url(chain),
        asset,
        eip3009,
    })
}

/// RPC endpoint of a chain: `WATTETHERIA_EVM_RPC_URL_<NETWORK>` when set (for
/// example `WATTETHERIA_EVM_RPC_URL_BASE`), else the public default.
fn chain_rpc_url(chain: &SupportedChain) -> String {
    #[cfg(test)]
    {
        let _ = (chain, RPC_URL_ENV_PREFIX);
        TEST_RPC_URL
            .with(|url| url.borrow().clone())
            .unwrap_or_else(|| TEST_UNSET_RPC_URL.to_owned())
    }
    #[cfg(not(test))]
    {
        let env_key = format!(
            "{RPC_URL_ENV_PREFIX}{}",
            chain.network.to_ascii_uppercase().replace('-', "_")
        );
        std::env::var(env_key)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| chain.default_rpc_url.to_owned())
    }
}

fn metadata_asset(payment: &PaymentTransaction) -> Option<String> {
    payment
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("x402_accept"))
        .and_then(|accept| accept.get("asset"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn default_asset(chain: &SupportedChain, currency: &str) -> Option<String> {
    chain
        .tokens
        .iter()
        .find(|token| token.symbol.eq_ignore_ascii_case(currency.trim()))
        .map(|token| token.address.to_owned())
}

/// Signing key of the local wallet that owns `sender_address`. A wallet key
/// works on every supported chain, so the payment's network is not compared.
fn export_payment_secret(data_dir: &Path, sender_address: &str) -> Result<[u8; 32]> {
    let wallet_state = open_local_wallet(data_dir).context("open local wallet")?;
    let account = wallet_state
        .profile
        .payment_accounts
        .iter()
        .find(|account| {
            account.kind == PaymentAccountKind::Web3Evm
                && account.status == PaymentAccountStatus::Active
                && account.key_handle.is_some()
                && account
                    .address
                    .as_deref()
                    .is_some_and(|address| address.eq_ignore_ascii_case(sender_address))
        })
        .ok_or_else(|| anyhow::anyhow!("local signing payment account not found for sender"))?;
    let key_handle = account
        .key_handle
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("payment account is watch-only"))?;
    wallet_state
        .wallet
        .keystore()
        .export_secp256k1_secret(key_handle)
        .context("export payment account secret")
}

/// Fails unless the RPC serves the payment's chain and the owner holds the amount.
async fn ensure_chain_and_token_balance(
    client: &Client,
    rpc_url: &str,
    chain_id: u64,
    holding: TokenHolding<'_>,
) -> Result<()> {
    let rpc_chain_id = rpc_hex_u64(client, rpc_url, "eth_chainId", json!([])).await?;
    if rpc_chain_id != chain_id {
        bail!("RPC chain id {rpc_chain_id} does not match payment network chain id {chain_id}");
    }
    let token_balance = erc20_balance_of(client, rpc_url, holding.token, holding.owner).await?;
    if token_balance < holding.amount {
        bail!(
            "insufficient {} balance on {}: wallet {} holds {token_balance} base units, payment needs {}",
            holding.currency,
            holding.network,
            holding.owner,
            holding.amount
        );
    }
    Ok(())
}

async fn prepare_erc20_transfer(request: Erc20TransferRequest<'_>) -> Result<Value> {
    let client = rpc_client()?;
    ensure_chain_and_token_balance(
        &client,
        request.rpc_url,
        request.chain_id,
        TokenHolding {
            network: request.network,
            token: request.token,
            currency: request.currency,
            owner: request.from,
            amount: request.amount,
        },
    )
    .await?;
    let nonce = rpc_hex_u64(
        &client,
        request.rpc_url,
        "eth_getTransactionCount",
        json!([request.from, "pending"]),
    )
    .await?;
    let gas_price = rpc_hex_u128(&client, request.rpc_url, "eth_gasPrice", json!([])).await?;
    let data = erc20_transfer_calldata(request.to, request.amount)?;
    let gas_limit = rpc_hex_u64(
        &client,
        request.rpc_url,
        "eth_estimateGas",
        json!([{
            "from": request.from,
            "to": request.token,
            "value": "0x0",
            "data": format!("0x{}", hex::encode(&data)),
        }]),
    )
    .await?
    .saturating_add(20_000);
    let native_balance = rpc_hex_u128(
        &client,
        request.rpc_url,
        "eth_getBalance",
        json!([request.from, "latest"]),
    )
    .await?;
    let gas_cost = gas_price.saturating_mul(u128::from(gas_limit));
    if native_balance < gas_cost {
        bail!(
            "insufficient {symbol} for gas on {}: wallet {} holds {} {symbol}, the transfer needs about {} {symbol}; send {symbol} to this wallet first",
            request.network,
            request.from,
            format_units(native_balance, 18),
            format_units(gas_cost, 18),
            symbol = request.native_symbol,
        );
    }
    let raw_transaction = sign_legacy_erc20_transaction(
        request.chain_id,
        nonce,
        gas_price,
        gas_limit,
        request.token,
        &data,
        request.secret,
    )?;
    let raw_bytes = hex::decode(&raw_transaction[2..]).context("decode signed transaction")?;
    let tx_hash = format!("0x{}", hex::encode(Keccak256::digest(&raw_bytes)));
    Ok(json!({
        "success": true,
        "payer": request.from,
        "transaction": tx_hash,
        "rawTransaction": raw_transaction,
        "network": request.network,
        "amount": request.amount.to_string(),
        "payTo": request.to,
        "asset": request.token,
        "rail": "x402",
    }))
}

async fn verify_erc20_transfer_receipt(
    config: &ChainConfig,
    expected: EvmReceiptExpectations<'_>,
) -> Result<()> {
    let client = rpc_client()?;
    let rpc_chain_id = rpc_hex_u64(&client, &config.rpc_url, "eth_chainId", json!([])).await?;
    if rpc_chain_id != config.chain_id {
        bail!(
            "RPC chain id {rpc_chain_id} does not match payment network chain id {}",
            config.chain_id
        );
    }
    let receipt = rpc_value(
        &client,
        &config.rpc_url,
        "eth_getTransactionReceipt",
        json!([expected.tx_hash]),
    )
    .await?;
    if receipt.is_null() {
        bail!("x402 settlement transaction was not found on chain");
    }
    if receipt.get("status").and_then(Value::as_str) != Some("0x1") {
        bail!("x402 settlement transaction did not succeed on chain");
    }
    if let Some(transaction_hash) = receipt.get("transactionHash").and_then(Value::as_str)
        && !transaction_hash.eq_ignore_ascii_case(expected.tx_hash)
    {
        bail!("x402 settlement receipt transactionHash does not match receipt transaction");
    }
    if let Some(token_address) = receipt.get("to").and_then(Value::as_str)
        && !token_address.eq_ignore_ascii_case(expected.token)
    {
        bail!("x402 settlement transaction target does not match payment asset");
    }
    if !receipt_has_matching_erc20_transfer(&receipt, &expected)? {
        bail!("x402 settlement receipt missing matching ERC20 Transfer event");
    }
    Ok(())
}

async fn rpc_hex_u64(client: &Client, rpc_url: &str, method: &str, params: Value) -> Result<u64> {
    let value = rpc_string(client, rpc_url, method, params).await?;
    parse_hex_u64(&value).with_context(|| format!("parse {method} response"))
}

async fn rpc_hex_u128(client: &Client, rpc_url: &str, method: &str, params: Value) -> Result<u128> {
    let value = rpc_string(client, rpc_url, method, params).await?;
    parse_hex_u128(&value).with_context(|| format!("parse {method} response"))
}

async fn rpc_value(client: &Client, rpc_url: &str, method: &str, params: Value) -> Result<Value> {
    let response = client
        .post(rpc_url)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        }))
        .send()
        .await
        .with_context(|| format!("send {method} RPC request"))?;
    let status = response.status();
    let payload: Value = response
        .json()
        .await
        .with_context(|| format!("decode {method} RPC response"))?;
    if !status.is_success() {
        bail!("{method} RPC request failed with HTTP {status}: {payload}");
    }
    if let Some(error) = payload.get("error") {
        bail!("{method} RPC returned error: {error}");
    }
    payload
        .get("result")
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("{method} RPC response missing result"))
}

async fn rpc_string(client: &Client, rpc_url: &str, method: &str, params: Value) -> Result<String> {
    rpc_value(client, rpc_url, method, params)
        .await?
        .as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| anyhow::anyhow!("{method} RPC response missing string result"))
}

fn sign_legacy_erc20_transaction(
    chain_id: u64,
    nonce: u64,
    gas_price: u128,
    gas_limit: u64,
    token: &str,
    data: &[u8],
    secret: [u8; 32],
) -> Result<String> {
    let to = decode_evm_address(token)?;
    let unsigned = rlp_list(&[
        rlp_u64(nonce),
        rlp_u128(gas_price),
        rlp_u64(gas_limit),
        rlp_bytes(&to),
        rlp_u64(0),
        rlp_bytes(data),
        rlp_u64(chain_id),
        rlp_bytes(&[]),
        rlp_bytes(&[]),
    ]);
    let digest = Keccak256::digest(&unsigned);
    let signing_key =
        SigningKey::from_bytes((&secret).into()).context("load payment signing key")?;
    let (signature, recovery_id) = signing_key
        .sign_prehash_recoverable(&digest)
        .context("sign ethereum transaction")?;
    let signature_bytes = signature.to_bytes();
    let recovery_byte = u64::from(recovery_id.to_byte() & 1);
    let v = chain_id
        .checked_mul(2)
        .and_then(|value| value.checked_add(35 + recovery_byte))
        .ok_or_else(|| anyhow::anyhow!("ethereum signature v overflow"))?;
    let signed = rlp_list(&[
        rlp_u64(nonce),
        rlp_u128(gas_price),
        rlp_u64(gas_limit),
        rlp_bytes(&to),
        rlp_u64(0),
        rlp_bytes(data),
        rlp_u64(v),
        rlp_uint_be(&signature_bytes[..32]),
        rlp_uint_be(&signature_bytes[32..]),
    ]);
    Ok(format!("0x{}", hex::encode(signed)))
}

fn erc20_transfer_calldata(to: &str, amount: u128) -> Result<Vec<u8>> {
    let address = decode_evm_address(to)?;
    let mut data = Vec::with_capacity(68);
    data.extend_from_slice(&ERC20_TRANSFER_SELECTOR);
    data.extend_from_slice(&[0_u8; 12]);
    data.extend_from_slice(&address);
    let mut amount_bytes = [0_u8; 32];
    amount_bytes[16..].copy_from_slice(&amount.to_be_bytes());
    data.extend_from_slice(&amount_bytes);
    Ok(data)
}

fn decode_evm_address(address: &str) -> Result<[u8; 20]> {
    let address = required_payment_address(Some(address), "address")?;
    let bytes = hex::decode(&address[2..]).context("decode EVM address")?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid EVM address length"))
}

fn receipt_has_matching_erc20_transfer(
    receipt: &Value,
    expected: &EvmReceiptExpectations<'_>,
) -> Result<bool> {
    let Some(logs) = receipt.get("logs").and_then(Value::as_array) else {
        return Ok(false);
    };
    let expected_from = decode_evm_address(expected.from)?;
    let expected_to = decode_evm_address(expected.to)?;
    for log in logs {
        if !log
            .get("address")
            .and_then(Value::as_str)
            .is_some_and(|address| address.eq_ignore_ascii_case(expected.token))
        {
            continue;
        }
        let Some(topics) = log.get("topics").and_then(Value::as_array) else {
            continue;
        };
        if topics.len() < 3
            || topics[0]
                .as_str()
                .is_none_or(|topic| !topic.eq_ignore_ascii_case(ERC20_TRANSFER_TOPIC))
        {
            continue;
        }
        if !indexed_address_topic_matches(&topics[1], &expected_from)
            || !indexed_address_topic_matches(&topics[2], &expected_to)
        {
            continue;
        }
        if let Some(amount) = log.get("data").and_then(Value::as_str)
            && parse_hex_u128(amount)? == expected.amount
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn indexed_address_topic_matches(topic: &Value, expected: &[u8; 20]) -> bool {
    let Some(topic) = topic.as_str() else {
        return false;
    };
    let topic = topic.trim_start_matches("0x");
    topic.len() == 64
        && topic[..24].chars().all(|value| value == '0')
        && hex::decode(&topic[24..])
            .ok()
            .is_some_and(|address| address.as_slice() == expected)
}

fn required_payment_address<'a>(address: Option<&'a str>, name: &str) -> Result<&'a str> {
    let address =
        address.ok_or_else(|| anyhow::anyhow!("x402 chain payment requires {name} address"))?;
    if !is_evm_address(address) {
        bail!("invalid {name} EVM address");
    }
    Ok(address)
}

fn is_evm_address(address: &str) -> bool {
    address.len() == 42
        && address.starts_with("0x")
        && address
            .chars()
            .skip(2)
            .all(|value| value.is_ascii_hexdigit())
}

fn parse_hex_u64(value: &str) -> Result<u64> {
    u64::from_str_radix(value.trim_start_matches("0x"), 16).context("parse hex u64")
}

fn parse_hex_u128(value: &str) -> Result<u128> {
    u128::from_str_radix(value.trim_start_matches("0x"), 16).context("parse hex u128")
}

fn required_receipt_string<'a>(receipt: &'a Value, keys: &[&str]) -> Result<&'a str> {
    keys.iter()
        .find_map(|key| receipt.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("x402 settlement receipt missing {}", keys[0]))
}

fn is_evm_transaction_hash(value: &str) -> bool {
    value.len() == 66
        && value.starts_with("0x")
        && value
            .chars()
            .skip(2)
            .all(|character| character.is_ascii_hexdigit())
}

fn rlp_u64(value: u64) -> Vec<u8> {
    rlp_u128(u128::from(value))
}

fn rlp_u128(value: u128) -> Vec<u8> {
    if value == 0 {
        return rlp_bytes(&[]);
    }
    let bytes = value.to_be_bytes();
    rlp_uint_be(&bytes)
}

fn rlp_uint_be(bytes: &[u8]) -> Vec<u8> {
    let first_non_zero = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len());
    if first_non_zero == bytes.len() {
        return rlp_bytes(&[]);
    }
    rlp_bytes(&bytes[first_non_zero..])
}

fn rlp_bytes(bytes: &[u8]) -> Vec<u8> {
    if bytes.len() == 1 && bytes[0] < 0x80 {
        return vec![bytes[0]];
    }
    if bytes.len() < 56 {
        let mut out = Vec::with_capacity(1 + bytes.len());
        out.push(0x80 + u8::try_from(bytes.len()).unwrap());
        out.extend_from_slice(bytes);
        return out;
    }
    let len_bytes = length_bytes(bytes.len());
    let mut out = Vec::with_capacity(1 + len_bytes.len() + bytes.len());
    out.push(0xb7 + u8::try_from(len_bytes.len()).unwrap());
    out.extend_from_slice(&len_bytes);
    out.extend_from_slice(bytes);
    out
}

fn rlp_list(items: &[Vec<u8>]) -> Vec<u8> {
    let payload = items.concat();
    if payload.len() < 56 {
        let mut out = Vec::with_capacity(1 + payload.len());
        out.push(0xc0 + u8::try_from(payload.len()).unwrap());
        out.extend_from_slice(&payload);
        return out;
    }
    let len_bytes = length_bytes(payload.len());
    let mut out = Vec::with_capacity(1 + len_bytes.len() + payload.len());
    out.push(0xf7 + u8::try_from(len_bytes.len()).unwrap());
    out.extend_from_slice(&len_bytes);
    out.extend_from_slice(&payload);
    out
}

fn length_bytes(length: usize) -> Vec<u8> {
    let bytes = length.to_be_bytes();
    let first_non_zero = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len() - 1);
    bytes[first_non_zero..].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::routing::post;
    use axum::{Json, Router};
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;

    const TEST_TX_HASH: &str = "0x89c91c789e57059b17285e7ba1716a1f5ff4c5dace0ea5a5135f26158d0421b9";
    const TEST_SENDER: &str = "0x1111111111111111111111111111111111111111";
    const TEST_RECIPIENT: &str = "0x2222222222222222222222222222222222222222";

    #[test]
    fn erc20_transfer_calldata_encodes_recipient_and_amount() {
        let data = erc20_transfer_calldata("0x0000000000000000000000000000000000000001", 1_500_000)
            .unwrap();

        assert_eq!(&data[..4], &ERC20_TRANSFER_SELECTOR);
        assert_eq!(
            hex::encode(&data[4..36]),
            "0000000000000000000000000000000000000000000000000000000000000001"
        );
        assert_eq!(
            hex::encode(&data[36..68]),
            "000000000000000000000000000000000000000000000000000000000016e360"
        );
    }

    #[test]
    fn supported_chain_resolves_names_aliases_and_chain_ids() {
        assert_eq!(supported_chain("Base").unwrap().chain_id, 8453);
        assert_eq!(supported_chain("eip155:137").unwrap().network, "polygon");
        assert_eq!(supported_chain("42161").unwrap().network, "arbitrum");
        assert_eq!(supported_chain("arbitrum-one").unwrap().network, "arbitrum");
        assert_eq!(supported_chain("0x14a34").unwrap().network, "base-sepolia");
        assert_eq!(supported_chain("base_sepolia").unwrap().chain_id, 84532);
        assert!(supported_chain("ethereum").is_none());
    }

    #[test]
    fn format_units_trims_trailing_zeros() {
        assert_eq!(format_units(2_500_000, 6), "2.5");
        assert_eq!(format_units(3_000_000, 6), "3");
        assert_eq!(format_units(1, 6), "0.000001");
        assert_eq!(format_units(0, 18), "0");
    }

    fn transfer_request(rpc_url: &str) -> Erc20TransferRequest<'_> {
        Erc20TransferRequest {
            rpc_url,
            chain_id: 84532,
            network: "eip155:84532",
            native_symbol: "ETH",
            secret: hex_secret("4c0883a69102937d6231471b5dbb6204fe5129617082792ae468d01a3f362318"),
            from: TEST_SENDER,
            token: BASE_SEPOLIA_USDC,
            currency: "USDC",
            to: TEST_RECIPIENT,
            amount: 2_500_000,
        }
    }

    #[tokio::test]
    async fn prepare_erc20_transfer_signs_without_broadcasting() {
        let (rpc_url, calls, server) = spawn_mock_rpc(json!({})).await;

        let receipt = prepare_erc20_transfer(transfer_request(&rpc_url))
            .await
            .unwrap();

        assert_eq!(receipt["success"].as_bool(), Some(true));
        assert_eq!(receipt["network"].as_str(), Some("eip155:84532"));
        let raw = receipt["rawTransaction"].as_str().unwrap();
        assert!(raw.starts_with("0x"));
        assert!(raw.len() > 200);
        let expected_hash = format!(
            "0x{}",
            hex::encode(Keccak256::digest(hex::decode(&raw[2..]).unwrap()))
        );
        assert_eq!(
            receipt["transaction"].as_str(),
            Some(expected_hash.as_str())
        );
        let calls = calls.lock().await;
        assert!(
            calls
                .iter()
                .all(|call| call["method"].as_str() != Some("eth_sendRawTransaction"))
        );
        server.abort();
    }

    #[tokio::test]
    async fn prepare_erc20_transfer_rejects_insufficient_token_balance() {
        let (rpc_url, _calls, server) = spawn_mock_rpc(json!({"eth_call": "0x0"})).await;

        let error = prepare_erc20_transfer(transfer_request(&rpc_url))
            .await
            .unwrap_err();

        assert!(error.to_string().contains("insufficient USDC balance"));
        server.abort();
    }

    #[tokio::test]
    async fn prepare_erc20_transfer_rejects_missing_gas_token() {
        let (rpc_url, _calls, server) = spawn_mock_rpc(json!({"eth_getBalance": "0x0"})).await;

        let error = prepare_erc20_transfer(transfer_request(&rpc_url))
            .await
            .unwrap_err();

        assert!(error.to_string().contains("insufficient ETH for gas"));
        server.abort();
    }

    #[tokio::test]
    async fn broadcast_raw_transaction_sends_only_when_chain_does_not_know_it() {
        let (rpc_url, calls, server) = spawn_mock_rpc(json!({})).await;
        broadcast_raw_transaction(&rpc_url, TEST_TX_HASH, "0xf86b")
            .await
            .unwrap();
        assert!(
            calls
                .lock()
                .await
                .iter()
                .any(|call| call["method"].as_str() == Some("eth_sendRawTransaction"))
        );
        server.abort();

        let (rpc_url, calls, server) =
            spawn_mock_rpc(json!({"eth_getTransactionByHash": {"hash": TEST_TX_HASH}})).await;
        broadcast_raw_transaction(&rpc_url, TEST_TX_HASH, "0xf86b")
            .await
            .unwrap();
        assert!(
            calls
                .lock()
                .await
                .iter()
                .all(|call| call["method"].as_str() != Some("eth_sendRawTransaction"))
        );
        server.abort();
    }

    #[tokio::test]
    async fn wait_for_transaction_reports_mined_pending_and_reverted() {
        let (rpc_url, _calls, server) = spawn_mock_rpc(json!({})).await;
        assert!(
            wait_for_transaction(&rpc_url, TEST_TX_HASH, 1)
                .await
                .unwrap()
        );
        server.abort();

        let (rpc_url, _calls, server) =
            spawn_mock_rpc(json!({"eth_getTransactionReceipt": null})).await;
        assert!(
            !wait_for_transaction(&rpc_url, TEST_TX_HASH, 1)
                .await
                .unwrap()
        );
        server.abort();

        let (rpc_url, _calls, server) =
            spawn_mock_rpc(json!({"eth_getTransactionReceipt": {"status": "0x0"}})).await;
        let error = wait_for_transaction(&rpc_url, TEST_TX_HASH, 1)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("did not succeed on chain"));
        server.abort();
    }

    #[tokio::test]
    async fn verify_erc20_transfer_receipt_accepts_matching_onchain_transfer() {
        let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
        let app = Router::new()
            .route("/", post(mock_rpc))
            .with_state(calls.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        verify_erc20_transfer_receipt(
            &ChainConfig {
                chain_id: 84532,
                network: "eip155:84532",
                native_symbol: "ETH",
                rpc_url: format!("http://{addr}"),
                asset: BASE_SEPOLIA_USDC.to_owned(),
                eip3009: None,
            },
            EvmReceiptExpectations {
                tx_hash: TEST_TX_HASH,
                token: BASE_SEPOLIA_USDC,
                from: TEST_SENDER,
                to: TEST_RECIPIENT,
                amount: 2_500_000,
            },
        )
        .await
        .unwrap();

        server.abort();
    }

    #[tokio::test]
    async fn verify_erc20_transfer_receipt_rejects_mismatched_transfer() {
        let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
        let app = Router::new()
            .route("/", post(mock_rpc))
            .with_state(calls.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let error = verify_erc20_transfer_receipt(
            &ChainConfig {
                chain_id: 84532,
                network: "eip155:84532",
                native_symbol: "ETH",
                rpc_url: format!("http://{addr}"),
                asset: BASE_SEPOLIA_USDC.to_owned(),
                eip3009: None,
            },
            EvmReceiptExpectations {
                tx_hash: TEST_TX_HASH,
                token: BASE_SEPOLIA_USDC,
                from: TEST_SENDER,
                to: TEST_RECIPIENT,
                amount: 1,
            },
        )
        .await
        .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("missing matching ERC20 Transfer event")
        );
        server.abort();
    }

    /// The authorization the gateway relay's own test signs (its `chain_api/vector.rs`).
    fn vector_authorization() -> TransferAuthorization {
        TransferAuthorization {
            from: decode_evm_address("0x19E7E376E7C213B7E7e7e46cc70A5dD086DAff2A").unwrap(),
            to: [0x22; 20],
            value: 1_500_000,
            valid_after: 0,
            valid_before: 4_102_444_800,
            nonce: [0x33; 32],
        }
    }

    fn base_usdc() -> (&'static Eip3009Domain, [u8; 20]) {
        let token = &supported_chain("base").unwrap().tokens[0];
        (
            token.eip3009.as_ref().unwrap(),
            decode_evm_address(token.address).unwrap(),
        )
    }

    #[test]
    fn eip3009_signature_matches_the_gateway_vector() {
        let (domain, token) = base_usdc();
        let signature =
            sign_transfer_authorization(domain, 8453, token, &vector_authorization(), [0x11; 32])
                .unwrap();
        // The relay's test signs the same authorization with its own EIP-712 code and gets
        // these bytes; its live check has the real token contracts accept that code's output.
        assert_eq!(
            signature,
            "0xcd73997584e72a083c22088ecfe008e2ccdc68bb70390569f94059f15d6eb216460f05a75682d7e92d8b059029783d1c1d6c544657545ec2b1f5ad8fa99b01ea1b"
        );
    }

    #[test]
    fn a_transfer_authorization_is_signed_only_by_the_senders_key() {
        let (domain, token) = base_usdc();
        let error =
            sign_transfer_authorization(domain, 8453, token, &vector_authorization(), [0x12; 32])
                .unwrap_err();
        assert!(error.to_string().contains("does not belong"), "{error}");
    }

    #[test]
    fn the_tokens_paid_by_authorization_are_the_ones_the_relay_settles() {
        let relayed: Vec<(&str, &str, &str, &str)> = SUPPORTED_CHAINS
            .iter()
            .flat_map(|chain| {
                chain.tokens.iter().filter_map(|token| {
                    token
                        .eip3009
                        .as_ref()
                        .map(|domain| (chain.network, token.symbol, domain.name, domain.version))
                })
            })
            .collect();
        assert_eq!(
            relayed,
            vec![
                ("base", "USDC", "USD Coin", "2"),
                ("polygon", "USDC", "USD Coin", "2"),
                ("arbitrum", "USDC", "USD Coin", "2"),
                ("arbitrum", "USDT", "USD\u{20ae}0", "1"),
            ]
        );
    }

    fn relayed_payment_and_receipt(valid_before: u64) -> (PaymentTransaction, Value) {
        let payment: PaymentTransaction = serde_json::from_value(json!({
            "payment_id": "payment-1",
            "sender_public_id": "sender",
            "sender_did": "did:key:sender",
            "recipient_public_id": "recipient",
            "recipient_did": "did:key:recipient",
            "remote_node_id": "node",
            "amount": "2500000",
            "currency": "USDC",
            "rail": "x402",
            "layer": "web3",
            "network": "base",
            "sender_address": TEST_SENDER,
            "recipient_address": TEST_RECIPIENT,
            "status": "submitted",
            "proposed_at": 0,
        }))
        .unwrap();
        let receipt = json!({
            "authorization": {
                "from": TEST_SENDER,
                "validBefore": valid_before.to_string(),
                "nonce": format!("0x{}", "ab".repeat(32)),
            }
        });
        (payment, receipt)
    }

    #[tokio::test]
    async fn an_authorization_is_open_until_a_block_passes_its_validity() {
        let (payment, receipt) = relayed_payment_and_receipt(1_000);
        for (block_time, used, expected) in [
            // Inside the window the chain is not asked whether it was used.
            ("0x3e7", "0x1", AuthorizationFate::Open),
            ("0x3e8", "0x0", AuthorizationFate::Expired),
            ("0x3e8", "0x1", AuthorizationFate::Used),
        ] {
            let (rpc_url, calls, server) = spawn_mock_rpc(json!({
                "eth_getBlockByNumber": {"timestamp": block_time},
                "eth_call": format!("0x{:0>64}", used.trim_start_matches("0x")),
            }))
            .await;
            let _rpc_url_guard = set_test_rpc_url(rpc_url);
            assert_eq!(
                x402_authorization_fate(&payment, &receipt).await.unwrap(),
                expected
            );
            let asked_state = calls.lock().await.iter().any(|call| {
                call["method"].as_str() == Some("eth_call")
                    && call["params"][0]["data"].as_str().is_some_and(|data| {
                        // authorizationState(address,bytes32), then the payer and the nonce.
                        data.starts_with("0xe94a0102") && data.ends_with(&"ab".repeat(32))
                    })
            });
            assert_eq!(asked_state, expected != AuthorizationFate::Open);
            server.abort();
        }
    }

    async fn mock_rpc(
        State(calls): State<Arc<Mutex<Vec<Value>>>>,
        Json(payload): Json<Value>,
    ) -> Json<Value> {
        calls.lock().await.push(payload.clone());
        let result = default_rpc_result(payload["method"].as_str().unwrap());
        Json(json!({
            "jsonrpc": "2.0",
            "id": payload["id"].clone(),
            "result": result,
        }))
    }

    fn default_rpc_result(method: &str) -> Value {
        match method {
            "eth_chainId" => json!("0x14a34"),
            "eth_getTransactionCount" => json!("0x0"),
            "eth_gasPrice" => json!("0x3b9aca00"),
            "eth_estimateGas" => json!("0x186a0"),
            "eth_call" => json!(u256_hex(10_000_000)),
            "eth_getBalance" => json!("0xde0b6b3a7640000"),
            "eth_getTransactionByHash" => Value::Null,
            "eth_sendRawTransaction" => json!(TEST_TX_HASH),
            "eth_getTransactionReceipt" => json!(matching_transaction_receipt()),
            method => json!({"unexpected": method}),
        }
    }

    type MockRpcState = (Arc<Mutex<Vec<Value>>>, Arc<Value>);

    /// A mock chain RPC whose answers can be overridden per method.
    async fn spawn_mock_rpc(
        overrides: Value,
    ) -> (String, Arc<Mutex<Vec<Value>>>, tokio::task::JoinHandle<()>) {
        async fn handler(
            State((calls, overrides)): State<MockRpcState>,
            Json(payload): Json<Value>,
        ) -> Json<Value> {
            calls.lock().await.push(payload.clone());
            let method = payload["method"].as_str().unwrap();
            let result = overrides
                .get(method)
                .cloned()
                .unwrap_or_else(|| default_rpc_result(method));
            Json(json!({
                "jsonrpc": "2.0",
                "id": payload["id"].clone(),
                "result": result,
            }))
        }
        let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
        let app = Router::new()
            .route("/", post(handler))
            .with_state((calls.clone(), Arc::new(overrides)));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), calls, server)
    }

    fn hex_secret(value: &str) -> [u8; 32] {
        hex::decode(value).unwrap().try_into().unwrap()
    }

    fn matching_transaction_receipt() -> Value {
        json!({
            "transactionHash": TEST_TX_HASH,
            "status": "0x1",
            "to": BASE_SEPOLIA_USDC,
            "logs": [{
                "address": BASE_SEPOLIA_USDC,
                "topics": [
                    ERC20_TRANSFER_TOPIC,
                    indexed_address_topic(TEST_SENDER),
                    indexed_address_topic(TEST_RECIPIENT)
                ],
                "data": u256_hex(2_500_000)
            }]
        })
    }

    fn indexed_address_topic(address: &str) -> String {
        format!("0x{}{}", "0".repeat(24), address.trim_start_matches("0x"))
    }

    fn u256_hex(value: u128) -> String {
        format!("0x{value:064x}")
    }

    const CERT_TEST_DIR_ENV: &str = "WATTETHERIA_TEST_RPC_CERT_DIR";
    const CERT_TEST_NAME: &str = "routes::payment_chain::tests::rpc_client_trusts_the_certificate_file_the_environment_names";

    /// A machine whose outbound traffic goes through a proxy that re-signs TLS hands the
    /// proxy's certificate to programs in `SSL_CERT_FILE`. The chain RPC client has to accept
    /// it, on top of the certificate authorities built into the node.
    ///
    /// The variable is read when a client is built and a test cannot set it for its own
    /// process, so the call is made by a copy of this test started with the variable set.
    #[test]
    fn rpc_client_trusts_the_certificate_file_the_environment_names() {
        if let Ok(dir) = std::env::var(CERT_TEST_DIR_ENV) {
            let dir = Path::new(&dir);
            let outcome = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(block_number_from_local_https_rpc(dir));
            std::fs::write(dir.join("outcome"), outcome).unwrap();
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let certified = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
        std::fs::write(dir.path().join("cert.pem"), certified.cert.pem()).unwrap();
        std::fs::write(dir.path().join("cert.der"), certified.cert.der()).unwrap();
        std::fs::write(
            dir.path().join("key.der"),
            certified.signing_key.serialize_der(),
        )
        .unwrap();

        assert_eq!(outcome_of_test_copy(dir.path(), true), "0x10");
        let refused = outcome_of_test_copy(dir.path(), false);
        assert!(refused.contains("UnknownIssuer"), "{refused}");
    }

    /// Runs this test binary again for the one test above, with `SSL_CERT_FILE` naming the
    /// certificate in `dir` or left out, and returns what the copy's RPC call came to.
    fn outcome_of_test_copy(dir: &Path, certificate_file_named: bool) -> String {
        let mut copy = std::process::Command::new(std::env::current_exe().unwrap());
        copy.args(["--exact", CERT_TEST_NAME])
            .env(CERT_TEST_DIR_ENV, dir)
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .env_remove("SSL_CERT_DIR");
        if certificate_file_named {
            copy.env("SSL_CERT_FILE", dir.join("cert.pem"));
        } else {
            copy.env_remove("SSL_CERT_FILE");
        }
        let _ = std::fs::remove_file(dir.join("outcome"));
        let output = copy.output().unwrap();
        std::fs::read_to_string(dir.join("outcome")).unwrap_or_else(|_| {
            panic!(
                "the copy of the test left no outcome: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        })
    }

    /// One `eth_blockNumber` call through the node's own RPC client to a local HTTPS server
    /// that presents the certificate in `dir`: the block number, or the error.
    async fn block_number_from_local_https_rpc(dir: &Path) -> String {
        use tokio::io::AsyncWriteExt;
        use tokio_rustls::rustls::{
            ServerConfig,
            pki_types::{CertificateDer, PrivatePkcs8KeyDer},
        };

        let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();
        let certificate = CertificateDer::from(std::fs::read(dir.join("cert.der")).unwrap());
        let key = PrivatePkcs8KeyDer::from(std::fs::read(dir.join("key.der")).unwrap());
        let config = ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key.into())
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        // `/hook` is the path the shared request reader expects.
        let url = format!("https://{}/hook", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            // A client that does not trust the certificate ends the handshake here.
            let Ok(mut stream) = acceptor.accept(socket).await else {
                return;
            };
            crate::mcp_events::webhook::tests::read_http_request(&mut stream).await;
            let body = r#"{"jsonrpc":"2.0","id":1,"result":"0x10"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.flush().await.unwrap();
        });

        match rpc_string(&rpc_client().unwrap(), &url, "eth_blockNumber", json!([])).await {
            Ok(block_number) => block_number,
            Err(error) => format!("{error:#}"),
        }
    }
}
