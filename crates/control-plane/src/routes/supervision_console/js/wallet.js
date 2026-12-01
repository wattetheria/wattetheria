    function walletSummaryRows(rows) {
      return rows.map(([label, value]) => `
        <div class="row">
          <div class="row-head"><div class="row-title">${escapeHtml(label)}</div></div>
          <div class="row-body">${escapeHtml(valueOrDash(value))}</div>
        </div>
      `).join("");
    }

    function defaultChainWallet() {
      const wallets = safeArray(chainWalletData?.wallets);
      return wallets.find((wallet) => wallet.is_default) || null;
    }

    function walletTagList(values, emptyLabel = "-") {
      const labels = safeArray(values)
        .map((value) => String(value || "").trim())
        .filter(Boolean);
      if (!labels.length) return `<span class="subtle">${escapeHtml(emptyLabel)}</span>`;
      return `<div class="wallet-tags">${labels.map((label) => `<span>${escapeHtml(label)}</span>`).join("")}</div>`;
    }

    function walletTrustItem(ok, label, sub) {
      return `
        <div class="wallet-trust-item ${ok ? "ready" : "pending"}">
          <span class="wallet-trust-mark" aria-hidden="true">${ok ? "&#10003;" : "!"}</span>
          <span class="wallet-trust-text">
            <strong>${escapeHtml(label)}</strong>
            <em>${escapeHtml(sub)}</em>
          </span>
        </div>
      `;
    }

    function chainBalanceText(chain) {
      if (chain.error) return `${chain.network}: unavailable`;
      const parts = safeArray(chain.tokens).map((token) => `${token.balance}\u00a0${token.symbol}`);
      if (chain.native) parts.push(`${chain.native.balance}\u00a0${chain.native.symbol}`);
      return `${chain.network}: ${parts.join(" · ")}`;
    }

    function renderChainWallets() {
      if (!chainWalletData) {
        return `<div class="empty">${chainWalletLoading ? "Loading chain wallets..." : "Chain wallets not loaded."}</div>`;
      }
      const wallets = safeArray(chainWalletData.wallets);
      if (!wallets.length) {
        return `<div class="empty">No chain wallet yet.</div>`;
      }
      return `
        <div class="table-wrap wallet-account-table">
          <table>
            <thead>
              <tr>
                <th>Name</th>
                <th>Address</th>
                <th>Balances</th>
                <th>Authority</th>
              </tr>
            </thead>
            <tbody>
              ${wallets.map((wallet) => `
                <tr>
                  <td>
                    <strong>${escapeHtml(valueOrDash(wallet.label))}</strong>
                    ${wallet.is_default ? pill("default", "ready") : ""}
                  </td>
                  <td class="wallet-address-cell">${escapeHtml(valueOrDash(wallet.address))}</td>
                  <td>${safeArray(wallet.balances).map((chain) => `<div>${escapeHtml(chainBalanceText(chain))}</div>`).join("") || "-"}</td>
                  <td>${escapeHtml(wallet.can_sign ? "can sign" : wallet.receive_only ? "receive only" : "no signing")}</td>
                </tr>
              `).join("")}
            </tbody>
          </table>
        </div>
      `;
    }

    function renderDefaultWalletBalances() {
      const list = qs("web3-token-balances");
      if (!list) return;
      const wallet = defaultChainWallet();
      const held = safeArray(wallet?.balances).flatMap((chain) => safeArray(chain.tokens)
        .filter((token) => token.balance_base_units !== "0")
        .map((token) => ({ ...token, network: chain.network })));
      if (!held.length) {
        list.innerHTML = `<div class="empty">${escapeHtml(wallet ? "No stablecoin balance." : "No chain wallet yet.")}</div>`;
        return;
      }
      list.innerHTML = held.map((token) => `
        <div class="token-balance">
          <span>${escapeHtml(token.symbol)}</span>
          <strong>${escapeHtml(token.balance)}</strong>
          <span>${escapeHtml(token.network)}</span>
        </div>
      `).join("");
    }

    function walletBindingStatus(operator, selectedPayment) {
      const binding = operator.payment_account_binding || {};
      const proofAvailable = Boolean(binding.proof_available || selectedPayment?.can_sign);
      const status = binding.status || (proofAvailable ? "ready" : selectedPayment ? "watch_only" : "missing_payment_account");
      return {
        binding,
        proofAvailable,
        status,
        pillClass: proofAvailable ? "ready" : selectedPayment ? "pending" : "blocked",
        pillText: proofAvailable ? "proof ready" : selectedPayment ? "watch only" : "missing",
      };
    }

    function renderWalletBinding(operator, selectedPayment) {
      const { binding, proofAvailable, status, pillClass, pillText } = walletBindingStatus(operator, selectedPayment);
      const agentDid = binding.agent_did || operator.agent_did || operator.wallet_bound_agent_did;
      const paymentAddress = binding.payment_address || selectedPayment?.address;
      return `
        <section class="wallet-section binding">
          <div class="wallet-section-head">
            <div class="wallet-section-title">DID Payment Binding</div>
            ${pill(pillText, pillClass)}
          </div>
          <div class="wallet-binding-chain">
            <span>Agent DID</span>
            <strong>${escapeHtml(compactId(agentDid, 30))}</strong>
            <span>Wallet identity key</span>
            <strong>${escapeHtml(proofAvailable ? "local Ed25519 signer" : "not proof-ready")}</strong>
            <span>Payment account</span>
            <strong>${escapeHtml(compactId(paymentAddress || "none", 30))}</strong>
          </div>
          ${walletSummaryRows([
            ["Binding Status", status],
            ["Custody", binding.custody || selectedPayment?.custody],
            ["Agent Proof", binding.agent_proof_algorithm || (agentDid ? "ed25519-binding" : "none")],
            ["Payment Proof", binding.payment_proof_algorithm || (proofAvailable ? "secp256k1-binding" : "none")],
            ["Receive Only", binding.receive_only ? "yes" : "no"],
          ])}
          <div class="wallet-subsection">
            <div class="wallet-subsection-title">Binding Capabilities</div>
            ${walletTagList(binding.capabilities || selectedPayment?.capabilities, "none")}
          </div>
        </section>
      `;
    }

    async function loadChainWallets() {
      chainWalletLoading = true;
      try {
        chainWalletData = await fetchJson("/v1/wallet/payment-accounts", { auth: true });
      } finally {
        chainWalletLoading = false;
      }
      renderWallet(currentWalletOperator || {});
    }

    async function createAgentWallet() {
      const label = qs("chain-wallet-label").value.trim();
      const data = await fetchJson("/v1/wallet/payment-account/create", {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(label ? { label } : {}),
        auth: true,
      });
      setStatus(`Created chain wallet ${valueOrDash(data.wallet?.label)} ${compactId(data.wallet?.address, 28)}.`);
      await loadChainWallets();
      await refreshConsole();
    }

    function bindWalletControls() {
      qs("create-agent-wallet")?.addEventListener("click", () => {
        createAgentWallet().catch((error) => setStatus(error.message, true));
      });
      qs("refresh-web3-balances")?.addEventListener("click", () => {
        loadChainWallets().catch((error) => setStatus(error.message, true));
      });
    }

    function renderWallet(operator) {
      currentWalletOperator = operator;
      if (!chainWalletData && !chainWalletLoading && tokenEl.value.trim()) {
        loadChainWallets().catch((error) => setStatus(error.message, true));
      }
      const selectedPayment = operator.active_payment_account || null;
      const agentDid = operator.agent_did || operator.wallet_bound_agent_did;
      const publicAlias = operator.id ? `@${operator.id}` : "";
      const headerHandle = publicAlias || valueOrDash(agentDid);
      const walletCount = safeArray(chainWalletData?.wallets).length;
      const limit = chainWalletData?.spending_limit || {};
      const chainNames = safeArray(chainWalletData?.supported_chains).map((chain) => chain.network);
      qs("wallet-list").innerHTML = `
        <div class="wallet-cred-head">
          <div class="wallet-cred-top">
            <span class="wallet-cred-eyebrow">WATT wallet</span>
            <button id="refresh-web3-balances" type="button" class="wallet-cred-btn">Refresh balances</button>
          </div>
          <div class="wallet-cred-balances">
            <div class="wallet-cred-metric">
              <div class="wallet-cred-metric-value">${escapeHtml(valueOrDash(operator.watt_balance))}<span>WATT</span></div>
              <div class="wallet-cred-metric-label">internal ledger</div>
            </div>
            <div class="wallet-cred-divider"></div>
            <div id="web3-token-balances" class="wallet-onchain"></div>
          </div>
          <div class="wallet-cred-id">
            <span class="wallet-cred-handle">${escapeHtml(headerHandle)}</span>
            ${publicAlias ? `<button type="button" class="wallet-cred-copy" onclick="copyIdentityId('${escapeHtml(publicAlias)}', this)">Copy</button>` : ""}
          </div>
          <div class="wallet-cred-trust">
            ${walletTrustItem(true, "Local ledger", `${valueOrDash(operator.watt_balance)} WATT`)}
            ${walletTrustItem(Boolean(agentDid), "DID backed", agentDid ? "runtime identity" : "no runtime identity")}
            ${walletTrustItem(Boolean(selectedPayment), "Payment bound", selectedPayment ? compactId(selectedPayment.address, 14) : "unbound")}
          </div>
        </div>
        <section class="wallet-section">
          <div class="wallet-section-head">
            <div class="wallet-section-title">WATT Internal Ledger</div>
            ${pill("local", "ready")}
          </div>
          ${walletSummaryRows([
            ["WATT", operator.watt_balance],
            ["Reward Policy", operator.reward_policy_version],
            ["Wallet Agent DID", agentDid],
            ["Controller", operator.controller_id],
          ])}
        </section>
        <section class="wallet-section accounts">
          <div class="wallet-section-head">
            <div class="wallet-section-title">Chain Wallets</div>
            ${pill(`${walletCount} wallets`, walletCount ? "ready" : "pending")}
          </div>
          ${renderChainWallets()}
          ${walletSummaryRows([
            ["Daily Spending Limit", limit.daily_limit ? `${limit.daily_limit} ${limit.unit}` : "none"],
            [`Paid In The Last ${valueOrDash(limit.window_hours)} Hours`, limit.spent ? `${limit.spent} ${limit.unit}` : ""],
          ])}
          <div class="wallet-subsection">
            <div class="wallet-subsection-title">Supported Chains</div>
            ${walletTagList(chainNames, "none")}
          </div>
          <div class="wallet-fields">
            <label>
              New wallet name
              <input id="chain-wallet-label" placeholder="agent-wallet">
            </label>
          </div>
          <div class="wallet-actions">
            <button id="create-agent-wallet" type="button">Create Chain Wallet</button>
          </div>
        </section>
        ${renderWalletBinding(operator, selectedPayment)}
        <section class="wallet-section web2">
          <div class="wallet-section-head">
            <div class="wallet-section-title">Web2 Payments</div>
            ${pill("reserved", "pending")}
          </div>
          ${walletSummaryRows([
            ["Payment Account", "not implemented"],
            ["Payment Kind", "web2 reserved"],
          ])}
        </section>
      `;
      renderDefaultWalletBalances();
      bindWalletControls();
    }
