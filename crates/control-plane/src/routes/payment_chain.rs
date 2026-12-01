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

pub(crate) struct ChainToken {
    pub(crate) symbol: &'static str,
    pub(crate) address: &'static str,
    pub(crate) decimals: u32,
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
            },
            // Bridged Tether USD, not issued natively on Base.
            ChainToken {
                symbol: "USDT",
                address: "0xfde4C96c8593536E31F229EA8f37b2ADa2699bb2",
                decimals: 6,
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
            },
            ChainToken {
                symbol: "USDT",
                address: "0xc2132D05D31c914a87C6611C10748AEb04B58e8F",
                decimals: 6,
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
            },
            ChainToken {
                symbol: "USDT",
                address: "0xFd086bC7CD5C481DCC9C85ebE478A1C0b69FCbb9",
                decimals: 6,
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
    Ok(ChainConfig {
        chain_id: chain.chain_id,
        network: chain.caip2,
        native_symbol: chain.native_symbol,
        rpc_url: chain_rpc_url(chain),
        asset,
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

async fn prepare_erc20_transfer(request: Erc20TransferRequest<'_>) -> Result<Value> {
    let client = rpc_client()?;
    let rpc_chain_id = rpc_hex_u64(&client, request.rpc_url, "eth_chainId", json!([])).await?;
    if rpc_chain_id != request.chain_id {
        bail!(
            "RPC chain id {rpc_chain_id} does not match payment network chain id {}",
            request.chain_id
        );
    }
    let token_balance =
        erc20_balance_of(&client, request.rpc_url, request.token, request.from).await?;
    if token_balance < request.amount {
        bail!(
            "insufficient {} balance on {}: wallet {} holds {token_balance} base units, payment needs {}",
            request.currency,
            request.network,
            request.from,
            request.amount
        );
    }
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
}
